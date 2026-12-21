# Impromptu Roadmap (`todo/`)

The Impromptu roadmap is organized by theme under `todo/` (indexed from root
`TODO.md`). All files under `todo/` remain strictly open-source pure with zero
internal hosts, paths, or proprietary references.

## Thematic Index

| File                                 | Scope                                 |
| ------------------------------------ | ------------------------------------- |
| [`TRUST.md`](TRUST.md)               | First-principles calibrated trust,    |
:                                      : Earned Autonomy Ladder (Day 1 -> Week :
:                                      : 4 / Rungs 0–5), anti-fatigue UX,      :
:                                      : Widgets trust loop, and `P0`/`P1`     :
:                                      : trust & security roadmap              :
:                                      : (`ProofReceipt`, Ring 2/3b + Tier     :
:                                      : isolation, `ToolGrant`,               :
:                                      : `TrustReadinessSignal`, Observatory   :
:                                      : calibration scorecards).              :
| [`RELIABILITY.md`](RELIABILITY.md)   | 5-lever Reliability Engineering Stack |
:                                      : (shrink probabilistic surface,        :
:                                      : fail-closed verification ladders &    :
:                                      : mutation oracles, containment &       :
:                                      : `EX_TEMPFAIL` error taxonomy,         :
:                                      : `Store`-canonical state hygiene &     :
:                                      : banning silent fallbacks, One-Way     :
:                                      : Reliability Ratchet) mapped to        :
:                                      : prioritized Impromptu action items +  :
:                                      : 5 hard scoreboard metrics.            :
| [`UI.md`](UI.md)                     | Inverted 4-folder linear              |
:                                      : `ui/{theme,core,components,widgets}`  :
:                                      : DAG (zero vendoring, headless `core/` :
:                                      : behaviors, retiring `sdk/`), unified  :
:                                      : `core/mount` JSON-to-`<imp-*>` tree   :
:                                      : (`ui/layouts/*.json`, shelving        :
:                                      : `.tmux` UI layouts & retiring         :
:                                      : `view_spec.ts`), 100% flat `<imp-*>`  :
:                                      : components (`<imp-frame>`,            :
:                                      : `<imp-scroll>`, zero-dep              :
:                                      : `<imp-plot>`), universal WebMCP +     :
:                                      : `imp ui state|tools|call` surface,    :
:                                      : 3-rule styling law, and the full      :
:                                      : 122-item component superset ledger.   :
| [`WIDGETS.md`](WIDGETS.md)           | Product Bar, Impromptu Widgets        |
:                                      : architecture & UX takeaways           :
:                                      : (`ViewSpec` micro-atoms,              :
:                                      : `sm`/`md`/`lg` slots, Store-canonical :
:                                      : state, 0-token default refresh, 1-tap :
:                                      : `Fix with Impromptu`, `cron` reaping, :
:                                      : mobile/PWA -> native                  :
:                                      : `WidgetKit`/Glance path), and         :
:                                      : deferred UI/interactive UX items.     :
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | Approved & queued runtime             |
:                                      : architecture (`#1`–`#4`\:             :
:                                      : `Turn`/`ModelRouter`/`QuotaGuard`,    :
:                                      : `EmitRouter` URIs + warm              :
:                                      : `inproc\://` + domain-free `Store`,   :
:                                      : `plugins/workspace/`, `advisor` +     :
:                                      : virtual-model state), Core            :
:                                      : Philosophies, atomic multi-event      :
:                                      : transactions (`C0`/`C1`), OOP         :
:                                      : unbundling, compaction, and           :
:                                      : cross-harness runtime ideas.          :
| [`SWARM_AND_PM.md`](SWARM_AND_PM.md) | Goal/step-DAG binding over            |
:                                      : domain-free `Store`, edge-case-first  :
:                                      : task contracts, disjoint path         :
:                                      : validation, autonomous PM watchdogs,  :
:                                      : attention budgeting, multi-human      :
:                                      : channel ACLs, Proactive Pulse Loop,   :
:                                      : and the Automatic Maintenance         :
:                                      : Flywheel.                             :
| [`EVALS.md`](EVALS.md)               | Release-gating harness & triad        |
:                                      : regression suites (`eval/`),          :
:                                      : post-refactor architecture benchmarks :
:                                      : (`#1`–`#4`), swarm rework-efficiency  :
:                                      : evals, two-tier `gates` vs.           :
:                                      : `scorers`, multi-candidate SxS        :
:                                      : matrix, and trajectory-mined bundle   :
:                                      : hygiene.                              :
| [`COMMANDS.md`](COMMANDS.md)         | Slash (`/`) commands across the       |
:                                      : omnibox and CLI sessions, starting    :
:                                      : with the `/btw` side-question / aside :
:                                      : command.                              :

## Priority Legend

-   **`[P0]`**: Critical / next-up architectural or trust priority.
-   **`[P1]`**: High-value follow-up once `P0` dependencies land.
-   **`[P2]`**: Exploratory or lower-urgency capability.
-   **Human-gated**: Items under `Requires human thinking` require explicit
    owner sign-off before execution.
