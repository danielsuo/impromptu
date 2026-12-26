# Impromptu Specifications (`specs/`)

`specs/` is the canonical home for all Impromptu specifications, architecture
designs, and living contracts (rather than `docs/` or `todo/`). All files here
stay strictly open-source pure with zero internal hosts, paths, handles, or
secrets.

## Frontmatter Schema

Every `specs/<slug>.md` starts with minimal YAML frontmatter as its source of
truth:

```yaml
---
title: Human-Readable Spec Title
status: draft
summary: One-line description of scope and outcome.
updated: YYYY-MM-DD
---
```

Key       | Required | Meaning
--------- | -------- | -------------------------------------------------
`title`   | Yes      | Concise, single-line specification title.
`status`  | Yes      | One of `draft`, `review`, `active`, or `landed`.
`summary` | Yes      | Single-line summary matching the index row below.
`updated` | Yes      | Last substantive edit date (`YYYY-MM-DD`).

## Lifecycle States

Specs are living documents and may be updated at any stage as the system
evolves:

-   **`draft`** — Needs fleshing out (early ideas, stubs, and incomplete
    designs).
-   **`review`** — Fleshed out and awaiting review or open design decisions.
-   **`active`** — Approved and currently in progress.
-   **`landed`** — Shipped living specs and contracts, edited freely as behavior
    changes.

Keep each spec's frontmatter `status` and its section below in sync (enforced by
`verifiers/doctor.sh --strict`).

## Priority Legend

Backlog items inside roadmap specs use the following priority markers:

-   **`[P0]`**: Critical / next-up architectural or trust priority.
-   **`[P1]`**: High-value follow-up once `P0` dependencies land.
-   **`[P2]`**: Exploratory or lower-urgency capability.
-   **Human-gated**: Items under `Requires human thinking` require explicit
    owner sign-off before execution.

## Index

