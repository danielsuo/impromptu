---
name: create-plugin
description: >-
  Scaffold and validate a new Impromptu plugin using the bundled idempotent
  script and templates: asset-only plugin.toml, out-of-process core::rpc v1
  (POSIX shell or Rust), or in-process Rust core::Plugin crate, each with
  mandatory tests/ and verifiers/verify.sh plus optional strict TypeScript
  widget and bundled skill. Use after choosing a plugin seam; don't use for
  live inspection (hacking-impromptu), layout craft (create-layout), or the
  repo self-dev loop (flywheel).
tags:
  - impromptu
  - plugins
  - scaffold
  - templates
  - rpc
---

# Creating an Impromptu Plugin

Use `skills/create-plugin/scripts/scaffold.py` (stdlib Python 3, zero
third-party dependencies) and `skills/create-plugin/templates/` to generate a
validated plugin directory—including mandatory `tests/` and executable
`<dir>/verifiers/verify.sh`—aligned with `core::rpc` v1,
`core/src/plugin/protocol.rs`, `core/src/plugin/validate.rs`,
`plugins/services/`, and `imp plugin {init,check,test,compat}`.

## MECE Boundary

-   **Use `create-plugin`** (this skill): Creating a new `asset`, `oop`, or
    `inproc` plugin scaffold, mandatory `tests/` + `<dir>/verifiers/verify.sh`,
    manifest contract validation, and naming/anti-coupling rules.
-   **Don't use `create-plugin` for**:
    -   Inspecting a running workspace (`imp inspect`) or picking the lightest
        extension seam (often a plain `SKILL.md`, `[[cron]]`, or `ViewSpec`) ->
        `skills/hacking-impromptu/SKILL.md`.
    -   Deeper `.layout.json` panes, `/widget_frame` iframes, cross-pane sync,
        or responsive widget craft -> `ui/skills/create-layout/SKILL.md` (and
        `ui/skills/ui-widgets/SKILL.md`).
    -   Repo-wide multi-stage verification orchestration ->
        `skills/verify/SKILL.md`; self-hosting development, review, landing, and
        promotion loop -> `plugins/flywheel/skills/flywheel/SKILL.md`.

## 1. Choose a Flavor

Pick the lightest flavor that fits; prefer external bundles before adding a
workspace Rust crate:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Flavor | Flag | Default `--out` | Use When | Generated Core Files |
|---|---|---|---|---|
| `asset` | `--flavor asset` | `./<name>` | Shipping only skills, widgets, layouts, or themes (no subprocess) | `plugin.toml`, `tests/<snake>_test.sh`, `<dir>/verifiers/verify.sh`, `README.md` |
| `oop` (shell) | `--flavor oop --lang sh` | `./<name>` | Lightweight external `core::rpc` v1 tool/hook daemon, zero compile step | `plugin.toml`, `run.sh`, `tests/<snake>_test.sh`, `<dir>/verifiers/verify.sh`, `README.md` |
| `oop` (Rust) | `--flavor oop --lang rust` | `./<name>` | Standalone typed external `core::rpc` v1 binary (`serde` + `serde_json`) | `plugin.toml`, `Cargo.toml`, `src/main.rs`, `tests/<snake>_test.rs`, `<dir>/verifiers/verify.sh`, `README.md` |
| `inproc` | `--flavor inproc` | `plugins/<name>` | In-repo Rust crate implementing `core::Plugin` (atomic `Context::install`) | `plugin.toml`, `Cargo.toml`, `src/lib.rs`, `tests/<snake>_test.rs`, `plugins/<name>/verifiers/verify.sh`, `README.md` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Optional add-ons (any flavor):

-   `--with-skill`: adds `<dir>/skills/<name>/SKILL.md`, manifest `skills`, and
    `"skills"` in `[capabilities].allow`.
-   `--with-ui`: adds `<dir>/ui/widget.ts` (strict, erasable-syntax TypeScript
    using `--imp-*` tokens from `ui/theme/tokens.css`, zero plain `.js`
    sources), `<dir>/ui/tsconfig.json`, manifest `[[widgets]]`
    (`kind = "<name>-panel"`, `mode = "module"`, `entry = "ui/dist/widget.js"`),
    and `"widgets"` in `[capabilities].allow`.

Unlike `imp plugin init` (a minimal shell starter), `scaffold.py` emits all
three flavors with mandatory `tests/` and `<dir>/verifiers/verify.sh`, explicit
`[capabilities]`, `handshake = true`, explicit tool `door`, `tools/list` parity,
and staged syntax + `imp plugin check --strict` validation.

## 2. Run the Scaffolder

```bash
./skills/create-plugin/scripts/scaffold.py my-notes \
  --flavor asset --with-skill --with-ui --out /tmp/my-notes
./skills/create-plugin/scripts/scaffold.py my-notes \
  --flavor oop --lang sh --out /tmp/my-notes-sh
./skills/create-plugin/scripts/scaffold.py my-notes \
  --flavor oop --lang rust --with-skill --out /tmp/my-notes-rs
./skills/create-plugin/scripts/scaffold.py my-notes \
  --flavor inproc --description "Track structured scratch notes."
```

