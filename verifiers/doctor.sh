#!/usr/bin/env bash
# Stage 0: Portable OSS environment, boundary, frontend, & hygiene check
set -euo pipefail

VERBOSE=0
STRICT_ARCH="${STRICT_ARCH:-1}"
UI_ONLY=0
SKIP_BUILD_FE=0
ROOT=""

usage() {
  cat <<'EOF'
Usage: verifiers/doctor.sh [--root <DIR>] [--verbose|-v] [--strict] [--ui-only] [--skip-build-fe] [-h|--help]

Stage 0 portable health, boundary, frontend, and structural hygiene checks.
  --ui-only        Run only frontend/UI hygiene, bundle, token, DAG, CEM, and UI skill checks (<3s).
  --skip-build-fe  Skip nested ui/scripts/build_frontend.sh --check (when caller just ran build_frontend.sh).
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
    --ui-only)
      UI_ONLY=1
      shift
      ;;
    --skip-build-fe)
      SKIP_BUILD_FE=1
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

if [[ "${UI_ONLY}" == "1" ]]; then
  echo "=== [doctor] Checking Impromptu UI frontend & hygiene (--ui-only) ==="
  if ! command -v python3 >/dev/null 2>&1; then
    echo "  ✗ Missing required binary in PATH: python3" >&2
    exit 1
  fi
else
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
  for d in "${ROOT}/core/src" "${ROOT}/imp/src" "${ROOT}/eval/src" "${ROOT}/ui/src"; do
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
  echo "  ✓ Zero Mock*/MOCK_ test doubles in production {core,imp,plugins/*,eval,ui}/src"
fi

PYTHONDONTWRITEBYTECODE=1 python3 - "${ROOT}" "${VERBOSE}" "${STRICT_ARCH}" "${SCRIPT_DIR}" "${UI_ONLY}" "${SKIP_BUILD_FE}" <<'PY'
import glob as pyglob
import gzip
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
ui_only = len(sys.argv) > 5 and sys.argv[5] == "1"
skip_build_fe = len(sys.argv) > 6 and sys.argv[6] == "1"

core_dir = root / "core"
imp_dir = root / "imp"
plugins_dir = root / "plugins"
store_dir = plugins_dir / "store"
ui_dir = root / "ui"
eval_dir = root / "eval"

errors: list[str] = []
arch_findings: list[tuple[str, str, str]] = []
arch_warnings: list[tuple[str, str, str]] = []


def add_finding(cat: str, loc: str, detail: str) -> None:
    arch_findings.append((cat, loc, detail))


def add_warning(cat: str, loc: str, detail: str) -> None:
    arch_warnings.append((cat, loc, detail))


def strip_line_comment(line: str) -> str:
    if "//" not in line:
        return line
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


oss_tops = (core_dir, imp_dir, plugins_dir, eval_dir, ui_dir)

