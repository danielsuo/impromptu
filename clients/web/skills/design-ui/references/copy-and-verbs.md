# Reference: Copy, Plain English & Canonical Verbs

Every label in an operational UI is a contract. Users should never have to
guess whether a button sends a message, mutates a status, or hides a row — and
a cold reader should understand every metric and heading without opening the
source code.

## 1. Canonical Action-Verb Lexicon (1 Verb = 1 Mutation = 1 Store Path)

Identical verbs must perform the **exact same mutation**, write to the **exact
same Store path**, and offer the **exact same presets** on mobile, foldable,
and desktop.

| Verb | Meaning & Mutation | Resolving? | Door | Banned Synonyms & Traps |
| --- | --- | --- | --- | --- |
| `Choose` | Commit selected typed option (`option_id` + optional note) -> `answered` | Yes (to `Answered` strip) | `two-way` or `one-way` (per option) | **`Accept default`**, `Decide` (when it only opens a blank drawer), `OK` |
| `Ask a question` | Post clarifying question; keeps item `open` / `clarifying` with all options intact | **No** (stays in place) | `two-way` | `Reply` when it silently flips status to `in_progress` |
| `Other direction` | Submit freeform alternative answer -> `answered` | Yes (to `Answered` strip) | `two-way` | Mixing into `Ask a question` |
| `Ping lead` | Notify the lead/owner role; does **not** mutate task status | **No** (stays in place) | `two-way` | **`Unblock`**, `Nudge` (pick one word everywhere) |
| `Resume` / `Requeue` | Explicitly mutate a halted/blocked task status back to `todo` | Yes (moves out of blocked) | `two-way` | Calling this **`Unblock`** alongside a notification button |
| `Retry` / `Run` | Trigger a fresh execution or check; outcome is asynchronous | **No** until server confirms | `two-way` (or `one-way` if external) | Optimistically removing a halted card that snaps right back |
| `Snooze` | Unified presets (`1h`, `4h`, `Tomorrow 9 AM`, `1 week`) -> canonical `snoozed_until_ms` on subject node | Yes (to `Snoozed` across **all** views) | `two-way` | `Defer 4h`, mobile `24h` vs. desktop `7d`, per-view `Hide` |
| `Cancel` / `Delete` | `Cancel` = abort/mark `cancelled`; `Delete` = remove entity (with impact audit) | Yes | `two-way` (soft) / `one-way` (hard) | `Dismiss` when it only hides until the next version bump |

### Supporting UI Verbs

-   **`Clear filters` / `Clear search` / `Reset filters`:** Remove active
    narrowing criteria without mutating Store records (`read`).
-   **`Reset to default`:** Restore a single overridden setting to its schema
    default (`two-way`, with `Undo`).
-   **`Open`:** Navigate to or reveal the canonical detail surface (`read`).
    Never hide a mutation behind `Open` or `View`.
-   **`Revoke <target>` / `Delete <target>`:** Always pair destructive
    `<imp-confirm-gate>` `confirm-label` verbs with the specific noun
    (`Revoke key`, `Delete view`, `Delete workspace`) — never bare `Confirm`,
    `Yes`, or `OK`.
-   **`Save` vs. live toggle:** Use `Save` only on transactional `<imp-form>`
    submissions; live `<imp-switch>` toggles apply immediately at `0 ms` with
    no redundant `Save` button.

### Why `Unblock` and `Accept default` Are Permanently Banned

-   **`Unblock`** hides two incompatible actions: notifying someone (no status
    change) vs. forcing a task back to `todo`. Always pick `Ping lead` or
    `Resume` / `Requeue` based on the actual mutation.
-   **`Accept default`** hides *what* the user is approving (typically because
    an option label was too long for a narrow button). Wrap the real option
    label and use `Choose` (or `Choose <short option>`).

## 2. The Stranger Test: Plain English Over Jargon & Store Internals

Before shipping any view, read every visible string as a teammate seeing the
screen for the first time. Keep real proper nouns, but translate internal
enums, abbreviations, and Store plumbing into plain English in L0/L1 (put raw
identifiers inside collapsed L2 `<imp-section title="Technical details">`).

