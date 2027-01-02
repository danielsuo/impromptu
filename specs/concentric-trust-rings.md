---
title: Concentric Trust Rings & Single Composition Root
status: landed
summary: Four inward-only trust rings and single composition root contract.
updated: 2026-12-30
---

# Concentric Trust Rings & Single Composition Root (RFC)

Design consideration for organizing Impromptu into four strict concentric trust
rings (`core` -> `1P plugins` -> `3P plugins` -> `user`), pulling all four rings
together in **one** composition root, and enforcing inward-only decoupling
mechanically.

Status: **Proposal / Requires human thinking** (see `specs/trust.md`; zero
runtime code modified yet).

--------------------------------------------------------------------------------

## 1. Current Baseline Audit

### Where the 4 Rings Currently Live

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Ring | Intended Trust | Current Artifacts & Mechanisms | Current Gaps / Leaks |
|---|---|---|---|
| **Ring 0: Core & Assembly** | Unconditional TCB | `core/` (`impromptu_core`), `imp/` (thin CLI/runtime assembly) | *(Historical baseline; `core::config` & `core::plugin` absorbed the deleted `host/` crate, and `TrustRing` now lives in `core/src/pkg/ui.rs`.)* |
| **Ring 1: 1P Packages** | First-party OSS & distro bundles | `packages/*` (34 `plugin.toml` crates + 4 v2 `package.toml` packages), downstream vendor adapters (`<vendor>/plugins/*`) | First-party crates stay decoupled over `core/` (`ui_plugin_dep_count = 0`, `l2_sibling_dep_edges = 0`); `packages/skills/` historically hardcoded legacy host config paths (`.config/swarm`, `.gemini`). |
| **Ring 2: 3P Packages** | Untrusted-by-default external code | `imp pkg install` bundles, `packages/mcp/`, `[plugins].paths`, `PluginPolicyConfig` (`grant_manifest = false`), `<imp-frame>` (`/api/frame/{cap}`) CSP | User `[plugins].paths` resolves *before* `builtin_roots` in `seen_names` (`core/src/plugin/discovery.rs`), allowing external/user names to shadow Ring 1 built-ins; no static pre-load audit or reserved-namespace guard. |
| **Ring 3: User & Workspace** | Operator config + repo-local extensions | `~/.config/impromptu/{config.toml,agents.md,instructions.md,ui/*}`, `[skills].paths`, `[tools]`/`[hooks]`, `[panes]`/`[windows]`/`[themes]`, cwd `.agents/skills/` & `AGENTS.md` | Fragmented across 5 independent loaders; `inline_specs` (`[[tools]]`, `[[hooks]]`) default `enabled = true`; repo-local `.agents/skills/` & `AGENTS.md` load without an explicit Ring 3a (operator) vs Ring 3b (untrusted repo) boundary. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Fragmented Composition Roots Today

Rather than pulling all four rings together in one place, assembly is currently
split across six separate entrypoints:

1.  **`imp/` (`imp/src/lib.rs`, `imp/src/wiring.rs`,
    `imp/src/default_config.rs`)**: Embeds 15 OSS `plugin.toml` files via
    `include_str!`, injects `ambient_specs` (`turn`, `store`), wires in-process
    `Spawn`/`ActorBridge`/`Rbac`/`tool_access`, and runs `ExecPlugins`.
2.  **Downstream distribution wrappers**: Maintain parallel `DefaultPluginEntry`
    lists, inject extra `PluginSpec`s via `Agent::with_plugin_specs`, spawn
    additional `ExecPlugins` instances inside `.hook(...)`, and duplicate
    packaging manifest lists.
3.  **`packages/services/src/services.rs` (`AgentServices::init`)**:
    Independently opens `Store`, registers `Rbac`, collects diagnostics, and
    runs `discover_config_and_root_plugins_tolerant`.
4.  **`clients/web/` (`clients/web/src/plugins.rs`, `clients/web/src/standalone_assets.rs`,
    `clients/web/src/bin/impromptu_ui.rs`)**: Standalone `impromptu-ui` binary runs
    without `imp`'s `builtin_plugin_roots` and runs its own `[panes]` /
    `[windows]` / `[themes]` + `~/.config/impromptu/ui/*` discovery.
5.  **`packages/skills/src/lib.rs` & `isolation.rs`**: Independently reads
    `config.toml` `[skills]`, `IMP_SKILL_FALLBACK_PATHS`,
    `~/.config/impromptu/{agents,instructions}.md`, legacy paths, and walks
    `cwd` ancestors.
