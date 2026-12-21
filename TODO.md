# Impromptu TODO

## Product Bar (Revealed Preferences)

Every user-facing surface across `imp/` and `ui/` is held to three
non-negotiable product standards:

1.  **Fast**: Everything must be fast — low-latency responses, instant local/UI
    feedback, sub-second reloads, and zero sluggish paths.
2.  **Favorite UI Feature & Polish (must include `pet UI`)**: Looks great
    everywhere with crisp visual craft (typography, spacing, cohesive themes,
    smooth transitions) and signature, genuinely delightful UI interactions —
    with **`pet UI`** (`ui/widgets/pet/`) shipped as a flagship favorite UI
    feature.
3.  **Intuitive & Unambiguous Feedback**: Zero hunting for controls and zero
    wondering how an action works or whether it succeeded — clear affordances,
    predictable navigation, and immediate, unmistakable state confirmation.

--------------------------------------------------------------------------------

## Thematic Roadmap (`todo/`)

Detailed items live in focused thematic files under [`todo/`](todo/README.md)
while keeping `core/`, `host/`, `plugins/`, `imp/`, `ui/`, `eval/`, `skills/`,
`todo/`, and this root `TODO.md` strictly open-source pure
(`verifiers/doctor.sh` and `verifiers/pre_push_audit.sh`):

| Theme                                          | Key Topics                          |
| ---------------------------------------------- | ----------------------------------- |
| [`todo/TRUST.md`](todo/TRUST.md)               | Calibrated trust first principles,  |
:                                                : Earned Autonomy Ladder (Day 1 ->    :
:                                                : Week 4 / Rungs 0–5), anti-fatigue   :
:                                                : UX, Widgets trust loop, Concentric  :
:                                                : Trust Rings                         :
:                                                : (`docs/CONCENTRIC_TRUST_RINGS.md`), :
:                                                : Self-Hosted Tiers                   :
:                                                : (`docs/SELF_HOSTING_TIERS.md`),     :
:                                                : `ProofReceipt`, `ToolGrant`,        :
:                                                : `TrustReadinessSignal`, and         :
:                                                : Observatory scorecards.             :
| [`todo/RELIABILITY.md`](todo/RELIABILITY.md)   | 5-lever Reliability Engineering     |
:                                                : Stack (shrink probabilistic         :
:                                                : surface, fail-closed verification   :
:                                                : ladders & mutation oracles,         :
:                                                : containment & `EX_TEMPFAIL` error   :
:                                                : taxonomy, `Store`-canonical state   :
:                                                : hygiene & banning silent fallbacks, :
:                                                : One-Way Reliability Ratchet) + 5    :
:                                                : hard scoreboard metrics (`Pass@1`,  :
:                                                : `False-Green Escape Rate`,          :
:                                                : `Verifier Catch Rate`,              :
:                                                : `Undo/Correction Rate`, `MTTR`).    :
| [`todo/UI.md`](todo/UI.md)                     | Inverted 4-folder linear `ui/` DAG  |
:                                                : (`theme`, `core`, `components`,     :
:                                                : `widgets`; zero vendoring, headless :
:                                                : `core/` behaviors, retiring         :
:                                                : `sdk/`), unified `core/mount`       :
:                                                : JSON-to-`<imp-*>` tree              :
:                                                : (`ui/layouts/*.json`, shelving      :
:                                                : `.tmux` UI layouts & retiring       :
:                                                : `view_spec.ts`), 100% flat          :
:                                                : `<imp-*>` components                :
:                                                : (`<imp-frame>`, `<imp-scroll>`,     :
:                                                : zero-dep `<imp-plot>`), universal   :
:                                                : WebMCP + `imp ui state|tools|call`  :
:                                                : surface, 3-rule styling law, and    :
:                                                : the full 122-item component         :
:                                                : superset ledger.                    :
| [`todo/WIDGETS.md`](todo/WIDGETS.md)           | Impromptu Widgets architecture      |
:                                                : (`ViewSpec` micro-atoms,            :
:                                                : `sm`/`md`/`lg` slots,               :
:                                                : Store-canonical state, 0-token      :
:                                                : default refresh, 1-tap `Fix with    :
:                                                : Impromptu`, `cron` reaping,         :
:                                                : mobile/PWA -> native                :
:                                                : `WidgetKit`/Glance path) plus       :
:                                                : deferred UI & Interactive UX items  :
:                                                : (`SubmitQueue`, `"prompt-user"` /   :
:                                                : `trust.json`, replay, live          :
:                                                : dashboards + watchers, high-craft   :
:                                                : widget generation, Health Window).  :
| [`todo/ARCHITECTURE.md`](todo/ARCHITECTURE.md) | Workspace scope & Core Philosophies |
:                                                : (`core/`, `host/`, `plugins/*`,     :
:                                                : `imp/`, `ui/`, `eval/`), Approved & :
:                                                : Queued Architecture (`#1`–`#4`\:    :
:                                                : `Turn`/`ModelRouter`/`QuotaGuard`,  :
:                                                : `EmitRouter` URIs + warm            :
:                                                : `inproc\://` + domain-free `Store`, :
:                                                : `plugins/workspace/`, `advisor`),   :
:                                                : atomic `C0`/`C1` transactions, OOP  :
:                                                : unbundling, compaction, and         :
:                                                : cross-harness runtime ideas.        :
| [`todo/SWARM_AND_PM.md`](todo/SWARM_AND_PM.md) | Goal/step-DAG binding over          |
:                                                : domain-free `Store`,                :
:                                                : edge-case-first task contracts,     :
:                                                : disjoint path validation,           :
:                                                : autonomous PM watchdogs, attention  :
:                                                : budgeting, multi-human channel      :
:                                                : ACLs, Proactive Pulse Loop, and     :
:                                                : Automatic Maintenance Flywheel      :
:                                                : (`docs/FLYWHEEL.md`).               :
| [`todo/EVALS.md`](todo/EVALS.md)               | Release-gating harness & triad      |
:                                                : regression suites (`eval/`),        :
:                                                : post-refactor architecture          :
:                                                : benchmarks (`#1`–`#4`), swarm       :
:                                                : rework-efficiency evals, ongoing &  :
:                                                : one-off experiment design, two-tier :
:                                                : `gates` vs. `scorers`,              :
:                                                : multi-candidate SxS matrix, and     :
:                                                : trajectory-mined bundle curation.   :
| [`todo/COMMANDS.md`](todo/COMMANDS.md)         | Slash (`/`) commands across the     |
:                                                : omnibox and CLI sessions, starting  :
:                                                : with the `/btw` side-question /     :
:                                                : aside command.                      :
