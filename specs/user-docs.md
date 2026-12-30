---
title: User-Facing Documentation
status: draft
summary: Audiences, progressive surfaces, and structure for user-facing docs.
updated: 2026-12-30
---

# User-Facing Documentation

Strategy draft for Impromptu's human, user-facing documentation after retiring
the legacy mixed `docs/` directory in favor of `specs/`. Captures scope,
audiences, progressive-disclosure surfaces, and open decisions so end-user docs
are revisited intentionally rather than leaking back into `specs/`.

Pair with [`agent-docs.md`](agent-docs.md) for agent-consumed documentation and
[`README.md`](README.md) for the `specs/` lifecycle.

## 1. Scope & Goals

-   **Keep `specs/` strictly for specs:** Give onboarding, tutorials, how-to
    guides, and user reference a clear home and graduation trigger without
    turning `specs/` into a user manual or recreating a mixed `docs/` dumping
    ground.
-   **Document shipped behavior only:** User-facing docs describe what works
    today in a released or current build, never `draft`, `review`, or unshipped
    `active` proposals.
-   **Meet users where they are:** Prefer concise, contextual help inside
    `README.md`, CLI `--help`, and Workbench before adding a separate website.
-   **Generate reference, don't hand-copy it:** Derive flags, config schemas,
    plugin manifests, and UI component APIs from code so prose stays small and
    accurate.
-   **Stay 100% OSS-pure:** Base user docs cover open-source `imp`; downstream
    `[[stack]]` overlays host any organization-specific setup guides separately.

## 2. Audiences

1.  **First-run self-hoster:** Installs `imp`, connects a model provider, runs a
    first turn and `imp ui`, exposes the server safely if remote, and optionally
    pairs a companion app (see [`mobile-native.md`](mobile-native.md)).
2.  **Everyday operator / user:** Works across channels, threads, agents,
    skills, tool approvals, model routing/quota, `imp upgrade`
    (`check`/`sync`/`rollback`), backups, and basic troubleshooting.
3.  **Customizer & plugin/stack author:** Layers a `user` `[[stack]]` directory,
    writes `SKILL.md` guides, themes, `.layout.json` layouts, panes/widgets,
    sandboxed `<imp-frame>` (`/api/frame`) modules, or `plugin.toml` plugins
    using `imp pkg` and `imp inspect`, and shares changes upstream (see
    [`flywheel-publish.md`](flywheel-publish.md)).
4.  **Downstream integrator / host author:** Layers an `org` `[[stack]]`
    overlay, configures custom `[flywheel.*]` hooks or `WorkspaceBackend`
    adapters, or integrates an external host against Impromptu's contracts.

## 3. Relationship to `specs/` & `agent-docs.md`

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Track | Primary reader | Answers | Includes unshipped ideas? |
|---|---|---|---|
| `specs/` | Maintainers, contributors, agents | *Why* and *what* is the contract, invariant, or design? | Yes (`draft`, `review`, `active`, `landed`) |
| User docs (this spec) | Humans running or extending `imp` | *How* do I install, use, customize, or fix this? | No (shipped behavior only) |
| Agent docs ([`agent-docs.md`](agent-docs.md)) | LLMs and coding/runtime agents | What minimal rules, skills, and schemas govern this turn? | Only when reading a scoped `specs/` file on demand |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

`landed` specs are the upstream source of truth for behavior and invariants.
User docs translate settled contracts into task-oriented workflows and link to
the relevant `landed` spec when deep rationale is useful, instead of copying
design-doc prose.

## 4. Progressive-Disclosure Surfaces

Start lean and escalate to the next surface only when a lighter one cannot hold
the content cleanly:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tier | Surface | Role & content | Source of truth |
|---|---|---|---|
| 1 | `README.md` | Front door: mental model, quickstart, core use cases, workspace map, and pointers (kept crisp, not a manual) | Repo root |
| 2 | CLI `--help`, `imp inspect`, `imp pkg` | Task-time flag/subcommand usage, live config provenance, schema dumps, and side-effect-free dry runs | `clap` defs in `imp/src/cli/` and runtime schemas |
| 3 | In-app / Workbench help (`clients/web/`, `packages/workbench/ui/`) | Empty states, omnibox/command hints, `Settings -> Plugins & Skills` descriptions, inline config help, and onboarding cues | `plugin.toml`, `schemars::JsonSchema`, UI copy |
| 4 | Per-directory `README.md`s | Concise crate/module guides (`core/`, `packages/`, `imp/`, `clients/web/`, `tools/eval/`, `tools/verify/`, `skills/`) for authors and contributors | Co-located with each directory |
| 5 | Dedicated user-docs surface / site *(deferred)* | Multi-page onboarding, tutorials, how-to guides, troubleshooting, and searchable generated reference | Added only after hitting the graduation trigger below |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Content Structure (When Tier 5 Graduates)