6.  **`packages/shell/src/lib.rs` (`load_dropin_tools`) &
    `packages/shell/src/runtime.rs`**: Independently discovers `[tools]` drop-in
    paths and inline `[[tools]]` / `[[sources]]` tables (alongside live config
    reload in `core/src/plugin/reload.rs`).

--------------------------------------------------------------------------------

## 2. Target 4-Ring Trust & Ownership Model

Every extension unit (`PluginSpec`, `Skill`, `PaneDecl`, `InlineToolDef`,
`Caller`) carries an explicit, immutable provenance tag `TrustRing` assigned at
the Ring 0 boundary (never self-asserted by manifests or prompts):

```text
  Ring 3b: Workspace / Repo   (tainted/read-only unless repo-trusted; declarative only)
    └─▶ Ring 3a: User / Operator  (~/.config/impromptu/, config.toml, personal UI/skills/tools)
          └─▶ Ring 2: 3P Plugins      (external out-of-process plugin.toml, MCP; default-deny capabilities)
                └─▶ Ring 1: 1P Plugins    (OSS packages/* + distro 1P bundle; declared [[groups]])
                      └─▶ Ring 0: Kernel (core/; pure mechanism & ABI, protected)
```

*Dependency & authority arrow:* **strictly inward**. Outer rings may consume
contracts exposed by inner rings and narrow policies downward; inner rings never
import, hardcode paths for, or delegate trust decisions to outer rings.

### Ring Contracts & Boundaries

1.  **Ring 0 — Trusted Kernel & Substrate (`core/`, assembled by `imp/`)**
    -   Owns the 6 kernel primitives (`Context`, `Event`, `Func`, `Source`,
        `emit`, `Plugin`), `core::rpc` v1 wire/schema,
        `TrustRing`, `CapabilitySet`, `DoorClass`, `ToolPolicy`,
        `PluginPolicyConfig`, `ProtectedWritesRules` (folding `ProtectedWrites`
        from `state/store/src/policy.rs`), and the single `Assembly` resolver
        trait/engine.
    -   Zero domain logic, zero built-in plugin lists, zero hardcoded user or
        vendor paths.
2.  **Ring 1 — First-Party Plugins (`packages/*` + Distro 1P Bundle)**
    -   **Ring 1a (OSS 1P)**: Self-contained `packages/<name>/` crates (`store`,
        `turn`, `fs`, `shell`, `skills`, `models`, `swarm`, `tape`, `telemetry`,
        `net`, `cron`, `compaction`, `gemini`, `mcp`, `workspace`, `services`).
    -   **Ring 1b (Distro 1P)**: Downstream/vendor capability & policy plugins
        outside OSS, adhering to identical `core::Plugin` / `plugin.toml` rules.
    -   **Rules**: Zero cross-plugin imports between non-`store` siblings (7
        Ring 1a plugins currently use `impromptu_store` with 0 non-`store`
        sibling edges, and 9 Ring 1b vendor plugins depend inward on Ring 1a
        without sibling Ring 1b edges); capability vs. policy separated into
        independent `[[groups]]`; zero hardcoded user home directories (such as
        `~/.config/*`); `grant_manifest = true` only when shipped in the
        signed/compiled Ring 1 `BundleCatalog`.
3.  **Ring 2 — Third-Party Plugins (External `plugin.toml`, MCP, Registry)**
    -   Distributed out-of-process (`imp pkg install`, `[plugins].paths`).
    -   **Fail-closed defaults**: `TrustRing::ThirdParty`,
        `grant_manifest = false`, `allow_in_subagent = false`, zero default
        `tables_allow`/`emit_allow`/`tools`, Tier 3 keys forbidden, and UI
        rendered strictly via `<imp-frame>` (`imp.frame@1`, `/api/frame/{cap}`)
        or validated `ViewSpec` (`imp.view@1` / `mode = "spec"`).
    -   **Anti-shadowing**: Cannot claim a Ring 0/1 reserved plugin ID, tool
        name, `EmitRouter` scheme, or core `Store` table unless an explicit Ring
        3a operator override (`replace = true`) permits it.