if not ui_only:
    # 1. Retired paths & banned *Plugin suffix
    for retired in (
        "host",
        "core/src/plugins", "core/src/config",
        "core/src/process.rs", "core/src/policy.rs", "core/src/policy_resources.rs",
        "core/src/resources.rs", "core/src/input.rs", "core/src/tools.rs", "core/src/turn.rs",
        "core/src/model.rs", "core/src/cli.rs", "core/src/bin",
        "agent", "plugins/tools",
        "ui/sdk", "ui/tmux", "ui/src/tmux_ui", "ui/layouts", "ui/assets",
        "ui/widgets", "ui/presets", "ui/types",
        "ui/core/workspace", "ui/core/selection_bus", "ui/core/sse_mux",
        "ui/core/store_client.ts", "ui/core/view_spec.ts",
        "ui/src/api_windows.rs", "ui/src/command_palette_widget.rs", "ui/src/models_widget.rs",
    ):
        if (root / retired).exists():
            errors.append(f"Retired legacy path still exists: {retired}")
    for legacy_compat in sorted(ui_dir.rglob("compat.css")) if ui_dir.is_dir() else ():
        errors.append(f"Retired legacy compat.css still exists: {legacy_compat.relative_to(root).as_posix()}")
    for legacy_plug_assets in sorted(plugins_dir.glob("*/assets")) if plugins_dir.is_dir() else ():
        errors.append(f"Retired legacy plugin assets dir still exists: {legacy_plug_assets.relative_to(root).as_posix()}")
    for legacy_comp in sorted((ui_dir / "components").glob("legacy_*.ts")) if (ui_dir / "components").is_dir() else ():
        errors.append(f"Retired legacy component shim still exists: {legacy_comp.relative_to(root).as_posix()}")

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

    # 2. LLM-free core/ substrate & host/ boundaries, LOC budget, & Cargo.toml dependency allowlists
    # Owner-approved Option A substrate boundary (post-126718 + post-126872, aux://kn-039812).
    forbidden_core_imports = re.compile(
        r"\b(?:impromptu_(?!core\b)[a-z0-9_]+|rusqlite|async_trait|toml_edit|plugins::|crate::(?:process|policy|resources|input|tools|turn|model|skills|cron|net|observers|tape|compaction|loop_breaker|providers)|CronTickPayload|with_builtin_tools)\b"
    )
    forbidden_core_syms = re.compile(
        r"\b(?:Skills|Cron|NetEvents|ModelRouter|Providers|CompactingModel|LoopBreaker|Console|Telemetry|Tape|Model|Message|Part|ToolCall|ToolResult|ModelReply|StreamChunk|DoorClass|DoorVerdict|Llm|Token|Prompt|Completion|StatePatch|TurnDriver|ToolAuthorizer|StoreBackend)\b"
    )
    if (core_dir / "src").is_dir():
        core_rs = sorted((core_dir / "src").rglob("*.rs"))
        if len(core_rs) > 32:
            errors.append(f"core/src/ has {len(core_rs)} .rs files (max 32)")
        core_loc = 0
        for rs in core_rs:
            rel = rs.relative_to(root).as_posix()
            raw_rs = rs.read_text(encoding="utf-8")
            core_loc += len(raw_rs.splitlines())
            clean = strip_rust_literals_and_comments(raw_rs)
            for lineno, line in enumerate(clean.splitlines(), 1):
                # Allow the pure `Capability::Skills` enum variant in protocol.rs and prepare.rs only.
                if rel == "core/src/plugin/protocol.rs":
                    check_line = re.sub(r"\b(?:Self::)?Skills\b", "", line)
                elif rel == "core/src/plugin/prepare.rs":
                    check_line = re.sub(r"\bCapability::Skills\b", "", line)
                else:
                    check_line = line
                if forbidden_core_imports.search(check_line) or forbidden_core_syms.search(check_line):
                    errors.append(f"{rel}:{lineno}: core coupling violation: {line.strip()}")
        # Ratified Option A substrate budget (15,990 LOC at host/ dissolution).
        if core_loc > 16000:
            errors.append(f"core/src/ has {core_loc} LOC (substrate budget <= 16000)")
    else:
        errors.append("Missing core/src/")

    ALLOWED_CORE_DEPS = frozenset({
        "dirs", "json5", "nix", "process-wrap", "schemars",
        "serde", "serde_json", "sha2", "shellexpand", "tokio", "tokio-util", "toml",
    })
    core_deps = parse_cargo_deps(core_dir / "Cargo.toml")
    bad_core_deps = sorted(core_deps - ALLOWED_CORE_DEPS)
    if bad_core_deps:
        errors.append(f"core/Cargo.toml has disallowed dependencies {bad_core_deps} (allowed: {sorted(ALLOWED_CORE_DEPS)})")

    # 2b. Permanent ban on `host/` and any `impromptu_host` / `impromptu/host` reference in OSS code, Cargo.toml, or BUILD
    banned_host_ref_re = re.compile(r"\bimpromptu_host\b|impromptu/host[:/]|path\s*=\s*\"(?:\.\./)*host\"")
    for p, rel in walk_files(oss_tops, (".rs", ".toml")):
        if rel == "imp/tests/architecture_test.rs":
            continue
        raw_txt = p.read_text(encoding="utf-8", errors="ignore")
        if banned_host_ref_re.search(raw_txt):
            errors.append(f"{rel}: forbidden reference to deleted `impromptu_host` / `host/` crate")
    for root_manifest in ("Cargo.toml", "BUILD"):
        rm = root / root_manifest
        if rm.is_file():
            rtxt = rm.read_text(encoding="utf-8", errors="ignore")
            if banned_host_ref_re.search(rtxt) or re.search(r'(?m)^\s*"host",?\s*$', rtxt):
                errors.append(f"{root_manifest}: forbidden reference to deleted `host/` crate")
    for top_b in oss_tops:
        if not top_b.is_dir():
            continue
        for bf in sorted(top_b.rglob("BUILD")):
            if any(part in ("target", "node_modules", ".git") for part in bf.parts):
                continue
            rel_b = bf.relative_to(root).as_posix()
            if banned_host_ref_re.search(bf.read_text(encoding="utf-8", errors="ignore")):
                errors.append(f"{rel_b}: forbidden reference to deleted `impromptu_host` / `host/` target")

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
        pcargo = pdir / "Cargo.toml"
        if pcargo.is_file():
            raw_pc = pcargo.read_text(encoding="utf-8")
            if tomllib is not None:
                pdata = tomllib.loads(raw_pc)
                all_pdeps = {
                    k
                    for sec in ("dependencies", "dev-dependencies", "build-dependencies")
                    if isinstance(pdata.get(sec), dict)
                    for k in pdata[sec]
                }
            else:
                all_pdeps = {"impromptu_host"} if re.search(r"(?m)^\s*impromptu_host\b", raw_pc) else set()
            if "impromptu_host" in all_pdeps:
                errors.append(f"plugins/{pdir.name}/Cargo.toml must not depend on impromptu_host")
        pbuild = pdir / "BUILD"
        if pbuild.is_file() and re.search(r"\bimpromptu_host\b|impromptu/host:", pbuild.read_text(encoding="utf-8")):
            errors.append(f"plugins/{pdir.name}/BUILD must not reference impromptu_host or //.../host:")

    # 3b. Single canonical ToolDecl & EmitMsg structs across OSS
    for canon_struct in ("ToolDecl", "EmitMsg"):
        pat_cs = re.compile(rf"\bpub\s+struct\s+{canon_struct}\b")
        hits = [
            rel for p, rel in walk_files(oss_tops, (".rs",))
            if pat_cs.search(strip_rust_literals_and_comments(p.read_text(encoding="utf-8", errors="ignore")))
        ]
        if hits != ["core/src/plugin/protocol.rs"]:
            errors.append(f"Expected single `pub struct {canon_struct}` in core/src/plugin/protocol.rs, got {hits}")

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
    PROTECTED_ROOTS = ("core", "imp")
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
        specs = ["core", "imp", "eval", "ui", "plugins", "verifiers", "Cargo.toml", "README.md"]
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
            elif rel.startswith("ui/"):
                cands = ["ui/README.md"]
            elif rel.startswith("core/"):
                cands = ["core/README.md"]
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
            hygiene_errors.append(
                f"{rel}:{bare_mkdtemp_lines[0]}: bare `tempfile.mkdtemp()` missing `dir=` honoring SWARM_TMP_ROOT|TEST_TMPDIR "
                f"({len(bare_mkdtemp_lines)} occurrence(s))"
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
    HELPER_LEAVES = frozenset({"store", "shell"})
    # `impromptu_turn` is the Layer-1 turn/tool contract leaf (DoorClass, FuncToolExt, ContextTurnExt,
    # ExecPlugins) replacing `impromptu_host` for `plugins/store`'s tool/hook registration surface.
    STORE_FORBIDDEN = frozenset({
        "impromptu", "impromptu_host", "impromptu_ui", "impromptu_eval", "impromptu_models", "impromptu_knowledge", "impromptu_feedback", "impromptu_flywheel", "impromptu_skills", "impromptu_speech2text",
        "impromptu_shell", "impromptu_fs", "impromptu_compaction", "impromptu_cron",
        "impromptu_mcp", "impromptu_net", "impromptu_services", "impromptu_swarm", "impromptu_tape",
        "impromptu_telemetry", "impromptu_workbench", "impromptu_workspace",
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
        "imp/Cargo.toml",
        "ui/Cargo.toml",
        "eval/Cargo.toml",
    ):
        tp = root / runtime_toml_rel
        if tp.is_file():
            rdeps = parse_cargo_deps(tp)
            if "rusqlite" in rdeps:
                add_finding("boundary-store-deps", runtime_toml_rel, "runtime crate must not depend on `rusqlite`")
    for runtime_build_rel in (
        "core/BUILD",
        "imp/BUILD",
        "ui/BUILD",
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
        "impromptu_compaction", "impromptu_cron", "impromptu_feedback", "impromptu_flywheel", "impromptu_fs",
        "impromptu_knowledge", "impromptu_mcp",
        "impromptu_net", "impromptu_shell", "impromptu_skills", "impromptu_speech2text", "impromptu_store_sqlite",
        "SqliteStoreOpener", "SqliteBackend", "DefaultStoreOpener", "open_sqlite_store",
        "open_sqlite_in_memory", "compact_sqlite_store", "temp_sqlite",
        "impromptu_tape", "impromptu_telemetry", "impromptu_workbench", "impromptu_workspace",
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
    # 7d. Wave 3 invariants: supervisor/lifecycle & process-group/signal `nix` stay out of imp/ (termios/poll allowed in imp/src/repl/tty.rs); plugins/swarm keeps store-free default & zero *Plugin/Guard/Trigger/Rule/RulePack
    for retired_imp in ("imp/src/supervisor.rs", "imp/src/lifecycle.rs", "imp/src/lifecycle", "imp/tests/supervisor_test.rs", "imp/tests/lifecycle_test.rs", "imp/tests/node_watch_test.rs"):
        if (root / retired_imp).exists():
            add_finding("boundary-imp-swarm", retired_imp, f"{retired_imp} belongs in plugins/swarm/ and must not exist in imp/")
    imp_src_dir = root / "imp/src"
    if imp_src_dir.is_dir():
        for rs in sorted(imp_src_dir.rglob("*.rs")):
            rel_imp = rs.relative_to(root).as_posix()
            txt_imp = strip_rust_literals_and_comments(rs.read_text(encoding="utf-8"))
            if re.search(r"\b(?:nix::sys::signal|killpg|setpgid|setsid)\b|\bnix::unistd::fork\b", txt_imp):
                add_finding("boundary-imp-swarm", rel_imp, "imp/src must not use process-supervision/signal `nix` APIs (termios/poll only in imp/src/repl/tty.rs)")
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

    # Acyclic crate DAG gate (Kahn topological sort) across all OSS + Google crates,
    # replacing the legacy blanket `cross-plugin-import` ban (CL-5 / ruling #3).
    for pdir in self_plugins:
        if pdir.name == "agent":
            continue
        pdeps = parse_cargo_deps(pdir / "Cargo.toml")
        forbidden_high = ("impromptu", "impromptu_host", "impromptu_ui", "impromptu_eval", "impromptu_models")
        for high in forbidden_high:
            if high in pdeps:
                add_finding("boundary-plugin-coupling", f"plugins/{pdir.name}/Cargo.toml", f"lower-layer plugin depends on higher-layer `{high}`")

    def _collect_workspace_crate_graph(ws_root: Path) -> dict[str, tuple[Path, set[str]]]:
        manifests = [
            cpath
            for cpath in sorted(ws_root.rglob("Cargo.toml"))
            if not any(part in ("target", "node_modules", ".git") for part in cpath.parts)
        ]
        pkgs: dict[str, tuple[Path, set[str]]] = {}
        for mp in manifests:
            raw = mp.read_text(encoding="utf-8")
            if tomllib is not None:
                data = tomllib.loads(raw)
                pkg = data.get("package", {})
                name = pkg.get("name") if isinstance(pkg, dict) else None
            else:
                m = re.search(r'(?ms)^\[package\].*?^\s*name\s*=\s*"([^"]+)"', raw)
                name = m.group(1) if m else None
            if not name:
                continue
            pkgs[name] = (mp, parse_cargo_deps(mp))
        return pkgs

    crate_graph = _collect_workspace_crate_graph(root)
    crate_names = set(crate_graph)
    if "impromptu_core" in crate_graph:
        core_ws_deps = sorted(crate_graph["impromptu_core"][1] & crate_names)
        if core_ws_deps:
            add_finding("boundary-core-deps", "core/Cargo.toml", f"impromptu_core must depend on 0 workspace crates, got {core_ws_deps}")
    if "impromptu_turn" in crate_graph:
        turn_ws_deps = sorted((crate_graph["impromptu_turn"][1] & crate_names) - {"impromptu_core"})
        if turn_ws_deps:
            add_finding("boundary-turn-leaf", "plugins/turn/Cargo.toml", f"impromptu_turn may only depend on impromptu_core among workspace crates, got {turn_ws_deps}")
    indegree: dict[str, int] = {name: 0 for name in crate_names}
    adj: dict[str, set[str]] = {name: set() for name in crate_names}
    for name, (_, deps) in crate_graph.items():
        for dep in deps & crate_names:
            if name not in adj[dep]:
                adj[dep].add(name)
                indegree[name] += 1
    queue = sorted(n for n, d in indegree.items() if d == 0)
    visited = 0
    while queue:
        cur = queue.pop(0)
        visited += 1
        for nxt in sorted(adj[cur]):
            indegree[nxt] -= 1
            if indegree[nxt] == 0:
                queue.append(nxt)
    if visited != len(crate_names):
        cyclic = sorted(n for n, d in indegree.items() if d > 0)
        first_rel = crate_graph[cyclic[0]][0].relative_to(root).as_posix()
        add_finding("plugin-dag-cycle", first_rel, f"cycle detected in workspace crate DAG across: {', '.join(cyclic)}")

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

# 10. Frontend TypeScript-only, @imp/* SDK DAG, supply-chain & feature-map sync (#10a-#10g)
fe_roots = [ui_dir] + (sorted(plugins_dir.glob("*/ui")) if plugins_dir.is_dir() else [])
for fe_root in fe_roots:
    if not fe_root.is_dir():
        continue
    for js_file in sorted(p for p in fe_root.rglob("*") if p.is_file() and p.suffix in (".js", ".mjs", ".cjs", ".jsx")):
        rel = js_file.relative_to(root).as_posix()
        if any(seg in rel.split("/") for seg in ("node_modules", "target")):
            continue
        if js_file.suffix == ".js" and "/dist/" in f"/{rel}":
            hdr = (js_file.read_text(encoding="utf-8", errors="ignore").splitlines()[:1] or [""])[0]
            if rel == "ui/dist/boot.js":
                if hdr != "// Code generated by tsc from ui/theme/index.ts (packed by build_frontend.sh). DO NOT EDIT.":
                    add_finding("frontend-esm", rel, "ui/dist/boot.js missing build_frontend.sh generated header")
                continue
            m_gen = re.match(r"^// Code generated by tsc from ([^\s]+\.ts)\. DO NOT EDIT\.$", hdr)
            if not m_gen:
                add_finding("frontend-esm", rel, "dist/ JS artifact missing tsc generated header")
            elif not (root / m_gen.group(1)).is_file():
                add_finding("frontend-esm", rel, f"orphaned dist/ JS artifact; missing `{m_gen.group(1)}`")
            continue
        add_finding("frontend-esm", rel, "hand-authored frontend JS/JSX is forbidden; use TypeScript (.ts/.tsx)")

build_fe = root / "ui" / "scripts" / "build_frontend.sh"
if build_fe.is_file() and (root / "tsconfig.json").is_file() and not skip_build_fe:
    if os.environ.get("TSC_BIN") or shutil.which("tsc"):
        fe_res = subprocess.run(["bash", str(build_fe), "--check", "--root", str(root)], capture_output=True, text=True)
        if fe_res.returncode != 0:
            lines = (fe_res.stderr or fe_res.stdout or "build_frontend.sh --check failed").strip().splitlines()
            add_finding("frontend-esm", "tsconfig.json", lines[-1] if lines else "build_frontend.sh --check failed")

# 10a: zero `: any`, zero `window.__IMP_` or `window.IMP_*`/`window.TMUX_*` in pure core/components/theme and plugins/*/ui
plugin_ui_dirs = sorted(p for p in plugins_dir.glob("*/ui") if p.is_dir()) if plugins_dir.is_dir() else []
for ts_root_rel in ("ui/core", "ui/components", "ui/theme"):
    ts_root = root / ts_root_rel
    if not ts_root.is_dir():
        continue
    for ts_file in sorted(ts_root.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(txt.splitlines(), 1):
            code = strip_line_comment(line)
            if re.search(r":\s*any\b|\bas\s+any\b", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `: any` / `as any` escape in frontend TypeScript")
            if ts_root_rel == "ui/core" and re.search(r"window\.__IMP_", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `window.__IMP_` global in ESM core slice")
            if ts_root_rel == "ui/core" and re.search(r"window\.(?:IMP_|TMUX_)", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "pure core layer must not touch `window.IMP_*` or `window.TMUX_*`")
for pui in plugin_ui_dirs:
    for ts_file in sorted(pui.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        if "/dist/" in f"/{rel}" or "/tests/" in f"/{rel}":
            continue
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(txt.splitlines(), 1):
            code = strip_line_comment(line)
            if re.search(r":\s*any\b|\bas\s+any\b", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `: any` / `as any` escape in plugin UI TypeScript")
            if re.search(r"window\.(?:__IMP_|IMP_|TMUX_)", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "plugin UI must not touch legacy `window.__IMP_` / `window.IMP_*` / `window.TMUX_*`")

# 10b: Layer DAG & pure core/components isolation + zero cross-plugin imports in plugins/*/ui
for sdk_or_comp in (ui_dir / "components", ui_dir / "core", ui_dir / "theme"):
    if not sdk_or_comp.is_dir():
        continue
    is_core_layer = sdk_or_comp.name == "core"
    for ts_file in sorted(sdk_or_comp.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(txt.splitlines(), 1):
            code = strip_line_comment(line)
            if not is_core_layer:
                if re.search(r"window\.__IMP_", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure component/theme layer must not read `window.__IMP_`")
                if re.search(r"window\.IMP\b", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure component/theme layer must not read `window.IMP`")
                if re.search(r"""fetch\(\s*['"]/api/""", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure component/theme layer must not call `/api/` directly")
            m_imp = re.search(r"""from\s+['"]([^'"]+)['"]""", code)
            if m_imp:
                spec = m_imp.group(1)
                if "plugins/" in spec or "widgets/" in spec or "assets/" in spec or "sdk/" in spec:
                    add_finding("frontend-dag", f"{rel}:{lineno}", f"Layer 2/3 pure core/component/theme must not import `{spec}`")
for pui in plugin_ui_dirs:
    for ts_file in sorted(pui.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        if "/dist/" in f"/{rel}" or "/tests/" in f"/{rel}":
            continue
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(txt.splitlines(), 1):
            code = strip_line_comment(line)
            m_imp = re.search(r"""from\s+['"]([^'"]+)['"]""", code)
            if m_imp:
                spec = m_imp.group(1)
                if "plugins/" in spec or (spec.startswith("..") and "/ui/" in spec):
                    add_finding("frontend-dag", f"{rel}:{lineno}", f"plugin UI must not cross-import another plugin (`{spec}`)")

# 10d: token-and-primitive-purity (zero rogue tablists, zero !important, zero raw #hex in ESM slices + plugins/*/ui)
TABLIST_ALLOW_FILES = frozenset({"ui/components/tabs.ts"})
for ts_file in sorted(
    [p for sub in ("ui/core", "ui/components") if (root / sub).is_dir() for p in (root / sub).rglob("*.ts")]
    + [p for pui in plugin_ui_dirs for p in pui.rglob("*.ts") if "/dist/" not in p.as_posix() and "/tests/" not in p.as_posix()]
):
    rel = ts_file.relative_to(root).as_posix()
    txt = ts_file.read_text(encoding="utf-8", errors="ignore")
    for lineno, line in enumerate(txt.splitlines(), 1):
        code = strip_line_comment(line)
        if rel not in TABLIST_ALLOW_FILES and re.search(r"""role\s*[:=]\s*['"]tablist['"]""", code):
            add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "rogue `role=\"tablist\"` outside ui/components/tabs.ts")
        if "!important" in code:
            add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "forbidden `!important` in ESM UI source")
        if re.search(r"#[0-9a-fA-F]{3,8}\b", code):
            add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "raw `#hex` color forbidden in ESM UI source; use `--imp-*` tokens")

# 10d-motion: 120Hz compositor-only CSS contract across v2 theme, components, gallery & plugins
_COMPOSITED_MOTION_PROPS = frozenset({
    "transform", "opacity", "clip-path", "filter", "translate", "scale", "rotate",
    "overlay", "display", "visibility", "none", "initial", "inherit", "unset", "revert", "revert-layer",
})
_MOTION_KEYWORDS = frozenset({
    "ease", "ease-in", "ease-out", "ease-in-out", "linear", "step-start", "step-end",
    "allow-discrete", "normal", "var", "cubic-bezier", "steps", "calc", "max", "min", "clamp",
})
_v2_motion_css = sorted(
    list((ui_dir / "theme").glob("*.css"))
    + list((ui_dir / "theme" / "themes").glob("*.css"))
    + list((ui_dir / "components").glob("*.css"))
    + list((ui_dir / "gallery").glob("*.css"))
    + list((root / "plugins").glob("*/ui/*.css"))
)
def _strip_css_parens(src: str) -> str:
    buf, depth = [], 0
    for ch in src:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth = max(0, depth - 1)
        elif depth == 0:
            buf.append(ch)
    return "".join(buf)

def _split_css_commas(src: str) -> list[str]:
    parts, buf, depth = [], [], 0
    for ch in src:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth = max(0, depth - 1)
        if ch == "," and depth == 0:
            parts.append("".join(buf))
            buf = []
        else:
            buf.append(ch)
    parts.append("".join(buf))
    return parts

for css_path in _v2_motion_css:
    rel_css = css_path.relative_to(root).as_posix()
    if not css_path.is_file():
        continue
    css_nc = re.sub(
        r"/\*.*?\*/|\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'",
        lambda m: "\n" * m.group(0).count("\n") if m.group(0).startswith("/*") else '""',
        css_path.read_text(encoding="utf-8", errors="ignore"),
        flags=re.S,
    )
    for mt in re.finditer(r"(?<![-\w])(transition(?:-property)?)\s*:\s*([^;{}]+)", css_nc):
        kind, val = mt.group(1), mt.group(2).strip()
        lineno = css_nc.count("\n", 0, mt.start()) + 1
        for clause in _split_css_commas(val):
            toks = [
                t for t in re.findall(r"(?<![0-9.\w-])(?:--[\w-]+|[A-Za-z][\w-]*)", _strip_css_parens(clause))
                if t.lower() not in _MOTION_KEYWORDS
            ]
            if kind == "transition" and not toks and clause.strip():
                add_finding(
                    "token-and-primitive-purity",
                    f"{rel_css}:{lineno}",
                    "implicit `transition: all` (missing explicit property) breaks 120Hz budget; name transform/opacity explicitly",
                )
                continue
            props = toks if kind == "transition-property" else toks[:1]
            for prop in props:
                pl = prop.lower()
                if kind == "transition-property" and pl == "none":
                    add_finding(
                        "token-and-primitive-purity",
                        f"{rel_css}:{lineno}",
                        "dead `transition-property: none`; remove the unused transition declaration",
                    )
                elif pl not in _COMPOSITED_MOTION_PROPS:
                    add_finding(
                        "token-and-primitive-purity",
                        f"{rel_css}:{lineno}",
                        f"non-composited `{kind}: {prop}` breaks 120Hz budget; animate only transform/opacity/clip-path/filter",
                    )
    for mk in re.finditer(r"@keyframes\s+([\w-]+)\s*\{((?:[^{}]|\{[^{}]*\})*)\}", css_nc):
        kf_name, kf_body = mk.group(1), mk.group(2)
        lineno = css_nc.count("\n", 0, mk.start()) + 1
        for mp in re.finditer(r"\{([^{}]*)\}", kf_body):
            for decl in mp.group(1).split(";"):
                if ":" not in decl:
                    continue
                kp = decl.split(":", 1)[0].strip().lower()
                if kp and kp not in _COMPOSITED_MOTION_PROPS:
                    add_finding(
                        "token-and-primitive-purity",
                        f"{rel_css}:{lineno}",
                        f"`@keyframes {kf_name}` animates non-composited property `{kp}` (only transform/opacity/clip-path/filter permitted)",
                    )
    for ms in re.finditer(r"(?<![-\w])steps\s*\(", css_nc):
        lineno = css_nc.count("\n", 0, ms.start()) + 1
        add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", "quantized `steps()` timing function prohibited in 120Hz v2 CSS")
    for mb in re.finditer(r"(?<![-\w])(?:-webkit-)?backdrop-filter\s*:\s*(?!none\b)", css_nc):
        lineno = css_nc.count("\n", 0, mb.start()) + 1
        add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", "`backdrop-filter` prohibited in 120Hz v2 CSS (mobile 4x-CPU frame-drop hazard)")
    for mw in re.finditer(r"([^{}]+)\{[^{}]*(?<![-\w])will-change\s*:\s*([^;{}]+)", css_nc):
        w_sel, w_val = mw.group(1).strip(), mw.group(2).strip().lower()
        if w_val not in ("auto", "initial", "unset", "revert", "revert-layer") and not re.search(
            r"data-(?:animating|dragging|swiping)|data-nav-state=['\"]exiting['\"]", w_sel
        ):
            lineno = css_nc.count("\n", 0, mw.start()) + 1
            add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", f"permanent unscoped `will-change: {w_val}` wastes GPU memory; scope strictly to transient animation/drag state")
    for msc in re.finditer(r"@scope\s*\([^)]*\)(?:\s*to\s*\([^)]*\))?\s*\{", css_nc):
        si, sd = msc.end(), 1
        while si < len(css_nc) and sd > 0:
            sd += (css_nc[si] == "{") - (css_nc[si] == "}")
            si += 1
        sc_body, sc_base = css_nc[msc.end():si - 1], css_nc.count("\n", 0, msc.end()) + 1
        for mrs in re.finditer(r"([^{};]+)\{", sc_body):
            sg = mrs.group(1).strip()
            if sg.startswith("@"):
                continue
            for sel in _split_css_commas(sg):
                s = sel.strip()
                if re.search(r"(?:^|[\s>+~])(?::root|html)(?![-\w])", s) and ":scope" not in s and "&" not in s:
                    lineno = sc_base + sc_body.count("\n", 0, mrs.start())
                    add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", f"dead `@scope` ancestor selector `{s}` (missing `:scope` or `&`; implicitly becomes `:where(:scope) :root...`)")

# 10e: api-and-door-parity (DoorClass/sealConfirmHandler contract + zero raw fetch('/api/') in components/theme + client<->server route parity)
doors_ts = ui_dir / "core" / "doors.ts"
if doors_ts.is_file():
    dtxt = doors_ts.read_text(encoding="utf-8", errors="ignore")
    for req_sym in ("DoorClass", "sealConfirmHandler", "clampTaintedManifest", "canRead", "canWrite"):
        if req_sym not in dtxt:
            add_finding("api-and-door-parity", "ui/core/doors.ts", f"missing required v2 door contract `{req_sym}`")

for esm_sub in ("ui/components", "ui/theme"):
    p_sub = root / esm_sub
    if not p_sub.is_dir():
        continue
    for ts_file in sorted(p_sub.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        for lineno, line in enumerate(ts_file.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
            code = strip_line_comment(line)
            if re.search(r"""\bfetch\s*\(\s*['"`]/api/""", code):
                add_finding("api-and-door-parity", f"{rel}:{lineno}", "direct `fetch('/api/...')` forbidden in components/theme; route via `@imp/core/state`")

server_api_routes = set()
for rs_file in sorted((ui_dir / "src").glob("*.rs")):
    server_api_routes.update(re.findall(r'\.route\(\s*"(/api/[^"]+)"', rs_file.read_text(encoding="utf-8", errors="ignore")))
if server_api_routes:
    for ts_file in sorted(
        [p for ts_sub in ("ui/core", "ui/components", "ui/theme") if (root / ts_sub).is_dir() for p in (root / ts_sub).rglob("*.ts")]
        + [p for pui in plugin_ui_dirs for p in pui.rglob("*.ts") if "/dist/" not in p.as_posix() and "/tests/" not in p.as_posix()]
    ):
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

# 10f: feature-map-sync (unified flywheel skill UI architecture + feature-map forward coverage & reverse path freshness)
ui_skill_md = root / "plugins" / "flywheel" / "skills" / "flywheel" / "references" / "ui-architecture.md"
ui_fmap_md = root / "plugins" / "flywheel" / "skills" / "flywheel" / "references" / "ui-feature-map.md"
if not ui_skill_md.is_file() or not ui_fmap_md.is_file():
    add_finding("feature-map-sync", "plugins/flywheel/skills/flywheel/references/", "missing ui-architecture.md or ui-feature-map.md")
else:
    fmap_txt = ui_fmap_md.read_text(encoding="utf-8")
    for sub in ("theme", "core", "components", "static", "skills"):
        sdir = ui_dir / sub
        if sdir.is_dir() and f"ui/{sub}/" not in fmap_txt:
            add_finding("feature-map-sync", "plugins/flywheel/skills/flywheel/references/ui-feature-map.md", f"missing inventory coverage for `ui/{sub}/`")
    for plug_ui in sorted(plugins_dir.glob("*/ui")):
        if plug_ui.is_dir():
            plug_ui_rel = plug_ui.relative_to(root).as_posix() + "/"
            if plug_ui_rel not in fmap_txt:
                add_finding("feature-map-sync", "plugins/flywheel/skills/flywheel/references/ui-feature-map.md", f"missing plugin UI coverage for `{plug_ui_rel}`")
    ui_core_dir = ui_dir / "core"
    if ui_core_dir.is_dir():
        for core_sub in sorted(d.name for d in ui_core_dir.iterdir() if d.is_dir() and d.name != "dist"):
            if f"ui/core/{core_sub}/" not in fmap_txt:
                add_finding("feature-map-sync", "plugins/flywheel/skills/flywheel/references/ui-feature-map.md", f"missing core runtime module `ui/core/{core_sub}/`")
    for m_path in re.finditer(r"`((?:ui|plugins|skills)/[a-zA-Z0-9_./-]+)`", fmap_txt):
        cited = m_path.group(1).rstrip("/")
        if "*" in cited or ".." in cited:
            continue
        if not (root / cited).exists():
            add_finding("feature-map-sync", "plugins/flywheel/skills/flywheel/references/ui-feature-map.md", f"stale cited path `{cited}` does not exist on disk")

# 10g: bundle-and-supply-chain (zero external CDN script/style imports; sealed WIDGET_FRAME_CSP; bundle size budget; zero networked package installs)
for sub_dir in [ui_dir / "theme", ui_dir / "components", ui_dir / "core", ui_dir / "skills"] + plugin_ui_dirs:
    if not sub_dir.is_dir():
        continue
    for fpath in sorted(sub_dir.rglob("*")):
        if not fpath.is_file() or fpath.suffix not in (".ts", ".css", ".html") or "/dist/" in fpath.as_posix() or "/tests/" in fpath.as_posix():
            continue
        rel = fpath.relative_to(root).as_posix()
        txt = fpath.read_text(encoding="utf-8", errors="ignore")
        if re.search(r"""(?:<script[^>]+src=|<link[^>]+href=|@import\s+url\(|from\s+)['"]https?://""", txt):
            add_finding("bundle-and-supply-chain", rel, "forbidden external http(s) script/stylesheet/module import")

sys.path.insert(0, str(Path(sys.argv[4]).resolve()))
from _js_minify import (  # noqa: E402
    EXCLUDED_CORE_BUDGET_REL as excluded_v2_core_rel,
    compute_asset_manifest_hash,
    minify_css,
    minify_js_bytes as _raw_minify_js_bytes,
    tokenize_js,
)

_MINIFY_JS_CACHE: dict[str, bytes] = {}


def minify_js_bytes(src: str) -> bytes:
    cached = _MINIFY_JS_CACHE.get(src)
    if cached is None:
        cached = _raw_minify_js_bytes(src)
        _MINIFY_JS_CACHE[src] = cached
    return cached

# Collect v2 @imp/core ESM outputs across ui/core/dist/**/*.js and ui/core/*/dist/*.js.
v2_core_map: dict[str, Path] = {}
core_dist_dir = ui_dir / "core" / "dist"
if core_dist_dir.is_dir():
    for p in sorted(core_dist_dir.rglob("*.js")):
        rel_c = p.relative_to(core_dist_dir).as_posix()
        if rel_c in excluded_v2_core_rel:
            continue
        v2_core_map[rel_c] = p
core_src_dir = ui_dir / "core"
if core_src_dir.is_dir():
    for sub in sorted(d for d in core_src_dir.iterdir() if d.is_dir() and d.name not in ("dist", "tests")):
        sub_dist = sub / "dist"
        if not sub_dist.is_dir():
            continue
        for p in sorted(sub_dist.glob("*.js")):
            rel_c = f"{sub.name}/{p.name}"
            if rel_c in excluded_v2_core_rel:
                continue
            v2_core_map.setdefault(rel_c, p)

# Unmangled comment/whitespace-stripped budgets (ui/SPEC.md §1.2 & §8.4; zero-bundler tsc build does
# not mangle identifiers; excludes legacy pre-M6 files, plot_math.js, sw.js, and transports/memory.js):
#   - per-module ui/core/dist/**/*.js <= 12 KiB (12 * 1024 B) stripped-gz
#   - cumulative 24-module @imp/core  <= 104 KiB (104 * 1024 B) joint stripped-gz (incl. lazy modules)
CORE_MODULE_BUDGET_GZ = 12 * 1024
CORE_TOTAL_BUDGET_GZ = 104 * 1024
v2_core_stripped: list[bytes] = []
for rel_c in sorted(v2_core_map):
    p = v2_core_map[rel_c]
    stripped = minify_js_bytes(p.read_text(encoding="utf-8", errors="ignore"))
    v2_core_stripped.append(stripped)
    mod_gz = len(gzip.compress(stripped, compresslevel=9, mtime=0))
    if mod_gz > CORE_MODULE_BUDGET_GZ:
        add_finding(
            "bundle-and-supply-chain",
            p.relative_to(root).as_posix(),
            f"@imp/core module '{rel_c}' {mod_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget (ui/SPEC.md §1.2)",
        )

v2_core_gz_bytes = (
    len(gzip.compress(b"\n".join(v2_core_stripped), compresslevel=9, mtime=0))
    if v2_core_stripped
    else 0
)
if v2_core_gz_bytes > CORE_TOTAL_BUDGET_GZ:
    add_finding(
        "bundle-and-supply-chain",
        "ui/core/dist/",
        f"@imp/core cumulative unmangled-stripped bundle {v2_core_gz_bytes}B gz exceeds 104KiB ({CORE_TOTAL_BUDGET_GZ}B) budget (ui/SPEC.md §1.2)",
    )

# Flagship Exemplar #12 hard budget: <imp-plot> (plot.js + plot.css) + plot_math.js <= 18 KiB stripped-gz (ui/SPEC.md §1.2, §7.2.2, §8.4).
PLOT_TOTAL_BUDGET_GZ = 18 * 1024
plot_math_js = ui_dir / "core" / "dist" / "plot_math.js"
plot_comp_js = ui_dir / "components" / "dist" / "plot.js"
plot_comp_css = ui_dir / "components" / "plot.css"
if plot_math_js.is_file() and plot_comp_js.is_file() and plot_comp_css.is_file():
    plot_total_gz = (
        len(gzip.compress(minify_js_bytes(plot_math_js.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
        + len(gzip.compress(minify_js_bytes(plot_comp_js.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
        + len(gzip.compress(minify_css(plot_comp_css.read_text(encoding="utf-8", errors="ignore")).encode("utf-8"), compresslevel=9, mtime=0))
    )
    if plot_total_gz > PLOT_TOTAL_BUDGET_GZ:
        add_finding(
            "bundle-and-supply-chain",
            "ui/components/dist/plot.js",
            f"<imp-plot> (plot.js + plot.css) + plot_math.js {plot_total_gz}B stripped-gz exceeds 18KiB ({PLOT_TOTAL_BUDGET_GZ}B) budget (ui/SPEC.md §1.2, §7.2.2)",
        )

# Per-module <= 12 KiB unmangled-stripped gz gate across v2 @imp/components (.js & paired .css; ui/SPEC.md §1.2).
comp_src_dir = ui_dir / "components"
comp_dist_dir = comp_src_dir / "dist"
if comp_dist_dir.is_dir():
    v2_comp_stems = sorted({p.stem for p in comp_src_dir.glob("*.css")} | ({"element"} if (comp_dist_dir / "element.js").is_file() else set()))
    for stem in v2_comp_stems:
        cp = comp_dist_dir / f"{stem}.js"
        if cp.is_file():
            c_js_gz = len(gzip.compress(minify_js_bytes(cp.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
            if c_js_gz > CORE_MODULE_BUDGET_GZ:
                add_finding(
                    "bundle-and-supply-chain",
                    cp.relative_to(root).as_posix(),
                    f"@imp/components module '{stem}.js' {c_js_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget",
                )
        css_p = comp_src_dir / f"{stem}.css"
        if css_p.is_file():
            c_css_gz = len(gzip.compress(minify_css(css_p.read_text(encoding="utf-8", errors="ignore")).encode("utf-8"), compresslevel=9, mtime=0))
            if c_css_gz > CORE_MODULE_BUDGET_GZ:
                add_finding(
                    "bundle-and-supply-chain",
                    css_p.relative_to(root).as_posix(),
                    f"@imp/components stylesheet '{stem}.css' {c_css_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget",
                )


# Hard gzipped budgets for theme.css (<= 4 KiB), boot.css (<= 8 KiB), & critical boot pack (<= 30 KiB)
# plus deterministic asset_manifest.json + embedded_assets.in integrity gate (ui/SPEC.md §1.2 & §8.4).
has_v2_theme = (ui_dir / "theme" / "tokens.css").is_file()
packed_theme_css = ui_dir / "dist" / "theme.css"
packed_boot_css = ui_dir / "dist" / "boot.css"
packed_boot_js = ui_dir / "dist" / "boot.js"
packed_index_html = ui_dir / "dist" / "index.html"
packed_manifest = ui_dir / "dist" / "asset_manifest.json"
packed_embedded = ui_dir / "dist" / "embedded_assets.in"
theme_css_gz = 0
boot_css_gz = 0
if packed_theme_css.is_file():
    theme_css_gz = len(gzip.compress(packed_theme_css.read_bytes(), compresslevel=9, mtime=0))
    if theme_css_gz > 4 * 1024:
        add_finding(
            "bundle-and-supply-chain",
            "ui/dist/theme.css",
            f"packed theme.css {theme_css_gz}B gz exceeds 4KiB ({4 * 1024}B) budget (ui/SPEC.md §1.2)",
        )
elif has_v2_theme:
    add_finding("bundle-and-supply-chain", "ui/dist/theme.css", "missing packed ui/dist/theme.css (run ui/scripts/build_frontend.sh)")

if packed_boot_css.is_file():
    boot_css_gz = len(gzip.compress(packed_boot_css.read_bytes(), compresslevel=9, mtime=0))
    if boot_css_gz > 8 * 1024:
        add_finding(
            "bundle-and-supply-chain",
            "ui/dist/boot.css",
            f"packed boot.css {boot_css_gz}B gz exceeds 8KiB ({8 * 1024}B) budget (ui/SPEC.md §1.2)",
        )

if packed_boot_js.is_file():
    boot_js_gz = len(
        gzip.compress(
            minify_js_bytes(packed_boot_js.read_text(encoding="utf-8", errors="ignore")),
            compresslevel=9,
            mtime=0,
        )
    )
    index_html_gz = (
        len(gzip.compress(packed_index_html.read_bytes(), compresslevel=9, mtime=0))
        if packed_index_html.is_file()
        else 0
    )
    critical_boot_gz = index_html_gz + theme_css_gz + boot_css_gz + boot_js_gz
    if critical_boot_gz > 30 * 1024:
        add_finding(
            "bundle-and-supply-chain",
            "ui/dist/boot.js",
            f"critical boot pack {critical_boot_gz}B gz exceeds 30KiB ({30 * 1024}B) budget (ui/SPEC.md §1.2)",
        )
elif has_v2_theme:
    add_finding("bundle-and-supply-chain", "ui/dist/boot.js", "missing packed ui/dist/boot.js (run ui/scripts/build_frontend.sh)")

if packed_manifest.is_file():
    try:
        mdata = json.loads(packed_manifest.read_text(encoding="utf-8"))
        mhash = mdata.get("asset_manifest_hash", "")
        massets = mdata.get("assets", {})
        if not (isinstance(mhash, str) and re.fullmatch(r"[0-9a-f]{16}", mhash)) or mdata.get("ui_version") != mhash:
            add_finding("bundle-and-supply-chain", "ui/dist/asset_manifest.json", "asset_manifest_hash/ui_version must be matching 16-hex SHA-256 prefix")
        elif isinstance(massets, dict) and massets and compute_asset_manifest_hash(massets) != mhash:
            add_finding("bundle-and-supply-chain", "ui/dist/asset_manifest.json", f"asset_manifest_hash '{mhash}' does not match canonical hash of assets table")
        if not isinstance(massets, dict) or "ui/boot.js" not in massets or "ui/theme.css" not in massets:
            add_finding("bundle-and-supply-chain", "ui/dist/asset_manifest.json", "asset_manifest.json must declare ui/boot.js and ui/theme.css")
        elif any(not k.startswith("ui/") or k.startswith("ui/gallery/") or ".." in k.split("/") for k in massets):
            add_finding("bundle-and-supply-chain", "ui/dist/asset_manifest.json", "asset_manifest.json must contain strictly non-gallery ui/* assets")
        elif packed_embedded.is_file():
            emb_keys = set(re.findall(r'path:\s*"([^"]+)"', packed_embedded.read_text(encoding="utf-8")))
            if emb_keys != set(massets):
                add_finding("bundle-and-supply-chain", "ui/dist/embedded_assets.in", "embedded_assets.in keys drifted from asset_manifest.json (run ui/scripts/build_frontend.sh)")
        elif has_v2_theme:
            add_finding("bundle-and-supply-chain", "ui/dist/embedded_assets.in", "missing ui/dist/embedded_assets.in (run ui/scripts/build_frontend.sh)")
    except Exception as exc:
        add_finding("bundle-and-supply-chain", "ui/dist/asset_manifest.json", f"invalid asset_manifest.json: {exc}")
elif has_v2_theme:
    add_finding("bundle-and-supply-chain", "ui/dist/asset_manifest.json", "missing ui/dist/asset_manifest.json (run ui/scripts/build_frontend.sh)")

# Shift-left plugin EMBEDDED_UI_ASSETS completeness: every plugin declaring
# `EMBEDDED_UI_ASSETS` in `plugins/<p>/src/lib.rs` (e.g. models, speech2text, swarm,
# workbench) must embed every `plugins/<p>/ui/dist/*.{js,css}` file AND every relative
# `./` (or `../`) ESM import/re-export target inside its embedded `.js` assets so
# standalone binaries without an on-disk `plugins/<p>/` tree never 404 on `/plugin-assets/*`.
if plugins_dir.is_dir():
    import posixpath as _emb_posixpath

    _emb_block_re = re.compile(
        r"pub\s+const\s+EMBEDDED_UI_ASSETS\s*:\s*&\[\(&str,\s*&\[u8\]\)\]\s*=\s*&\[(.*?)\];",
        re.DOTALL,
    )
    _emb_entry_re = re.compile(
        r'\(\s*"([^"]+)"\s*,\s*include_bytes!\(\s*"([^"]+)"\s*\)\s*,?\s*\)',
        re.DOTALL,
    )
    _js_lex_re = re.compile(
        r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|[A-Za-z_$][A-Za-z0-9_$]*|[(){}\[\];,.]|\S""",
        re.DOTALL,
    )

    def _extract_rel_esm_specs(src: str) -> list[str]:
        toks = [
            t
            for t in _js_lex_re.findall(src)
            if not (t.startswith("//") or t.startswith("/*"))
        ]
        specs: list[str] = []
        n = len(toks)
        i = 0
        while i < n:
            tok = toks[i]
            prev = toks[i - 1] if i > 0 else ""
            if tok == "import" and prev != ".":
                if i + 1 < n and toks[i + 1][:1] in ("'", '"'):
                    specs.append(toks[i + 1][1:-1])
                    i += 2
                    continue
                if i + 2 < n and toks[i + 1] == "(" and toks[i + 2][:1] in ("'", '"'):
                    specs.append(toks[i + 2][1:-1])
                    i += 3
                    continue
                j = i + 1
                while j < n and toks[j] != ";":
                    if toks[j] == "from" and j + 1 < n and toks[j + 1][:1] in ("'", '"'):
                        specs.append(toks[j + 1][1:-1])
                        j += 2
                        break
                    j += 1
                i = j
                continue
            if tok == "export" and prev != ".":
                j = i + 1
                if j < n and toks[j] == "type":
                    j += 1
                if j < n and toks[j] in ("{", "*"):
                    depth = 0
                    while j < n and toks[j] != ";":
                        if toks[j] == "{":
                            depth += 1
                        elif toks[j] == "}":
                            depth = max(0, depth - 1)
                        elif depth == 0 and toks[j] == "from" and j + 1 < n and toks[j + 1][:1] in ("'", '"'):
                            specs.append(toks[j + 1][1:-1])
                            break
                        elif depth == 0 and toks[j] not in ("*", "as") and not toks[j].isidentifier():
                            break
                        j += 1
            i += 1
        return [s for s in specs if s.startswith("./") or s.startswith("../")]

    for plib in sorted(plugins_dir.glob("*/src/lib.rs")):
        pdir = plib.parent.parent
        rel_lib = plib.relative_to(root).as_posix()
        lib_txt = plib.read_text(encoding="utf-8", errors="ignore")
        if "EMBEDDED_UI_ASSETS" not in lib_txt:
            continue
        m_blk = _emb_block_re.search(lib_txt)
        if not m_blk:
            add_finding(
                "plugin-embedded-ui-assets",
                rel_lib,
                "could not parse `pub const EMBEDDED_UI_ASSETS: &[(&str, &[u8])] = &[...];` table",
            )
            continue
        entries = _emb_entry_re.findall(m_blk.group(1))
        emb_paths: set[str] = set()
        for key, inc in entries:
            if key in emb_paths:
                add_finding("plugin-embedded-ui-assets", rel_lib, f"duplicate EMBEDDED_UI_ASSETS key `{key}`")
            emb_paths.add(key)
            expected_inc = f"../{key}"
            if inc != expected_inc:
                add_finding(
                    "plugin-embedded-ui-assets",
                    rel_lib,
                    f"EMBEDDED_UI_ASSETS key `{key}` embeds `{inc}` (expected `{expected_inc}`)",
                )
            elif not (pdir / key).is_file():
                add_finding(
                    "plugin-embedded-ui-assets",
                    rel_lib,
                    f"EMBEDDED_UI_ASSETS key `{key}` points to missing file `{(pdir / key).relative_to(root).as_posix()}`",
                )
        pdist = pdir / "ui" / "dist"
        if pdist.is_dir():
            disk_dist = sorted(
                f.relative_to(pdir).as_posix()
                for f in pdist.iterdir()
                if f.is_file() and f.suffix in (".js", ".css")
            )
            missing_dist = [k for k in disk_dist if k not in emb_paths]
            if missing_dist:
                add_finding(
                    "plugin-embedded-ui-assets",
                    rel_lib,
                    f"EMBEDDED_UI_ASSETS missing ui/dist asset(s): {', '.join(missing_dist)}",
                )
        for key in sorted(emb_paths):
            if not key.endswith(".js"):
                continue
            js_path = pdir / key
            if not js_path.is_file():
                continue
            js_src = js_path.read_text(encoding="utf-8", errors="ignore")
            base_dir = _emb_posixpath.dirname(key)
            for spec in _extract_rel_esm_specs(js_src):
                clean_spec = spec.split("?", 1)[0].split("#", 1)[0]
                if not clean_spec:
                    continue
                resolved = _emb_posixpath.normpath(_emb_posixpath.join(base_dir, clean_spec))
                if resolved.startswith("../") or resolved == "..":
                    add_finding(
                        "plugin-embedded-ui-assets",
                        rel_lib,
                        f"embedded JS `{key}` has escaping relative import `{spec}`",
                    )
                elif resolved not in emb_paths:
                    add_finding(
                        "plugin-embedded-ui-assets",
                        rel_lib,
                        f"embedded JS `{key}` imports `{spec}` (`{resolved}`), which is missing from EMBEDDED_UI_ASSETS",
                    )

sse_rs = ui_dir / "src" / "sse.rs"
if sse_rs.is_file():
    stxt = sse_rs.read_text(encoding="utf-8", errors="ignore")
    m_csp = re.search(r'const\s+WIDGET_FRAME_CSP[^=]*=\s*"([^"]+)"', stxt)
    if not m_csp or "default-src 'none'" not in m_csp.group(1) or "connect-src 'none'" not in m_csp.group(1):
        add_finding("bundle-and-supply-chain", "ui/src/sse.rs", "WIDGET_FRAME_CSP must enforce `default-src 'none'` and `connect-src 'none'`")

# Keep embedded `ui/dist/**` isolated in the zero-dep `impromptu_ui_assets` leaf crate so
# frontend rebuilds get a 100% cache hit on `impromptu_ui` compilation.
ui_build_file = ui_dir / "BUILD"
if ui_build_file.is_file():
    ub_txt = ui_build_file.read_text(encoding="utf-8", errors="ignore")
    m_ui_lib = re.search(r'rust_library\(\s*name\s*=\s*"impromptu_ui",.*?\n\)', ub_txt, flags=re.DOTALL)
    if m_ui_lib and (":ui_dist" in m_ui_lib.group(0) or "impromptu_ui_assets" in m_ui_lib.group(0)):
        add_finding(
            "ui-assets-leaf-isolation",
            "ui/BUILD",
            "`impromptu_ui` rust_library must not depend on `:ui_dist` or `:impromptu_ui_assets`; keep embedded assets in leaf target `impromptu_ui_assets`",
        )
ui_cargo_toml = ui_dir / "Cargo.toml"
if ui_cargo_toml.is_file():
    ui_deps = parse_cargo_deps(ui_cargo_toml)
    if "impromptu_ui_assets" in ui_deps:
        ui_cargo_txt = ui_cargo_toml.read_text(encoding="utf-8", errors="ignore")
        if not re.search(r"impromptu_ui_assets\s*=\s*\{[^}]*optional\s*=\s*true", ui_cargo_txt):
            add_finding(
                "ui-assets-leaf-isolation",
                "ui/Cargo.toml",
                "`impromptu_ui` [dependencies] may only declare `impromptu_ui_assets` with `optional = true` (required-features on bin); keep library builds asset-free",
            )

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

# Shift-left v2 component CSS hygiene & per-module <= 12 KiB stripped-gz budget (ui/SPEC.md §§1.2, 2.2, 5.1, 7.1, 8.4):
# every v2 `ui/components/*.css` must (a) reference only `--imp-*` tokens defined in `ui/theme/`
# (allowing component-private `--_*` variables and sealed M3-D public geometry hooks),
# (b) contain zero physical directional properties (`margin/padding/inset/border-{left,right}`,
# `border-{top,bottom}-{left,right}-radius`, `left`/`right`, `text-align|float|clear: left|right`),
# and (c) stay inside `@layer components` + `@scope (imp-...)`.
v2_theme_dir = ui_dir / "theme"
v2_comp_dir = ui_dir / "components"
if v2_theme_dir.is_dir() and v2_comp_dir.is_dir():
    theme_imp_tokens: set[str] = set()
    for tcss in sorted(v2_theme_dir.glob("*.css")):
        tclean = re.sub(r"/\*.*?\*/", "", tcss.read_text(encoding="utf-8", errors="ignore"), flags=re.S)
        theme_imp_tokens.update(re.findall(r"(--imp-[a-z0-9-]+)\s*:", tclean))
        theme_imp_tokens.update(re.findall(r"@property\s+(--imp-[a-z0-9-]+)\b", tclean))
    theme_ts = v2_theme_dir / "theme.ts"
    if theme_ts.is_file():
        theme_ts_clean = re.sub(r"/\*.*?\*/", "", theme_ts.read_text(encoding="utf-8", errors="ignore"), flags=re.S)
        for tline in theme_ts_clean.splitlines():
            theme_imp_tokens.update(re.findall(r"""['"](--imp-[a-z0-9-]+(?<!-))['"]""", strip_line_comment(tline)))
    sealed_comp_geom_vars: dict[str, set[str]] = {
        "ui/components/plot.css": {"--imp-plot-height"},
        "ui/components/skeleton.css": {"--imp-skeleton-height", "--imp-skeleton-size", "--imp-skeleton-width"},
        "ui/components/sparkline.css": {"--imp-sparkline-height", "--imp-sparkline-width"},
    }
    phys_css_re = re.compile(
        r"(?<![-\w])(?:"
        r"(?:margin|padding|inset)-(?:left|right)"
        r"|border-(?:left|right)(?:-(?:width|style|color))?"
        r"|border-(?:top|bottom)-(?:left|right)-radius"
        r"|(?:left|right)"
        r")\s*:"
        r"|(?<![-\w])(?:text-align|float|clear)\s*:\s*(?:left|right)\b",
        re.I,
    )
    for comp_css in sorted(v2_comp_dir.glob("*.css")):
        rel_css = comp_css.relative_to(root).as_posix()
        allowed_geom = sealed_comp_geom_vars.get(rel_css, set())
        raw_css = comp_css.read_text(encoding="utf-8", errors="ignore")
        nc_css = re.sub(r"/\*.*?\*/", lambda m: "\n" * m.group(0).count("\n"), raw_css, flags=re.S)
        ns_css = re.sub(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'', lambda m: '""' + "\n" * m.group(0).count("\n"), nc_css)
        def _css_blocks(src: str) -> list[tuple[str, str]]:
            out: list[tuple[str, str]] = []
            idx, end = 0, len(src)
            while idx < end:
                while idx < end and src[idx].isspace():
                    idx += 1
                if idx >= end:
                    break
                ob = src.find("{", idx)
                if ob < 0:
                    out.append((" ".join(src[idx:].split()), ""))
                    break
                hdr = " ".join(src[idx:ob].split())
                depth, cur = 1, ob + 1
                while cur < end and depth > 0:
                    depth += (src[cur] == "{") - (src[cur] == "}")
                    cur += 1
                out.append((hdr, src[ob + 1 : cur - 1] if depth == 0 else ""))
                idx = cur
            return out
        top_blocks = _css_blocks(ns_css)
        kebab = comp_css.stem.replace("_", "-")
        has_scope = False
        if not top_blocks or any(h != "@layer components" for h, _ in top_blocks):
            add_finding("v2-component-css", rel_css, "every top-level block in a v2 component stylesheet must be `@layer components { ... }`")
        else:
            for _, lbody in top_blocks:
                for ihdr, _ in _css_blocks(lbody):
                    if re.match(r"^@scope\s*\(\s*imp-[a-z0-9-]+", ihdr):
                        has_scope = True
                    elif re.match(r"^@keyframes\s+imp-[a-z0-9-]+$", ihdr) or re.match(rf"^\.imp-{re.escape(kebab)}-[a-z0-9-]+(?::[a-z0-9:()-]+)?$", ihdr):
                        continue
                    else:
                        add_finding("v2-component-css", rel_css, f"unscoped rule `{ihdr}` inside `@layer components`; nest inside `@scope (imp-{kebab})`")
            if not has_scope:
                add_finding("v2-component-css", rel_css, f"v2 component stylesheet must wrap rules in `@scope (imp-{kebab})`")
        for vm in re.finditer(r"var\(\s*(--[A-Za-z0-9_-]+)", ns_css):
            vname = vm.group(1)
            if vname.startswith("--_") or vname in allowed_geom:
                continue
            if not vname.startswith("--imp-") or vname not in theme_imp_tokens:
                ln = ns_css.count("\n", 0, vm.start()) + 1
                add_finding("v2-component-css", f"{rel_css}:{ln}", f"undefined custom property `{vname}` (use a canonical `ui/theme/` `--imp-*` token or component-private `--_*`)")
        for dm in re.finditer(r"(--imp-[A-Za-z0-9_-]+)\s*:", ns_css):
            dname = dm.group(1)
            if dname not in theme_imp_tokens and dname not in allowed_geom:
                ln = ns_css.count("\n", 0, dm.start()) + 1
                add_finding("v2-component-css", f"{rel_css}:{ln}", f"undeclared `--imp-*` property `{dname}` (use component-private `--_*` or define in `ui/theme/`)")
        for pm in phys_css_re.finditer(ns_css):
            ln = ns_css.count("\n", 0, pm.start()) + 1
            add_finding("v2-component-css", f"{rel_css}:{ln}", f"physical directional CSS `{pm.group(0).strip()}` forbidden in v2 components; use CSS Logical Properties")
        comp_js = v2_comp_dir / "dist" / f"{comp_css.stem}.js"
        if comp_js.is_file():
            comp_gz = len(gzip.compress(minify_js_bytes(comp_js.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
            if comp_gz > CORE_MODULE_BUDGET_GZ:
                add_finding(
                    "bundle-and-supply-chain",
                    comp_js.relative_to(root).as_posix(),
                    f"v2 component module '{comp_js.name}' {comp_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget (ui/SPEC.md §1.2)",
                )

# 10h: ui-cdp-coverage-and-guard (v2 core submodules & plugin UIs declare headless Chrome CDP suites + fail-closed IMP_REQUIRE_CDP=1 guard; runtime execution verified in verifiers/test.sh)
CORE_SUB_CDP_TESTS = {
    "transports": ["m2a_sync_cdp.test.ts"],
    "webmcp": ["m2b_core_cdp.test.ts"],
}
ui_tests_dir = ui_dir / "tests"
core_sub_dir = ui_dir / "core"
if core_sub_dir.is_dir():
    for mod in sorted(d.name for d in core_sub_dir.iterdir() if d.is_dir() and d.name != "dist"):
        mapped = CORE_SUB_CDP_TESTS.get(mod)
        if not mapped:
            add_finding("ui-cdp-coverage-and-guard", f"ui/core/{mod}/", f"UI module `ui/core/{mod}` has no mapped headless Chrome CDP test suite in verifiers/doctor.sh")
            continue
        for tname in mapped:
            tp = ui_tests_dir / tname
            if not tp.is_file():
                add_finding("ui-cdp-coverage-and-guard", f"ui/tests/{tname}", f"mapped CDP test for `ui/core/{mod}` does not exist")
for pui in plugin_ui_dirs:
    cdp_suites = sorted((pui / "tests").glob("*_cdp.test.ts")) if (pui / "tests").is_dir() else []
    if not cdp_suites:
        add_finding("ui-cdp-coverage-and-guard", pui.relative_to(root).as_posix(), f"plugin UI `{pui.relative_to(root).as_posix()}` has no `tests/*_cdp.test.ts` headless Chrome suite")

for helper_rel, req_toks in (
    ("ui/tests/common.rs", ("IMP_REQUIRE_CDP", "require_chrome_or_skip", "Some(77)")),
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

# 10h (v2 CEM 2.1.0, /llms.txt, dev fixture parity, 0 prod gallery leaks & <= 30 KiB gz critical boot; ui/SPEC.md §§1.2, 8.4):
v2_css_stems = sorted(p.stem for p in (ui_dir / "components").glob("*.css")) if (ui_dir / "components").is_dir() else []
if has_v2_theme and v2_css_stems:
    import hashlib as _hashlib

    gen_cem_script = ui_dir / "scripts" / "gen_cem.ts"
    cem_path = ui_dir / "dist" / "custom-elements.json"
    llms_path = ui_dir / "dist" / "llms.txt"
    fixtures_dir = ui_dir / "gallery" / "fixtures"
    iso_ts_re = re.compile(r"\b20\d{2}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\b")

    if not gen_cem_script.is_file():
        add_finding("cem-llms-and-fixture-parity", "ui/scripts/gen_cem.ts", "missing deterministic CEM 2.1.0 + /llms.txt generator")
    if not cem_path.is_file():
        add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", "missing ui/dist/custom-elements.json (run ui/scripts/build_frontend.sh)")
    if not llms_path.is_file():
        add_finding("cem-llms-and-fixture-parity", "ui/dist/llms.txt", "missing ui/dist/llms.txt (run ui/scripts/build_frontend.sh)")

    # Run gen_cem.ts --check via Node.js >= 22.18 (fail closed if explicit NODE_BIN is invalid).
    explicit_node = os.environ.get("NODE_BIN")
    if explicit_node is not None and explicit_node != "":
        explicit_node_p = Path(explicit_node)
        if not (explicit_node_p.is_file() and os.access(explicit_node_p, os.X_OK)):
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/scripts/gen_cem.ts",
                f"explicit NODE_BIN={explicit_node!r} is missing or not executable",
            )
            node_bin = None
        else:
            node_bin = explicit_node
    else:
        node_bin = shutil.which("node")
        if not node_bin and gen_cem_script.is_file():
            print(
                "  ⚠ WARN [doctor #10h]: node not in PATH (set NODE_BIN); skipping live gen_cem.ts --check (enforcing manifest SHA-256 + 1:1 bijection)",
                file=sys.stderr,
            )
    if node_bin and gen_cem_script.is_file():
        cem_res = subprocess.run(
            [
                node_bin,
                "--experimental-strip-types",
                "--no-warnings",
                str(gen_cem_script),
                "--check",
                "--root",
                str(root),
            ],
            capture_output=True,
            text=True,
        )
        if cem_res.returncode != 0:
            err_lines = (cem_res.stderr or cem_res.stdout or "gen_cem.ts --check failed").strip().splitlines()
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/dist/custom-elements.json",
                err_lines[-1].strip() if err_lines else "gen_cem.ts --check failed",
            )

    # Cryptographic SHA-256 drift check against asset_manifest.json (catches 1-byte mutations even without node in PATH)
    # and strict zero gallery/fixture leak verification across asset_manifest.json + embedded_assets.in.
    if packed_manifest.is_file():
        try:
            m10h = json.loads(packed_manifest.read_text(encoding="utf-8"))
            m10h_assets = m10h.get("assets", {})
            if isinstance(m10h_assets, dict):
                bad_prod = sorted(k for k in m10h_assets if "gallery" in k or "fixture" in k)
                if bad_prod:
                    add_finding(
                        "cem-llms-and-fixture-parity",
                        "ui/dist/asset_manifest.json",
                        f"dev-only gallery/fixture asset(s) leaked into prod manifest: {bad_prod[:5]}",
                    )
            gdocs = m10h.get("generated_docs")
            if not isinstance(gdocs, dict):
                add_finding(
                    "cem-llms-and-fixture-parity",
                    "ui/dist/asset_manifest.json",
                    "asset_manifest.json missing generated_docs digests for custom-elements.json & llms.txt",
                )
            else:
                for doc_name, doc_fp in (("custom-elements.json", cem_path), ("llms.txt", llms_path)):
                    meta = gdocs.get(doc_name)
                    if not isinstance(meta, dict) or not isinstance(meta.get("sha256"), str):
                        add_finding(
                            "cem-llms-and-fixture-parity",
                            f"ui/dist/{doc_name}",
                            f"asset_manifest.json missing generated_docs['{doc_name}'] sha256",
                        )
                    elif doc_fp.is_file():
                        raw_doc = doc_fp.read_bytes()
                        actual_sha = _hashlib.sha256(raw_doc).hexdigest()
                        if actual_sha != meta["sha256"] or len(raw_doc) != meta.get("bytes"):
                            add_finding(
                                "cem-llms-and-fixture-parity",
                                f"ui/dist/{doc_name}",
                                f"ui/dist/{doc_name} drifted from generated_docs sha256 (run ui/scripts/build_frontend.sh)",
                            )
        except Exception as exc:
            add_finding("cem-llms-and-fixture-parity", "ui/dist/asset_manifest.json", f"invalid asset_manifest.json: {exc}")

    if packed_embedded.is_file():
        emb_txt = packed_embedded.read_text(encoding="utf-8", errors="ignore")
        if "gallery/" in emb_txt or ".fixture." in emb_txt:
            add_finding("cem-llms-and-fixture-parity", "ui/dist/embedded_assets.in", "dev-only gallery/fixture entry leaked into embedded_assets.in")

    # 1:1:1:1 bijection: paired v2 ui/components/<stem>.{ts,css} <-> CEM 2.1.0 <-> llms.txt <-> ui/gallery/fixtures/<stem>.fixture.ts.
    expected_mod_paths = {f"ui/components/{s}.js": s for s in v2_css_stems}
    expected_tags = {s: f"imp-{s.replace('_', '-')}" for s in v2_css_stems}
    for s in v2_css_stems:
        if not (ui_dir / "components" / f"{s}.ts").is_file():
            add_finding("cem-llms-and-fixture-parity", f"ui/components/{s}.css", f"missing paired ui/components/{s}.ts")
        if not (fixtures_dir / f"{s}.fixture.ts").is_file():
            add_finding("cem-llms-and-fixture-parity", f"ui/components/{s}.ts", f"missing dev gallery fixture ui/gallery/fixtures/{s}.fixture.ts")
    if fixtures_dir.is_dir():
        fix_stems = sorted(p.name[: -len(".fixture.ts")] for p in fixtures_dir.glob("*.fixture.ts"))
        extra_fix = sorted(set(fix_stems) - set(v2_css_stems))
        if extra_fix:
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/gallery/fixtures/",
                f"orphan fixture(s) without paired v2 component: {extra_fix[:5]}",
            )

    if cem_path.is_file():
        cem_raw = cem_path.read_text(encoding="utf-8", errors="replace")
        if iso_ts_re.search(cem_raw):
            add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", "non-deterministic ISO timestamp found in custom-elements.json")
        try:
            cem_obj = json.loads(cem_raw)
            if cem_obj.get("schemaVersion") != "2.1.0":
                add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", f"expected CEM schemaVersion '2.1.0', got {cem_obj.get('schemaVersion')!r}")
            cem_mods = cem_obj.get("modules")
            if not isinstance(cem_mods, list):
                add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", "CEM 'modules' must be a list")
            else:
                seen_paths: dict[str, dict] = {}
                for mod in cem_mods:
                    mpath = mod.get("path") if isinstance(mod, dict) else None
                    if not isinstance(mpath, str) or mpath in seen_paths:
                        add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", f"invalid or duplicate CEM module path {mpath!r}")
                        continue
                    seen_paths[mpath] = mod
                missing_cem = sorted(set(expected_mod_paths) - set(seen_paths))
                extra_cem = sorted(set(seen_paths) - set(expected_mod_paths))
                if missing_cem:
                    add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", f"v2 component(s) missing from CEM: {missing_cem[:5]}")
                if extra_cem:
                    add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", f"non-v2 or legacy module(s) leaked into CEM: {extra_cem[:5]}")
                for mpath, s in sorted(expected_mod_paths.items()):
                    mod = seen_paths.get(mpath)
                    if not mod:
                        continue
                    decls = [d for d in mod.get("declarations", []) if isinstance(d, dict) and d.get("customElement") is True]
                    want_tag = expected_tags[s]
                    if len(decls) != 1 or decls[0].get("tagName") != want_tag:
                        add_finding("cem-llms-and-fixture-parity", mpath, f"expected 1 customElement declaration for <{want_tag}>")
                        continue
                    ce_exports = [e for e in mod.get("exports", []) if isinstance(e, dict) and e.get("kind") == "custom-element-definition" and e.get("name") == want_tag]
                    if len(ce_exports) != 1:
                        add_finding("cem-llms-and-fixture-parity", mpath, f"missing custom-element-definition export for <{want_tag}>")
                    custom = decls[0].get("custom") if isinstance(decls[0].get("custom"), dict) else {}
                    if custom.get("cssLayer") != "components" or not custom.get("cssScope"):
                        add_finding("cem-llms-and-fixture-parity", mpath, "CEM declaration missing custom.cssLayer='components' or custom.cssScope")
                    ts_p = ui_dir / "components" / f"{s}.ts"
                    if ts_p.is_file():
                        ts_txt = ts_p.read_text(encoding="utf-8", errors="ignore")
                        src_drv = bool(re.search(r"\battachDrivable\s*\(|\bdrivable\s*\(\s*\)\s*:\s*DrivableSpec\b", ts_txt))
                        drv_meta = custom.get("drivable") if isinstance(custom.get("drivable"), dict) else {}
                        if src_drv and not drv_meta.get("registered"):
                            add_finding("cem-llms-and-fixture-parity", mpath, f"<{want_tag}> uses attachDrivable/drivable() but CEM drivable.registered is false")
        except Exception as exc:
            add_finding("cem-llms-and-fixture-parity", "ui/dist/custom-elements.json", f"invalid custom-elements.json: {exc}")

    if llms_path.is_file():
        llms_bytes = llms_path.read_bytes()
        if len(llms_bytes) > 16 * 1024:
            add_finding("cem-llms-and-fixture-parity", "ui/dist/llms.txt", f"llms.txt {len(llms_bytes)}B exceeds 16KiB ({16 * 1024}B) budget (ui/SPEC.md §1.2)")
        llms_txt = llms_bytes.decode("utf-8", errors="replace")
        if iso_ts_re.search(llms_txt):
            add_finding("cem-llms-and-fixture-parity", "ui/dist/llms.txt", "non-deterministic ISO timestamp found in llms.txt")
        llms_entries = dict(re.findall(r"^- `<(imp-[a-z0-9-]+)>` \(`(ui/components/[a-z0-9_]+\.js)`\)", llms_txt, flags=re.M))
        want_llms = {expected_tags[s]: f"ui/components/{s}.js" for s in v2_css_stems}
        if llms_entries != want_llms:
            miss_l = sorted(set(want_llms) - set(llms_entries))
            extra_l = sorted(set(llms_entries) - set(want_llms))
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/dist/llms.txt",
                f"llms.txt component table drifted from v2 components (missing={miss_l[:5]}, extra={extra_l[:5]})",
            )
        llms_tokens = set(re.findall(r"--imp-[a-z0-9-]+", llms_txt))
        theme_ts_file = ui_dir / "theme" / "theme.ts"
        if theme_ts_file.is_file():
            m_tok = re.search(r"THEME_TOKEN_NAMES\s*=\s*Object\.freeze\(\[([\s\S]*?)\]", theme_ts_file.read_text(encoding="utf-8", errors="ignore"))
            if m_tok:
                want_tokens = set(re.findall(r"'(--imp-[a-z0-9-]+)'", m_tok.group(1)))
                miss_tok = sorted(want_tokens - llms_tokens)
                if miss_tok:
                    add_finding("cem-llms-and-fixture-parity", "ui/dist/llms.txt", f"llms.txt missing semantic theme token(s): {miss_tok[:5]}")

    # Initial boot payload budgets (verifiers/_js_minify.{minify_js_bytes,minify_css}, gzip -9 mtime=0; ui/SPEC.md §§1.2, 9):
    #   (i)  Packed initial boot (ui/dist/theme.css + ui/dist/boot.css + ui/dist/boot.js) <= 30,720 B (30 KiB).
    #   (ii) True BFS transitive static-import <imp-shell> boot closure (ui/dist/theme.css + ui/dist/boot.css
    #        + ui/components/shell.css + all static ESM imports/re-exports reachable from ui/components/dist/shell.js)
    #        <= 30,720 B (30 KiB) per-file and concatenated, with deferred interaction-time `import('./...')`
    #        validated to resolve on disk and rejected if non-literal, top-level/IIFE, or inside eager mount hooks.
    import posixpath as _posixpath

    PACKED_BOOT_MAX_GZ = 30 * 1024  # 30,720 B
    SHELL_BOOT_MAX_GZ = 30 * 1024  # 30,720 B
    if packed_theme_css.is_file() and packed_boot_css.is_file() and packed_boot_js.is_file():
        packed_boot_total_gz = theme_css_gz + boot_css_gz + boot_js_gz
        if packed_boot_total_gz > PACKED_BOOT_MAX_GZ:
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/dist/boot.js",
                f"packed initial boot (theme.css+boot.css+boot.js) {packed_boot_total_gz}B gz exceeds 30KiB ({PACKED_BOOT_MAX_GZ}B) budget",
            )

    _EAGER_SHELL_HOOKS = frozenset({
        "connectedCallback",
        "constructor",
        "attributeChangedCallback",
        "measure",
        "defineShell",
        "attachDrivable",
        "createDrivableRegistry",
        "createFocusManager",
        "registerResponderCommand",
    })

    def _unquote_esm_lit(lit: str) -> str:
        return re.sub(r"\\(.)", r"\1", lit[1:-1])

    def _resolve_ui_dist_rel(cur_logical: str, spec: str) -> str | None:
        if not spec.startswith(("./", "../")):
            return None
        nxt_logical = _posixpath.normpath(_posixpath.join(_posixpath.dirname(cur_logical), spec))
        if not nxt_logical.startswith("ui/") or not nxt_logical.endswith(".js"):
            return None
        nxt_parts = nxt_logical.split("/")
        return "/".join(nxt_parts[:-1] + ["dist", nxt_parts[-1]])

    def _scan_shell_esm(src: str) -> tuple[list[str], list[tuple[str | None, str]]]:
        """Returns `(static_specs, [(dynamic_spec_or_None, eager_reason)])` from ES2022 tokens."""
        toks = tokenize_js(src)
        n_t = len(toks)
        static_specs: list[str] = []
        dyn_specs: list[tuple[str | None, str]] = []
        # Each brace frame records `(scope_name, dyn_indices_at_this_frame)` so top-level IIFEs are flagged.
        frames: list[tuple[str, list[int]]] = []
        tpl_depth = 0
        pending_fn = ""
        i = 0
        while i < n_t:
            tk, tv = toks[i][0], toks[i][1]
            prev_dot = i > 0 and toks[i - 1][0] == "punct" and toks[i - 1][1] in (".", "?.")
            if tk == "tpl_head":
                tpl_depth += 1
            elif tk == "tpl_end":
                tpl_depth = max(0, tpl_depth - 1)
            elif tk == "id" and tv in ("function", "async") and not prev_dot:
                j = i + 1
                if tv == "async" and j < n_t and toks[j][0] == "id" and toks[j][1] == "function":
                    j += 1
                if j < n_t and toks[j][0] == "punct" and toks[j][1] == "*":
                    j += 1
                if j < n_t and toks[j][0] == "id" and j + 1 < n_t and toks[j + 1][0] == "punct" and toks[j + 1][1] == "(":
                    pending_fn = toks[j][1]
            elif (
                tk == "id"
                and not prev_dot
                and tv not in ("if", "for", "while", "switch", "catch", "with", "return", "throw", "typeof", "delete", "void", "new", "await", "yield", "import", "export", "class")
                and i + 1 < n_t
                and toks[i + 1][0] == "punct"
                and toks[i + 1][1] == "("
            ):
                # Recognize method definitions `<name>(...) { ... }` (and `get/set <name>() { ... }`).
                p = i + 2
                pd = 1
                while p < n_t and pd > 0:
                    if toks[p][0] == "punct" and toks[p][1] == "(":
                        pd += 1
                    elif toks[p][0] == "punct" and toks[p][1] == ")":
                        pd -= 1
                    p += 1
                if p < n_t and toks[p][0] == "punct" and toks[p][1] == "{":
                    pending_fn = tv
            elif tk == "punct" and tv == "{":
                frames.append((pending_fn, []))
                pending_fn = ""
            elif tk == "punct" and tv == "}":
                pending_fn = ""
                if frames:
                    _fname, f_dyns = frames.pop()
                    if not frames and f_dyns:
                        # Detect top-level IIFE `(() => { import(...); })()` / `(function(){ import(...); }())`.
                        k_after = i + 1
                        is_iife = k_after < n_t and toks[k_after][0] == "punct" and (
                            toks[k_after][1] == "("
                            or (
                                toks[k_after][1] == ")"
                                and k_after + 1 < n_t
                                and toks[k_after + 1][0] == "punct"
                                and toks[k_after + 1][1] == "("
                            )
                        )
                        if is_iife:
                            for di in f_dyns:
                                sp, reason = dyn_specs[di]
                                if not reason:
                                    dyn_specs[di] = (sp, "top-level IIFE")
            elif tk == "punct" and tv == ";":
                pending_fn = ""
            elif tk == "id" and tv == "import" and not prev_dot and i + 1 < n_t:
                nk, nv = toks[i + 1][0], toks[i + 1][1]
                if nk == "punct" and nv == "(":
                    spec_val: str | None = None
                    if (
                        i + 3 < n_t
                        and toks[i + 2][0] == "str"
                        and toks[i + 3][0] == "punct"
                        and toks[i + 3][1] in (")", ",")
                    ):
                        spec_val = _unquote_esm_lit(toks[i + 2][1])
                    inner_fn = next((fn for fn, _ in reversed(frames) if fn), "")
                    if not frames:
                        eager = "top-level"
                    elif not inner_fn:
                        eager = "top-level block/IIFE/callback"
                    elif inner_fn in _EAGER_SHELL_HOOKS:
                        eager = f"eager hook `{inner_fn}`"
                    else:
                        eager = ""
                    idx_d = len(dyn_specs)
                    dyn_specs.append((spec_val, eager))
                    if frames:
                        frames[0][1].append(idx_d)
                    i += 2
                    continue
                if not frames and tpl_depth == 0 and not (nk == "punct" and nv == "."):
                    if nk == "str":
                        static_specs.append(_unquote_esm_lit(nv))
                        i += 2
                        continue
                    j = i + 1
                    bd = 0
                    while j < n_t:
                        if toks[j][0] == "punct" and toks[j][1] == "{":
                            bd += 1
                        elif toks[j][0] == "punct" and toks[j][1] == "}":
                            bd = max(0, bd - 1)
                        elif bd == 0 and (
                            (
                                toks[j][0] == "id"
                                and toks[j][1] == "from"
                                and j + 1 < n_t
                                and toks[j + 1][0] == "str"
                            )
                            or (toks[j][0] == "punct" and toks[j][1] == ";")
                        ):
                            break
                        j += 1
                    if (
                        j + 1 < n_t
                        and toks[j][0] == "id"
                        and toks[j][1] == "from"
                        and toks[j + 1][0] == "str"
                    ):
                        static_specs.append(_unquote_esm_lit(toks[j + 1][1]))
                        i = j + 2
                        continue
            elif not frames and tpl_depth == 0 and tk == "id" and tv == "export" and i + 1 < n_t:
                nk, nv = toks[i + 1][0], toks[i + 1][1]
                if nk == "punct" and nv == "*":
                    j = i + 2
                    if j + 1 < n_t and toks[j][0] == "id" and toks[j][1] == "as":
                        j += 2
                    if j + 1 < n_t and toks[j][0] == "id" and toks[j][1] == "from" and toks[j + 1][0] == "str":
                        static_specs.append(_unquote_esm_lit(toks[j + 1][1]))
                        i = j + 2
                        continue
                elif nk == "punct" and nv == "{":
                    j = i + 2
                    while j < n_t and not (toks[j][0] == "punct" and toks[j][1] == "}"):
                        j += 1
                    if j + 2 < n_t and toks[j + 1][0] == "id" and toks[j + 1][1] == "from" and toks[j + 2][0] == "str":
                        static_specs.append(_unquote_esm_lit(toks[j + 2][1]))
                        i = j + 3
                        continue
                    i = j + 1
                    continue
            i += 1
        return static_specs, dyn_specs

    shell_js = ui_dir / "components" / "dist" / "shell.js"
    shell_css = ui_dir / "components" / "shell.css"
    if packed_theme_css.is_file() and packed_boot_css.is_file() and shell_js.is_file() and shell_css.is_file():
        visited_js: set[str] = set()
        bfs_js: list[str] = ["ui/components/dist/shell.js"]
        unresolved_js: list[str] = []
        eager_dyn_js: list[str] = []
        while bfs_js:
            cur_rel = bfs_js.pop(0)
            if cur_rel in visited_js:
                continue
            visited_js.add(cur_rel)
            cur_txt = (root / cur_rel).read_text(encoding="utf-8", errors="ignore")
            cur_logical = cur_rel.replace("/dist/", "/")
            st_specs, dy_specs = _scan_shell_esm(cur_txt)
            for spec in st_specs:
                nxt_rel = _resolve_ui_dist_rel(cur_logical, spec)
                if not nxt_rel or not (root / nxt_rel).is_file():
                    unresolved_js.append(f"{cur_rel} -> {spec} ({nxt_rel or 'non-relative'})")
                elif nxt_rel not in visited_js:
                    bfs_js.append(nxt_rel)
            for dspec, eager_reason in dy_specs:
                if dspec is None:
                    eager_dyn_js.append(f"{cur_rel} -> non-literal import(...)")
                    continue
                dnxt_rel = _resolve_ui_dist_rel(cur_logical, dspec)
                if not dnxt_rel or not (root / dnxt_rel).is_file():
                    unresolved_js.append(f"{cur_rel} -> import({dspec!r}) ({dnxt_rel or 'non-relative'})")
                if eager_reason:
                    eager_dyn_js.append(f"{cur_rel} -> import({dspec!r}) ({eager_reason})")
        if unresolved_js:
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/components/dist/shell.js",
                f"unresolved transitive <imp-shell> ESM import(s): {unresolved_js[:5]}",
            )
        if eager_dyn_js:
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/components/dist/shell.js",
                f"eager or non-literal dynamic import(...) in <imp-shell> static boot closure: {eager_dyn_js[:5]}",
            )
        shell_css_bytes = minify_css(shell_css.read_text(encoding="utf-8", errors="ignore")).encode("utf-8")
        shell_css_gz = len(gzip.compress(shell_css_bytes, compresslevel=9, mtime=0))
        shell_js_blobs = [
            minify_js_bytes((root / jrel).read_text(encoding="utf-8", errors="ignore"))
            for jrel in sorted(visited_js)
        ]
        shell_js_closure_gz = sum(
            len(gzip.compress(blob, compresslevel=9, mtime=0))
            for blob in shell_js_blobs
        )
        shell_static_gz = theme_css_gz + boot_css_gz + shell_css_gz + shell_js_closure_gz
        shell_concat_gz = (
            len(
                gzip.compress(
                    packed_theme_css.read_bytes() + packed_boot_css.read_bytes() + shell_css_bytes,
                    compresslevel=9,
                    mtime=0,
                )
            )
            + len(gzip.compress(b"\n".join(shell_js_blobs), compresslevel=9, mtime=0))
        )
        if shell_static_gz > SHELL_BOOT_MAX_GZ or shell_concat_gz > SHELL_BOOT_MAX_GZ:
            add_finding(
                "cem-llms-and-fixture-parity",
                "ui/components/dist/shell.js",
                f"<imp-shell> static-import boot closure ({3 + len(visited_js)} files) {shell_static_gz}B per-file / {shell_concat_gz}B concat stripped-gz exceeds 30KiB ({SHELL_BOOT_MAX_GZ}B) budget (ui/SPEC.md §§1.2, 9)",
            )

    # Confirm server routes /llms.txt and /custom-elements.json are mounted in ui/src/server.rs.
    server_rs_p = ui_dir / "src" / "server.rs"
    if server_rs_p.is_file():
        srv_txt = server_rs_p.read_text(encoding="utf-8", errors="ignore")
        for pub_route in ("/llms.txt", "/custom-elements.json"):
            if f'"{pub_route}"' not in srv_txt:
                add_finding("cem-llms-and-fixture-parity", "ui/src/server.rs", f"missing GET {pub_route} route in ui/src/server.rs")

test_sh = root / "verifiers" / "test.sh"
if test_sh.is_file():
    tstxt = test_sh.read_text(encoding="utf-8", errors="ignore")
    for tok in ("--ui", "--full-ui", "--include-quarantined", "IMP_REQUIRE_CDP=1", "ui_cdp_core_test"):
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
                    if t not in defined_imp_single:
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
                if ("imp-state-pill", st) not in defined_imp_compound:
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

if not ui_only:
    # 11. Harness structural invariants (#11a-#11k)
    # 11a: boundary-imp-no-ui (core/, plugins/*, and the `impromptu` lib must not depend on impromptu_ui;
    # `imp/Cargo.toml` may declare `impromptu_ui` only as `optional = true` for the `imp` binary's embedded `imp ui` subcommand;
    # core/src/config/ui.rs must stay deleted)
    for cargo_rel in ["core/Cargo.toml", "imp/Cargo.toml"] + sorted(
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
    if (core_dir / "src" / "config" / "ui.rs").exists():
        add_finding("boundary-imp-no-ui", "core/src/config/ui.rs", "UI server config must not live in core/src/config/ui.rs")

    # 11b: boundary-provider-neutral (OSS kernel/imp/models/store/ui must stay free of hardcoded vendor endpoint URLs)
    vendor_url_re = re.compile(r'https://(?:generativelanguage\.googleapis\.com|api\.openai\.com|api\.anthropic\.com)')
    VENDOR_URL_ALLOWLIST = frozenset({"plugins/models/src/gemini/contract.rs"})
    for src_top_rel in ("core/src", "imp/src", "plugins/models/src", "plugins/store/src", "plugins/swarm/src", "ui/src"):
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
        for d in (core_dir, plugins_dir / "turn")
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
        for d in (core_dir, plugins_dir / "turn")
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

    # 11h: docs-skill-paths (all repo-relative paths cited in plugins/flywheel/skills/flywheel and ui/skills/**/*.md exist on disk; 0 dead refs)
    SKILL_PATH_ROOTS = ("core", "host", "imp", "plugins", "ui", "eval", "skills", "verifiers")
    dead_skill_refs = ("plugins/agent", "plugins/config", "impromptu_config", "impromptu_host")
    for legacy_dev_skill in ("developing-impromptu", "developing-impromptu-ui"):
        if (root / "skills" / legacy_dev_skill).exists():
            add_finding(
                "docs-skill-paths",
                f"skills/{legacy_dev_skill}",
                "legacy skill consolidated into plugins/flywheel/skills/flywheel/ — delete duplicate",
            )
        if (root / "plugins" / "flywheel" / "skills" / legacy_dev_skill).exists():
            add_finding(
                "docs-skill-paths",
                f"plugins/flywheel/skills/{legacy_dev_skill}",
                "legacy skill consolidated into plugins/flywheel/skills/flywheel/ — delete duplicate",
            )
    skill_md_targets = [
        root / "plugins" / "flywheel" / "skills" / "flywheel" / "SKILL.md",
        root / "plugins" / "flywheel" / "skills" / "flywheel" / "references" / "ui-architecture.md",
        root / "plugins" / "flywheel" / "skills" / "flywheel" / "references" / "ui-feature-map.md",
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

# 11i: ui-skills-inventory-sync (shipped ui/skills/ + ui-feature-map.md stay in lockstep with components & api_skills.rs)
feature_map_md = root / "plugins" / "flywheel" / "skills" / "flywheel" / "references" / "ui-feature-map.md"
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

    for req_sym in ("ui/core/reactive.ts", "ui/core/state.ts"):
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

if not ui_only:
    # 11j: agents-md-sync (concise OSS-pure AGENTS.md synced with unified flywheel skill primitives & protected roots)
    agents_md = root / "AGENTS.md"
    dev_skill_md = root / "plugins" / "flywheel" / "skills" / "flywheel" / "SKILL.md"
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
                add_finding("agents-md-sync", "AGENTS.md", f"missing primitive `{prim}` required by flywheel/SKILL.md")
            if dev_skill_txt and re.search(rf"\b{re.escape(prim)}\b", dev_skill_txt) is None:
                add_finding("agents-md-sync", "plugins/flywheel/skills/flywheel/SKILL.md", f"primitive `{prim}` missing from SKILL.md")

        for pr in PROTECTED_ROOTS:
            pr_tok = f"`{pr}/`"
            if pr_tok not in agents_txt:
                add_finding("agents-md-sync", "AGENTS.md", f"missing protected root `{pr}/` (must match PROTECTED_ROOTS)")
            if dev_skill_txt and pr_tok not in dev_skill_txt:
                add_finding("agents-md-sync", "plugins/flywheel/skills/flywheel/SKILL.md", f"protected root `{pr}/` missing from SKILL.md")

        for req_tok in (
            OWNER_APPROVAL_ENV,
            "impromptu_core",
            "impromptu_store",
            "*Plugin",
            "plugins/flywheel/skills/flywheel/SKILL.md",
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