### `draft`

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Spec | Summary | Updated |
|---|---|---|
| [`agent-docs.md`](agent-docs.md) | Roles, context budgets, and drift checks for agent-facing docs. | 2026-12-21 |
| [`btw-command.md`](btw-command.md) | Ephemeral or side-thread /btw aside command for omnibox and CLI. | 2026-12-22 |
| [`contributing.md`](contributing.md) | Local dev-server stack testing and flywheel PR or CL submission. | 2026-12-22 |
| [`diff-mode.md`](diff-mode.md) | Physical and conceptual diffs, git/review providers, and comment tasks. | 2026-12-22 |
| [`evals.md`](evals.md) | Release-gating regression suites, benchmarks, and eval-bundle hygiene. | 2026-12-22 |
| [`flywheel-publish.md`](flywheel-publish.md) | Live user-stack prototyping and pluggable one-click patch publishing. | 2026-12-21 |
| [`meta-muse.md`](meta-muse.md) | Securely connect a personal Meta Muse to a self-hosted OSS swarm. | 2026-12-22 |
| [`reliability.md`](reliability.md) | Five reliability levers, action items, and scoreboard metrics. | 2026-12-22 |
| [`swarm-and-pm.md`](swarm-and-pm.md) | Multi-agent coordination, PM gates, pulse loop, and flywheel backlog. | 2026-12-22 |
| [`trust.md`](trust.md) | Calibrated trust model, earned autonomy ladder, and security backlog. | 2026-12-22 |
| [`user-docs.md`](user-docs.md) | Audiences, progressive surfaces, and structure for user-facing docs. | 2026-12-22 |
| [`web.md`](web.md) | Replaceable OOP web plugin and swappable network-policy egress. | 2026-12-22 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### `review`

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Spec | Summary | Updated |
|---|---|---|
| [`blocks.md`](blocks.md) | Peer-actor blocks, negotiated UI paradigms, widgets, and UX backlog. | 2026-12-22 |
| [`keyboard-shortcuts.md`](keyboard-shortcuts.md) | Keyboard-first Workbench, base/plugin shortcuts, and modular overrides. | 2026-12-23 |
| [`multi-user.md`](multi-user.md) | Personal and shared Stores, multi-swarm routing, RBAC, and unified UI. | 2026-12-25 |
| [`service-topology.md`](service-topology.md) | Single-binary imp {store, ui, agent} topology, Store API, and cutover. | 2026-12-25 |
| [`tailscale.md`](tailscale.md) | Private Tailscale HTTPS setup, Rex UX analysis, and phone onboarding. | 2026-12-22 |
| [`tasks.md`](tasks.md) | Unified recursive tasks plugin, provenance, nav tab, badge, and DAG. | 2026-12-23 |
| [`views.md`](views.md) | Views plugin architecture, dashboard grammar, data modeling, and class/instance lifecycle. | 2026-12-23 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### `active`

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Spec | Summary | Updated |
|---|---|---|
| [`agent-runtimes.md`](agent-runtimes.md) | Peer agent runtimes, agent_runtime = 1 wire seam, plugin-vs-agent composition, and unified usage/quota. | 2026-12-23 |
| [`agent-types.md`](agent-types.md) | Open-ended agent types, deployment bindings, and Chief of Staff RFC. | 2026-12-22 |
| [`architecture-roadmap.md`](architecture-roadmap.md) | Approved runtime architecture queue and human-gated harness backlog. | 2026-12-22 |
| [`brief.md`](brief.md) | Zero-token Brief projection, overlay actions, and narrative contract. | 2026-12-25 |
| [`computer-use.md`](computer-use.md) | Unified OOP computer-use plugin, backends, policy, and takeover UI. | 2026-12-25 |
| [`cos.md`](cos.md) | Landed Chief of Staff bundle, policy baseline, and remaining WIP. | 2026-12-22 |
| [`flywheel-media.md`](flywheel-media.md) | Ingest external news, podcasts, talks, and launches into grounded, manually triaged GitHub issues. | 2026-12-22 |
| [`flywheel.md`](flywheel.md) | Action-first desktop/mobile Flywheel UX, KPIs, controls, and audits. | 2026-12-24 |
| [`instant-local-ui.md`](instant-local-ui.md) | End-to-end architecture, principles, hard budgets, Rex transfer matrix, M0–M3 roadmap, and permanent four-tier anti-regression/anti-drift ratchets for a zero-wait, local-feeling Impromptu UI across desktop, remote Tailscale, and mobile. | 2026-12-24 |
| [`mobile-native.md`](mobile-native.md) | Public iOS and Android companion apps for self-hosted instances. | 2026-12-23 |
| [`model-usage-quota.md`](model-usage-quota.md) | Canonical capability-based usage events, compositional quota constraints, and materialized rollups. | 2026-12-22 |
| [`offline.md`](offline.md) | Read-through UI cache and durable causal offline write queue. | 2026-12-21 |
| [`plugin-setup.md`](plugin-setup.md) | Declarative plugin.toml [setup], DoorClass::OneWay install recipes, keychain/vault secrets, and readiness UX. | 2026-12-23 |
| [`ui-roadmap.md`](ui-roadmap.md) | Phased M0–M9 execution backlog for the domain-free UI engine. | 2026-12-22 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### `landed`

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Spec | Summary | Updated |
|---|---|---|
| [`app-host-contract.md`](app-host-contract.md) | Typed boundaries for external hosts composing Impromptu cleanly. | 2026-12-23 |
| [`code-style.md`](code-style.md) | Rust/TS standards, architecture boundaries, and review rubric. | 2026-12-22 |
| [`concentric-trust-rings.md`](concentric-trust-rings.md) | Four inward-only trust rings and single composition root contract. | 2026-12-22 |
| [`self-hosting-tiers.md`](self-hosting-tiers.md) | Three-tier self-hosting lifecycle and anti-brick promotion invariants. | 2026-12-22 |
| [`store.md`](store.md) | Typed nodes, typed edges, O(1) schema registry, and edge backfill. | 2026-12-22 |
| [`tool-access.md`](tool-access.md) | Default agent toolsets, DoorClass risk tiers, and safe escalation. | 2026-12-22 |
| [`visual-style.md`](visual-style.md) | Calm operational workbench tokens, component rules, and UI rubric. | 2026-12-24 |
| [`workbench.md`](workbench.md) | Three-plugin Workbench shell, omnibox, settings, quota, and chat. | 2026-12-24 |
| [`workflows.md`](workflows.md) | Composing multi-step workflows externally over imp spawn and Context. | 2026-12-22 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