| Avoid (Jargon / Internal Leak) | Write Instead (Plain English) |
| --- | --- |
| `New View Class`, `View class`, `ViewInstance` | `New view`, `view`, `placed view` |
| `dead` (agent/process status) | `Unresponsive` or `Stopped` (with last heartbeat age) |
| `over floor`, `fair share` vs. `trigger limit` | `Above reserved share`, `Reserved share` vs. `Throttle limit` (formula in tooltip) |
| `prom/mrg/q/blk` | `Promote`, `Merge`, `Queued`, `Blocked` |
| `3412m` | `2d 9h` (via `formatDuration` in `clients/web/core/format.ts`) |
| `41% clean` | `41% passed without retry` (or name the exact condition) |
| `17 gates · 30 open edges (0 cut)` | `17 checks · 30 waiting dependencies` |
| `12 parked after repeated failures` (for external waits) | `12 on external hold` (reserve failure copy for `failed_parked`) |
| `Blocked` + `Readiness: Ready` | One consistent state: e.g., `Waiting on 2 deps` or `External hold` |
| `Auto-Fixing` (with no linked `execution_id`) | `Queued for intake` (or `Waiting to start`) |
| `78 active` (from a 24h window, `0` running) | `0 running · 78 seen (24h)` |
| Raw `store.db` (especially on non-SQLite backends) | Friendly workspace or store name |
| Raw UUIDs, Store tags (`channel:…`), agent watermarks | Omit from L0/L1; keep copyable inside collapsed `Technical details` |
| Unexplained moon/status icon or `6-hue One Dark` | Labeled state (`Snoozed`, `Idle`) and plain theme name |
| Hardcoded model/checkpoint names in tier guidance | Abstract `top-tier model` / `second-tier model` |

## 3. Honest Denominators, Units & Freshness Copy

-   **Name every `%` denominator and actor:** Write `16% of your 25% cap` or
    `4% of shared pool`, not bare `16%`. Clarify scope when ambiguous: *"your
    account across all clients"* vs. *"this workspace"* vs. *"shared pool"*.
-   **Pair count with unit and grain:** Write `2/11 tasks done` (leaf tasks) or
    `3 outcomes · 14 tasks` — never mix containers and leaves under one bare
    number. Disclose bounded queries with `latest 100 loaded` or `100 of 420`.
-   **Separate sample age from fetch age:** Write `Data as of 17m ago` (from
    the payload's `as_of` timestamp) and, only when helpful, `Checked just now`
    (HTTP fetch time). Never write `Updated just now` when the underlying
    sample is stale.
-   **Honest missing values:** Write "— (no telemetry)", "— (untracked)", or
    "— (shared pool)" instead of `0` when data was not measured.
-   **Consistent units:** Never mix `req/min` and `req/day` in the same row,
    column, or comparison. Never claim `Pool overloaded 0%`.

## 4. Zero Fake Boilerplate Recommendations

-   **Never fabricate a `Fix:` or `Recommended:` line** when the underlying
    record has no typed recommendation. Delete static filler such as *"Open
    the decision to reply or pick an option"*, *"Review and take action"*, or
    *"Something needs your attention"*.
-   **Omit empty slots cleanly:** If `recommended_option_id` is null, render no
    `Recommended:` label and no primary option button. If a field has nothing
    meaningful to add, omit it instead of echoing the title.
-   **One rendering per fact:** State each `blocked_reason`, restart warning,
    or error cause **once** per card, panel, or drawer — never 3–4 times across
    header, callout, metadata cell, and body.
-   **Order context before action:** Place `Why:` and `if_ignored` before
    `Options:` and `Recommended:` so the reader understands the stakes first.

## 5. Casing, Directionality, Markdown & Microcopy Rules

-   **Strict sentence case:** Use sentence case for headings, buttons, tabs,
    badges, menu items, labels, and tooltips (`Create task`, `Clear filters`,
    `Technical details`, `Reset to default`). Capitalize only the first word,
    proper nouns, and genuine acronyms (`API`, `URL`, `SSE`, `CSV`).
-   **No directional words:** Avoid *"on the left"*, *"on the right"*,
    *"above"*, or *"below"* in user-facing UI copy when mobile stacking, split
    panes, or `dir="rtl"` reflows the layout. Name the control or section
    directly (e.g., *"in the filter bar"*, *"in Technical details"*).
-   **Render formatted prose properly:** Pass Markdown-formatted summaries and
    messages through `<imp-markdown>` — never leak literal `**`, `###`, or
    backtick fences into plain-text headings or cards.
-   **Short, unclipped placeholders:** Write crisp examples or 2–3 word hints
    (`Filter tasks…`, `New secret…`, `Paste redirect URL…`) that never clip at
    `375px` or `600px`. Placeholders never replace `<imp-field label="...">`.
-   **Actionable errors & validation:** State (1) what failed in plain English,
    (2) the untruncated cause/exit code when relevant, and (3) what to do next
    (*"Could not save timeout. Enter a whole number between 1 and 60."*).
    Never write blameful copy, vague *"Something went wrong"* with no detail,
    or unpopulated placeholder markers.
-   **Calm empty states:** Keep zero-states factual and brief (*"All caught
    up"*, *"No tasks match the current filter"*). Skip exclamation marks,
    emoji, and filler illustrations.
-   **Accessible names on icon-only controls:** Every `icon-only` `<imp-button>`
    or textless link carries a concise, verb-first `aria-label` matching its
    canonical verb (`Refresh`, `More actions`, `Close drawer`).