4.  **Ring 3 — User & Workspace Extensions**
    -   **Ring 3a (`UserOperator`)**: Everything explicitly configured or owned
        by the human operator under `$XDG_CONFIG_HOME/impromptu/` (default
        `~/.config/impromptu/`): `config.toml`, `instructions.md`, `skills/`,
        `packages/`, `tools/`, `hooks/`, `clients/web/{widgets,layouts,themes}/`, and
        `[roles.*]` / `[plugins.*]` capability grants. May narrow Ring 1/2
        policies, toggle groups, and opt Ring 2 plugins into specific
        capabilities. Never elevates Ring 2/3 code into Ring 0/1 namespaces or
        bypasses Tier 3 host ceilings (`specs/tool-access.md`).
    -   **Ring 3b (`UserWorkspace`)**: Repo-local artifacts discovered from
        `cwd` (`.impromptu/`, `.agents/skills/`, `AGENTS.md`, repo `tools/` /
        `hooks/` / `plugin.toml`). **Untrusted by default**: `AGENTS.md` and
        `SKILL.md` load read-clamped (`DoorClass::Read` /
        `clampTaintedManifest`); executable repo plugins, `[hooks]`, `[tools]`,
        and `mode = "module"` JS widgets remain disabled until explicit repo
        trust (`trust.json` / Store trust decision).

--------------------------------------------------------------------------------

## 3. Single Composition Root (`BundleCatalog` + `HostAssembly`)

Pull all four rings together in **one** deterministic pipeline shared by `imp`,
downstream agent CLIs, `impromptu-ui`, and `imp inspect`:

1.  **One Declarative 1P `BundleCatalog` per Distribution**:
    -   Replace scattered `OSS_PLUGINS` slices, downstream duplicate plugin
        tables, and packaging manifests with one declarative `bundle.toml` (or
        build-checked `CatalogSpec`) listing Ring 1 plugin IDs, manifest paths,
        and default scope (`agent` vs `store`).
    -   Downstream binaries supply **only** an additive Ring 1b `BundleCatalog`
        overlay + optional `ModelWiring` / `RemoteTransport` seam — never a
        parallel `ExecPlugins` supervisor or separate `DefaultPluginEntry` copy.
2.  **One
    `HostAssembly::resolve(ring1_catalog, ring3_config, workspace_root)`**:
    -   Located in one composition crate (`imp/` for CLI/runtime, consuming pure
        resolution helpers in `core/` and `packages/services/`) and invoked
        identically by `imp`,
        downstream binaries, `impromptu-ui`, and `imp inspect`:
        1.  **Phase 0 (Ring 0)**: Initialize `TrustedContext`, `DoorClass` hard
            ceilings, and reserved namespace set (core tables, kernel events,
            built-in schemes).
        2.  **Phase 1 (Ring 1)**: Materialize & validate Ring 1 (`OSS` +
            optional `Distro` `BundleCatalog`) with `TrustRing::FirstParty`.
            Lock their plugin IDs, tool names, and schemes into the reserved
            registry.
        3.  **Phase 2 (Ring 2)**: Discover `[plugins].paths` and MCP entries not
            in Ring 1 as `TrustRing::ThirdParty` (`grant_manifest = false`),
            rejecting any un-authorized Ring 1 name collision.
        4.  **Phase 3 (Ring 3a & 3b)**: Layer Ring 3a operator config
            (`~/.config/impromptu/config.toml` + co-located `skills/`, `clients/web/`,
            `tools/`, `hooks/`) and Ring 3b workspace-local assets (gated by
            repo trust) into **one** resolved `AssemblyPlan` (`plugin_specs`,
            `skill_roots`, `pane_decls`, `window_decls`, `theme_decls`,
            `inline_tools`, `inline_hooks`, `effective_policies`,
            `diagnostics`).
    -   `imp` and `impromptu-ui` then execute the *same* `AssemblyPlan` —
        eliminating drift where standalone `impromptu-ui` misses built-in plugin
        widgets/skills or re-parses `config.toml` differently.
3.  **Single `ExecPlugins` Supervision Tree**:
    -   Every out-of-process plugin across Ring 1 (`fs`, `shell`, `models`,
        etc. +
        downstream 1P plugins) and Ring 2 (3P plugins) flows through the single
        `ExecPlugins` instance owned by `AssemblyPlan`. Downstream binaries
        never spawn secondary `ExecPlugins` inside `Agent::hook(...)`.

--------------------------------------------------------------------------------

## 4. Mechanical Decoupling & Enforcement (`doctor.sh` + Watcher)

Extend `tools/verify/doctor.sh` and the planned two-tier Code Health watcher to
enforce ring boundaries continuously:

### Frequent Per-Component Checks (Each Crate / Plugin)

-   **Ring 0 (`core/`)**: Zero Ring 1/2/3 crate deps; zero
    hardcoded user home paths (`~/.config/*`, `~/.gemini`, etc.); zero
    vendor/downstream identifiers; allowlisted `core/Cargo.toml` deps (LOC caps
    were removed in favor of structural/DAG/purity gates).
