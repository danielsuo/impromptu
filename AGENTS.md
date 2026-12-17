# Impromptu Agent Operating Contract

Impromptu is a minimal, composable Rust agent harness built on small orthogonal
primitives, decoupled `core::Plugin`s, strict open-source boundaries, and
deterministic verification.

## 1. Mandatory Pre-Planning & Routing
- Read `skills/developing-impromptu/SKILL.md` before planning any harness,
  plugin, store, swarm, or verification change, and load only the matching
  slice in `skills/developing-impromptu/references/`.
- For UI, tokens, components, layouts, widgets, or browser tests, also read
  `skills/developing-impromptu-ui/SKILL.md` and
  `skills/developing-impromptu-ui/references/feature-map.md`.
- Enforce the `"Touch X -> Update Y"` coupling matrix in `SKILL.md`: update
  matching `README.md`s, `Cargo.toml`, and `skills/developing-impromptu*/`
  references in the same change when contracts move.

## 2. Minimal-Kernel Philosophy & Primitives
- **`imp` is strictly `core + plugins`**: `imp/` (`imp/src/bin/imp.rs` `<= 30`
  LOC, `imp/src/lib.rs` `<= 465` LOC) only parses CLI/config and wires
  `impromptu_core`, `impromptu_host`, and `plugins/*` — zero baked-in
  `Model`/`Plugin`/`Func`/`Source` impls, supervisor, or SQLite deps.
- **Six kernel primitives (`core/`, `impromptu_core`, 4 files, `<= 1,050`
  LOC)**: `Context` (+ `Extensions`), `Event` (+ `EventQueue`), `Func` (`on` +
  `Option<StateFn>`), `Source`, `emit` (`EmitRouter` / `SchemeRouter`), and
  `Plugin` (`core::Plugin` atomic install & toggle group). Zero LLM/policy/UI
  types live in `core/`.
- **`Store` (`plugins/store/`, `impromptu_store`)**: Tag-native `Node`, `Edge`,
  and `StoreEvent` (zero `Node.kind`, zero `agents` table), `default = []`
  zero-SQLite leaf with opt-in `sqlite` feature and frozen `src/` module set.
- **Naming & `Func`-only rules (Capability != Policy)**: Name every
  `core::Plugin` with a bare domain noun (`Fs`, `SafeFs`, `Shell`, `Turn`,
  `Store`, `Spawn`); never use `*Plugin` struct names or
  `Guard`/`Trigger`/`Rule`/`RulePack` subsystems. Keep policy plugins decoupled
  from capability plugins so disabling a policy leaves tools/models working.

## 3. Decoupling, Protected Roots & OSS Purity
- **Zero cross-plugin or cross-widget imports**: `plugins/*` never import
  sibling plugins — they share only `impromptu_core`, `impromptu_host`, and
  zero-SQLite `impromptu_store`. 1P UI widgets (`ui/widgets/*`,
  `plugins/*/assets/`) compose `@imp/*` (`ui/sdk/`) + `ui/core/` and never
  import sibling `ui/widgets/*`, read `window.__IMP_*`, or hand-author `.js`.
- **Abstraction Integrity Gate**: Whenever a feature does not fit the 6 kernel
  primitives, 3 `Store` graph primitives, or plugin boundaries cleanly, stop and
  raise concrete rework-vs-abstraction options before coding.
- **Protected roots** (`core/`, `host/`, `ui/tmux/`, `imp/`): Never edit without
  explicit owner sign-off (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
- **OSS-first / downstream adapter split**: Define generic traits, config
  seams, and RPC contracts in OSS crates first; place environment- or
  vendor-specific adapters strictly in an isolated downstream directory outside
  OSS. Keep `core/`, `host/`, `plugins/`, `imp/`, `ui/`, `eval/`, `skills/`,
  `verifiers/`, and `AGENTS.md` 100% free of internal hostnames,
  monorepo/workstation paths, personal handles, and secrets.
- **Code hygiene**: Zero `Mock*`/`MOCK_` in `src/`, zero `#[allow(dead_code)]`
  or `#[allow(clippy::...)]`, zero `todo!()`/`unimplemented!()`, zero silent
  `.unwrap_or_default()` on config parses, and zero secrets in subprocess
  `argv`.

## 4. Verification Gate
Run proportional checks before requesting review or pushing (never advance past
`exit != 0`):
- `./verifiers/doctor.sh --strict` (boundaries, naming, path & `AGENTS.md` sync)
- `./verifiers/compile.sh` and `./verifiers/test.sh` (`--fast` for inner loops,
  `--ui` / `--full-ui` fail-closed Chrome CDP for UI changes)
- `./verifiers/pre_push_audit.sh --skip-tests` (100% OSS purity & leak audit)