Key flags: `--description TEXT` (single line, `<= 240` chars), `--dry-run`
(render and validate in a temp dir without writing), `--force` (overwrite
scaffolded files in a non-empty target), `--imp PATH` (overrides `IMP_BIN` /
`PATH`), `--no-imp-check` (offline checks only), and `--json`.

### Naming & Safety Rules

-   **Canonical ID**: matches `^[a-z][a-z0-9_-]{0,62}$`, no trailing or repeated
    `-`/`_`, no whitespace, slashes, or `..`. Rejects reserved names (`core`,
    `imp`, `ui`, `local`, `impromptu`, `plugin`, `plugins`, `tests`,
    `verifiers`, Rust keywords, etc.) and `*plugin` suffixes. `my-notes` derives
    `impromptu_my_notes`, `impromptu-my-notes`, `pub struct MyNotes`, and
    `my_notes_ping`.
-   **Idempotent, no-clobber & protected roots**: renders and validates in a
    staging dir first; identical re-runs exit `0` (`unchanged`), conflicts fail
    closed unless `--force` is passed, and `core/` / `imp/` are never touched
    (wiring `imp/src/builtins.rs` requires `IMPROMPTU_OWNER_APPROVED_CORE=1`).

## 3. Decoupling & Anti-Coupling Checklist

Before expanding (see `plugins/flywheel/skills/flywheel/references/kernel.md`
§6):

-   **Acyclic DAG & minimal features**: keep `[features] default = []`; never
    depend on higher layers (`impromptu`, `impromptu_ui`, `impromptu_eval`) or
    import sibling plugins (or `plugins/<a>/ui/` from `plugins/<b>/ui/`).
-   **Capability != policy**: capability plugins own tools, state, and I/O;
    policy plugins are separate `Func`-only hooks (`kind = "policy"`).
    Capability plugins never depend on policy plugins.
-   **Single owner & event inversion**: one plugin owns each Store tag prefix,
    edge kind, and node schema (`store.commit.before` validation; never in
    `core/` or `plugins/store/`). Never scrape sibling tags/`body` JSON; emit
    domain events or expose typed `Func` hooks/exports instead.
-   **Declared contracts & no peeking**: declare every tool
    (`door = "read" | "two_way" | "one_way"`), callback (never
    `state = "full"`), `emit_allow` (never `"*"`), `state_reads`/`state_writes`,
    table (never reserved core tables), and `isolated_edge_kinds` in
    `plugin.toml`. Never read sibling TOML sections, raw SQLite tables, or
    undocumented env vars; fail loudly on bad config; avoid silent
    `.unwrap_or_default()`, `#[allow(dead_code)]`, and custom `src/rpc.rs` (use
    `impromptu_core::plugin::PluginBuilder`).

## 4. Mandatory `tests/` & `verifiers/` Contract

Every plugin directory MUST ship both directories (generated automatically by
`scaffold.py`; full templates in `skills/create-plugin/templates/`):

-   **`tests/`**: real behavioral tests proving the plugin's public contract—
    install, tool/event dispatch, manifest/asset invariants, and fail-closed
    error/config rollback (never empty files or `assert!(true)` stubs; prefix
    Rust test names with `<snake>_` for workspace uniqueness).
-   **`<dir>/verifiers/verify.sh`**: executable (`chmod +x`, bash with
    `set -euo pipefail`), portable open-source script (no org-internal tools or
    paths) usable standalone (`./plugins/<name>/verifiers/verify.sh` or
    `./verifiers/verify.sh` from inside the plugin) or from `verify`:
    1.  Resolves `PLUGIN_DIR`/`REPO_ROOT` from `BASH_SOURCE[0]` (CWD-agnostic)
        and honors `CARGO_TARGET_DIR` (canonicalizing relative paths before
        `cd`; scoping via `verifiers/_cargo_env.sh` when unset in-repo).
    2.  Runs manifest/boundary checks (`plugin.toml`, non-empty `tests/`,
        `default = []`, no higher-layer deps or wildcard `emit_allow`, optional
        `tsc --noEmit`, and `imp plugin {check --strict,compat}`—failing closed
        when `REQUIRE_IMP=1` or `REQUIRE_TSC=1`), then compile,
        `cargo clippy --no-deps --all-targets -- -D warnings`, and tests across
        `--no-default-features` plus any opt-in Cargo features (`--all-features`
        or `--features <flag>`), exiting `0` iff all pass and non-zero on error.

Copy-pasteable `plugins/<name>/verifiers/verify.sh` (set `<name>`/`<snake>`):