-   **Ring 1 (`packages/*`, `<vendor>/plugins/*`)**:
    -   Zero cross-plugin imports (`packages/<a>` -> `packages/<b>`).
    -   Zero hardcoded user config paths (`packages/skills/` must receive user
        fallback roots from Ring 3a `AssemblyPlan`, not embed `.config/swarm` or
        `.gemini`).
    -   Explicit `[[groups]]` separation of `capability` vs `policy` groups and
        100% manifest parity (`emits`, `consumes`, `tables`, `state_keys`).
-   **UI (`ui/widgets/*`)**: `@imp/*` SDK DAG only; zero sibling widget imports;
    zero raw `/api/` calls.

### Periodic Whole-System Checks (Cross-Ring Sweeps)

-   **Single Composition Root Guard**: Flag any file outside the designated
    composition root (`imp/` + thin distro entrypoints) calling
    `ExecPlugins::from_specs`, embedding `plugin.toml` manifests via
    `include_str!`, or independently walking `config.toml` `[skills]` /
    `[panes]` / `[plugins]` / `~/.config/*`.
-   **Inward-Only Dependency & Precedence Audit**: Verify `Cargo.toml` / build
    graphs form a strict DAG (`Ring 3 -> Ring 2 (wire) -> Ring 1 -> Ring 0`),
    verify `resolve_assembly` loads `Ring 0 -> Ring 1 -> Ring 2 -> Ring 3`, and
    fail on any Ring 2/3 un-gated name shadowing of Ring 1 built-ins.
-   **Catalog & Packaging Parity**: Verify the single Ring 1 `BundleCatalog`
    matches workspace `packages/*`, `packages/README.md`, and distribution
    packaging targets.

--------------------------------------------------------------------------------

## 5. Tradeoffs & Open Decisions for Owner

1.  **How far to unbundle compile-time Ring 1 crates in `imp/` and `clients/web/`**
    *(links to `specs/architecture-roadmap.md`: "Remaining out-of-process
    compile-time
    plugin unbundling")*:
    -   *Option A (Full out-of-process)*: Move `services`, `store`, `swarm`,
        `turn` in
        `imp/` and `models`, `skills`, `telemetry`, `swarm`, `services` in `clients/web/`
        onto pure `core::rpc` so `imp` & `ui` compile only `core`.
        Maximum decoupling; adds IPC hops on hot turn/store loops.
    -   *Option B (Hybrid Fast-Path)*: Keep `core + store` (client
        handle) + `turn` compiled into `imp` for sub-ms in-proc turns (and allow
        Ring 1b vendor plugins to depend inward on Ring 1a + the `store` client
        handle rather than full `core::rpc` everywhere), while migrating `clients/web/`
        off direct `models`/`skills`/`telemetry`/`swarm` Rust deps onto `Store`
        tables + RPC.
2.  **Declarative `bundle.toml` vs. Rust `BundleCatalog` slices**:
    -   *Option A*: Single `bundle.toml` consumed at runtime/build-time by OSS
        `imp`, downstream binaries, `impromptu-ui`, and packaging macros (zero
        duplicate plugin lists).
    -   *Option B*: Typed Rust `BuiltinBundle` struct in `imp/` with a
        build-test asserting parity with packaging manifests.
3.  **Ring 1 Name-Shadowing Policy**:
    -   *Option A (Fail-closed, recommended)*: Reject any Ring 2 or Ring 3
        plugin/tool/scheme/table colliding with a Ring 0/1 name unless Ring 3a
        explicitly sets `replace = true` in `[plugins.<name>]`.
    -   *Option B (First-wins, status quo)*: Keep config-order override (risks
        accidental or malicious shadowing when paths reorder).
4.  **Ring 3b Workspace Trust Gate (`trust.json`)**:
    -   Gate repo-local executable `[hooks]`, `[tools]`, `[plugins]`, and
        `mode = "module"` JS widgets on explicit operator approval, while
        allowing `AGENTS.md` and `Read`-clamped `SKILL.md` to load
        automatically.
5.  **User Config Consolidation (`~/.config/impromptu/`)**:
    -   Standardize all Ring 3a personal assets under
        `$XDG_CONFIG_HOME/impromptu/` (`config.toml`, `instructions.md`,
        `skills/`, `packages/`, `tools/`, `clients/web/`), and move legacy paths
        (`~/.config/swarm/`, `~/.gemini/skills/`) strictly into user-level
        `config.toml` `[skills].paths` rather than Ring 1 OSS source.