Organize dedicated user docs into four distinct shapes so readers find the right
depth immediately:

-   **Onboarding & tutorials:** Zero-to-first-turn quickstart, self-hosting
    setup, and a short end-to-end "first customization" (adding a skill, theme,
    or layout in a `user` `[[stack]]` layer).
-   **How-to guides:** Goal-focused recipes (provider routing, multi-agent
    workflows, permissions and trust, remote access/mobile pairing, upgrading
    and rolling back, authoring a `plugin.toml` plugin, running `tools/eval/`).
-   **Reference (generated first):** CLI commands/flags, `config.toml` and
    `plugin.toml` schemas, `[[stack]]` merge rules, RPC/HTTP endpoints, and
    `@imp/{theme,core,components}` APIs (reusing `clients/web/dist/custom-elements.json`
    from `clients/web/scripts/gen_cem.ts`).
-   **Concepts:** Short mental-model notes (`imp = core + plugins`, agents vs.
    plugins vs. skills, `Store` vs. `Tape`, `[[stack]]` layering, capability vs.
    policy) linking to `ARCHITECTURE.md` and `landed` specs for internals.

### Graduation Trigger & Freshness

Keep Tier 5 unbuilt while `README.md`, `--help`, Workbench help, and
per-directory `README.md`s suffice. Stand up a dedicated user-docs
directory/site once external self-hosters or plugin authors need multi-step
tutorials, versioned guides, or searchable reference that would bloat
`README.md`.

When added, enforce deterministic hygiene in `tools/verify/`: zero dead relative
links, schema/CLI reference regenerated or diff-checked against source, runnable
quickstart/config snippets checked where cheap, and full OSS-purity scanning.

## 5. Reference Preset: Solo 1–2-Worker Tight-Budget Configuration

Under a tight token or request budget (for example, a single-user monthly
subscription or low-RPM API tier), keep the full deterministic workflow and
verification gates intact and throttle **parallelism** instead. The example
below is a complete, schema-valid `config.toml` fragment for a solo setup capped
at `2` concurrent background workers (set `max_concurrent_tasks = 1` and
`[swarm.pools.worker].max_concurrent = 1` for strict single-worker execution)
that progressively dials concurrency down to `1` as quota headroom tightens and
stops cleanly at `QuotaGuard` before exhausting the window:

```toml
# solo-tight-budget.toml
[models]
default = "gemini/gemini-2.5-pro"

[spawn_limits]
max_children = 6

[swarm]
count = 1

[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 2
default_worker_model = "gemini/gemini-2.5-pro"

[swarm.pools.worker]
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 2

[swarm.pools.reviewer]
lifecycle = "scoped"
scope = "task"
binding = "task_review"
max_concurrent = 1

[plugins.pool_caps]
enabled = true
count_actors = true
count_tasks = false
caps = { "role:worker" = 2, "role:reviewer" = 1 }

[plugins.review_gate]
enabled = true
default_required_approvals = 1
mode = "pool"

[plugins.spare_quota]
enabled = true
reset_horizon_ms = 1800000
min_remaining_pct = 40
max_dispatch_per_tick = 1
reserve_for_high_priority = true
high_priority_max = 1
min_backlog_priority = 3

[plugins.spare_quota.scale_down]
enabled = true
start_pct = 40
floor_pct = 10
hysteresis_pct = 5
cooldown_ms = 120000
min_concurrent = 1
steps = 4

[plugins.quota_guard]
default_cooldown_ms = 60000
max_cooldown_ms = 600000
max_retry_after_ms = 10000
wake_jitter_ms = 500
park_on_exhausted = true
warn_at_ratio = 0.75
max_total_tokens = 2000000
```