```bash
#!/usr/bin/env bash
set -euo pipefail
PLUGIN_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "${PLUGIN_DIR}/../.." && pwd)"
PLUGIN_NAME="<name>"; CRATE="impromptu_<snake>"
if [[ -z "${CARGO_TARGET_DIR:-}" && -f "${REPO_ROOT}/verifiers/_cargo_env.sh" ]]; then
  source "${REPO_ROOT}/verifiers/_cargo_env.sh" && scope_cargo_target_dir "${REPO_ROOT}"
fi
[[ -z "${CARGO_TARGET_DIR:-}" ]] || {
  mkdir -p "${CARGO_TARGET_DIR}"
  CARGO_TARGET_DIR="$(cd "${CARGO_TARGET_DIR}" && pwd)" && export CARGO_TARGET_DIR
}
compgen -G "${PLUGIN_DIR}/tests/*.rs" >/dev/null || { echo "error: empty tests/" >&2; exit 1; }
HAS_FEATURES="$(python3 - "${PLUGIN_DIR}" "${PLUGIN_NAME}" "${CRATE}" <<'PY'
import pathlib, re, sys, tomllib
def req(ok: bool, msg: str) -> None:
    if not ok: sys.exit(f"error: {msg}")
d, name, crate = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
m = tomllib.loads((d / "plugin.toml").read_text("utf-8"))
c = tomllib.loads((d / "Cargo.toml").read_text("utf-8"))
caps, feats = m.get("capabilities"), c.get("features", {})
req(m.get("name") == name and m.get("rpc_version") == 1, "bad plugin.toml header")
req(isinstance(caps, dict) and "*" not in caps.get("emit_allow", []), "bad [capabilities]")
req(c.get("package", {}).get("name") == crate and feats.get("default") == [], "bad Cargo.toml")
for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
    req(not ({"impromptu", "impromptu_ui", "impromptu_eval"} & set(c.get(sec, {}))), f"higher-layer dep in [{sec}]")
req(any(re.search(r"#\[(?:[\w:]+::)?test\b", p.read_text("utf-8")) for p in (d / "tests").glob("*.rs")), "no #[test] in tests/")
print("1" if set(feats) - {"default"} else "0")
PY
)"
IMP_CMD="${IMP_BIN:-$(command -v imp || true)}"
if [[ -n "${IMP_CMD}" ]]; then
  "${IMP_CMD}" plugin check "${PLUGIN_DIR}" --strict && "${IMP_CMD}" plugin compat "${PLUGIN_DIR}"
elif [[ "${REQUIRE_IMP:-0}" == "1" ]]; then
  echo "error: REQUIRE_IMP=1 but imp not found" >&2; exit 1
fi
cd "${REPO_ROOT}"
cargo clippy --no-deps -p "${CRATE}" --all-targets --no-default-features -- -D warnings
cargo test -p "${CRATE}" --no-default-features
if [[ "${HAS_FEATURES}" == "1" ]]; then
  cargo clippy --no-deps -p "${CRATE}" --all-targets --all-features -- -D warnings
  cargo test -p "${CRATE}" --all-features
fi
```

Copy-pasteable `plugins/<name>/tests/<snake>_test.rs` (`<snake>` / `<Pascal>`):

```rust
use impromptu_<snake>::{PLUGIN_NAME, START_HOOK_NAME, <Pascal>, <Pascal>Config};
use impromptu_core::{CancellationToken, Context, Event, EventQueue};
use serde_json::json;

#[tokio::test]
async fn <snake>_installs_dispatches_and_rejects_bad_config() {
    let mut ctx = Context::new();
    ctx.install(&<Pascal>::default()).expect("install default plugin");
    assert!(ctx.installed_plugins().iter().any(|n| n == PLUGIN_NAME));
    assert!(ctx.funcs.iter().any(|f| f.name == START_HOOK_NAME));
    ctx.dispatch_event(Event::new("app.start", json!({})), 1, &EventQueue::default(), &CancellationToken::new())
        .await
        .expect("dispatch app.start");

    assert!(<Pascal>Config::from_json_value(&json!({ "unknown": true })).is_err());
    let mut clean = Context::new();
    let bad = <Pascal> { config: <Pascal>Config { enabled: true, label: String::new() } };
    assert!(clean.install(&bad).is_err() && clean.installed_plugins().is_empty());
}
```

## 5. Validate & Register

Run the plugin's verifier before registering or landing (also list
`plugins/<name>` in `plugins/README.md` for `inproc` crates):

```bash
./plugins/<name>/verifiers/verify.sh                  # in-repo (any cwd)
<dir>/verifiers/verify.sh                             # external asset or OOP
imp plugin test <dir> <snake>_ping '{"name":"world"}' # OOP smoke test
imp plugin add <dir>                                  # register external
```

-   With `--with-ui`, compile `<dir>/ui/widget.ts` to `<dir>/ui/dist/widget.js`
    (`tsc -p <dir>/ui/tsconfig.json --noEmit false --outDir <dir>/ui/dist` for
    `asset`/`oop`, or register `plugins/<name>/ui` in
    `plugins/flywheel/skills/flywheel/references/ui-feature-map.md` and run
    `ui/scripts/build_frontend.sh` for `inproc`), then
    `imp ui check <dir> --strict`.
-   For in-repo changes (or edits to this skill), also run
    `verifiers/test_create_plugin.py`, `verifiers/doctor.sh` (`--strict`), and
    `verifiers/pre_push_audit.sh` (`--fast`).