### How the Knobs Interact

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Regime | Condition (example above) | Background worker cap | Behavior |
|---|---|---|---|
| **Spare scale-up** (`SpareQuota`) | Headroom `>= 40%` (`min_remaining_pct`), bucket `full`, within `reset_horizon_ms` of reset | `2` (configured) | Drains at most `max_dispatch_per_tick = 1` backlog task onto idle workers; yields to queued P0/P1 work. |
| **Normal** (`full`) | Headroom `>= 40%` (`start_pct`) outside reset horizon | `2` (configured) | Full configured concurrency; `swarm.spare_quota.scale` stays absent (zero idle-tick writes). |
| **Smooth scale-down** (`scaled_down`) | Headroom `< 40%` (`start_pct`), stepping down to `<= 10%` (`floor_pct`) across `steps = 4` | `2 -> 1` (down to `min_concurrent = 1`) | Dials down new background admissions monotonically without interrupting in-flight turns or lowering `review_gate` / verifier gates. |
| **Hard stop** (`hard_stop` / `QuotaGuard`) | `remaining_fraction <= 0`, active `quota.mark.*`, `circuitOpenUntilMs`, or `guardrail.wouldTrigger` | `0` | Blocks new background/P0 pool dispatches; `QuotaGuard` fails over or parks exhausted turns cleanly (`park_on_exhausted = true`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Monotonicity invariant:**
    `0 <= floor_pct < start_pct <= min_remaining_pct <= 100` (validated strictly
    when `scale_down.enabled = true`). `SpareQuota` never drains backlog on a
    bucket while it remains `scaled_down` or `hard_stop`, including during a
    hysteresis or cooldown hold.
-   **Anti-flap recovery:** Scale-down applies immediately when headroom drops;
    stepping back up requires both `hysteresis_pct` extra headroom above the
    step threshold (here `>= 45%` to return to `full`, or `100%`
    unconditionally) and at least `cooldown_ms` elapsed since the last
    transition (an explicit `quota.cleared.*` watermark newer than a `hard_stop`
    transition releases the hold immediately).
-   **Priority under tight headroom:** Human-facing/interactive turns (standing
    actors, `lead`/`chat`/`cos` roles, `interactive` / `human-facing` nodes, and
    human-authored thread scopes) retain the full configured cap. `P0` work
    sorts ahead of background work and receives `+1` reserved slot above the
    scaled background cap (clamped to the configured cap) during `scaled_down`.
-   **Virtual models & observability:** `SpareQuota` resolves
    `[[models.virtual]]` and optional
    `[plugins.spare_quota.scale_down.model_aliases]` failover groups to their
    healthiest candidate. Transitions emit `trace.quota_scale_changed` (with
    `phase`, `scale_bps`, `reason`, and `effective_pool_caps`), while
    `trace.pool_cap_reached`, `RolePoolSnapshot`, and
    `DispatchSweepReport.quota_scale_caps` surface the effective cap and reason.
-   **Strict 1-worker variant:** Change `max_concurrent_tasks = 1`,
    `[swarm.pools.worker].max_concurrent = 1`, and
    `[plugins.pool_caps].caps = { "role:worker" = 1, "role:reviewer" = 1 }` (and
    optionally `max_dispatch_per_tick = 0` to disable spare-quota backlog
    draining while keeping `scale_down` active).

## 6. Open Design Questions

1.  **Graduation trigger & path:** What concrete milestone triggers Tier 5
    (e.g., first public release, mobile companion launch, or `README.md` length
    cap), and should it reuse `docs/` (strictly user-facing, specs still
    forbidden) or a distinct name such as `guide/` or `site/`?
2.  **Rendering & hosting:** Prefer zero-build Markdown in the repo, a minimal
    static-site generator (e.g., `mdBook` for a Rust-first toolchain), or also
    serving bundled help directly from `imp ui` for offline self-hosters?
3.  **Single-sourcing with agent docs:** Which generated artifacts (CLI flags,
    `JsonSchema` config tables, `clients/web/dist/custom-elements.json`, `llms.txt`) can
    feed both human reference pages and [`agent-docs.md`](agent-docs.md) from
    one generator without cluttering either reader?
4.  **Versioning:** Should user docs track `main` only at first, or publish
    per-release snapshots aligned with `imp upgrade` and mobile client/server
    protocol versions?
5.  **First-run onboarding UX:** Should onboarding rely on a sharp default plus
    a short static quickstart, or an interactive in-Workbench walkthrough that
    guides a user through one reversible "first mold" customization?

## 7. Non-Goals

-   Creating a docs site, choosing a generator, or rewriting `README.md` and
    per-directory `README.md`s right now.
-   Moving design specs, RFCs, or roadmap items out of `specs/`.
-   Documenting downstream-only deployments inside the OSS repository.
