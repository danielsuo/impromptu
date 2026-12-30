# Purpose Blueprint: Triage & Decision Queues

Use this blueprint for inboxes, briefs, approval queues, and any surface where
a human resolves pending decisions.

-   **5-second question:** *"What specifically needs my judgment right now, and
    what happens for each choice?"*
-   **Primary action:** Choose a concrete option on the top open decision (or
    ask a clarifying question without resolving it).
-   **Core invariant:** Density is for scanning lists; **legibility is for
    deciding**. Decision cards are explicitly exempt from the `40px` desktop /
    `56px` mobile repeating scan-row clamp.

## 1. Domain-Model-First Information Architecture

A triage UI cannot be clearer than the record behind it. Render strictly from a
canonical, typed decision packet in the Store — never scrape, regex, or slice
freeform `blocked_reason` prose in the UI or backend adapter to synthesize a
decision card.

-   **Required typed fields before rendering a decision:**
    -   Plain-English `title` / headline stating the concrete choice.
    -   `origin` / context (human-readable source, parent outcome, and
        `discussion_thread_id` / `origin_thread_id` — never an internal worker
        scratch thread).
    -   `why` (the actual blocker or question, in plain English, no raw UUIDs).
    -   `if_ignored` (what stalls, degrades, or happens by default if deferred).
    -   Typed `options[]`, each carrying a stable `id`, full `label`, concise
        `summary`, explicit `trade_off` / downside, and `door` (`two-way` or
        `one-way`).
    -   Optional `recommended_option_id` foreign key (nullable — never inferred
        from `options[0]`).
    -   Optional `evidence[]` links (gated with `isSafeUrl` from
        `clients/web/core/format.ts`; unsafe or protocol-relative URLs render as plain
        text).
-   **Zero fake recommendations:** If `recommended_option_id` is absent or does
    not match any option `id`, render **zero** primary option buttons. Never
    emit static boilerplate such as *"Open the decision to reply or pick an
    option"* or place a canned `Fix:` line above `Why:`.
-   **One queue, one badge, one snooze store:** Keep a single canonical
    attention queue carrying the **sole** amber (`--imp-warn`) attention badge
    in the app. Sibling pipeline or monitoring views link to or embed the
    canonical `<imp-decision-card>` instead of cloning a second queue, a second
    attention enum, or a per-view hide flag. Persist snoozes to one canonical
    `snoozed_until_ms` field on the subject node so every view agrees.

## 2. Canonical Band Anatomy (Top to Bottom)

| Band | Contents | Rules |
| --- | --- | --- |
| **B0 — Header** | Single-row title, open count, `<= 1` `<imp-filter-box>`, refresh | Count matches the exact open cards in B1 (excludes `answered` and `snoozed`). No second toolbar row or kicker. |
| **B1 — Open decisions** | Ordered `<imp-decision-card>` list inside `<imp-scroll>` | Reading order inside every card: headline -> origin/context -> `Why:` -> `if_ignored` -> evidence chips -> **full untruncated** options (label, summary, trade-off, `door` badge) -> inline clarifying Q&A -> action bar. |
| **B2 — Answered strip** | Calm, quiet or collapsed `Answered · waiting on agent` `<imp-section>` | Shows chosen option or freeform answer + timestamp. Neutral tone (never amber). After the response SLA (e.g., `15m`), surfaces `Still waiting · Ping lead`. |
| **B3 — Snoozed** | Collapsed-by-default `Snoozed (N)` `<imp-section>` | Shows wake time (`tabular-nums`) and a 1-tap `Resume` / unsnooze action. Clicking `N` reveals all `N` snoozed items. |

### Cognitive-Load Budget

-   **`<= 1` recommended (primary) option per card**, matched strictly by
    `recommended_option_id`. All other options use `variant="secondary"` or
    `variant="outline"` on `<imp-button>`.
-   **`<= 3` top-level labeled actions** in the card action bar (e.g., `Choose`,
    `Ask a question`, `Snooze`), with secondary actions (`Other direction`,
    `Ping lead`, `Cancel`) in an `<imp-menu>` overflow.
-   **`<= 1` rendering per fact:** Never repeat the headline inside `Why:`, or
    duplicate a blocker reason in both the card header and an expanded drawer.
-   **Zero raw internals in L0/L1:** Move raw Store IDs, UUIDs, tags, agent
    watermarks, and full technical specs into a collapsed
    `<imp-section title="Technical details">` (L2).

## 3. One Canonical Decision Card & Zero Truncation

Always render decisions with `<imp-decision-card>`
(`clients/web/components/decision_card.ts`). Never fork a stripped-down card in another
plugin with different buttons, field order, or truncation rules.

-   **Never truncate questions, options, or trade-offs:** Two options often
    share a 40-character prefix and differ only in the trailing clause (for
    example, *"Approve schema reorder and keep backfill"* vs. *"Approve schema
    reorder and drop backfill"*). Wrap option labels, summaries, trade-offs,
    button labels, and `if_ignored` naturally.
-   **Ban server-side and CSS slicing:** Never clamp option labels to 1 line,
    never slice at fixed character caps, never replace a long label with
    `"Accept default"`, and never glue a second sentence after an ellipsis.
-   **Keep `Why:` before `Recommended:` / `Fix:`:** Readers must understand the
    problem and stakes before seeing a proposed choice.
-   **Readable measure:** Cap prose blocks inside wide desktop cards at
    `var(--imp-measure)` (`68ch`) with `text-wrap: pretty` so lines stay easy to
    scan instead of stretching wall-to-wall.
-   **Evidence chips:** Use `<imp-chip>` or compact safe-URL links showing the
    human-readable artifact name (diff, log tail, change revision, thread).
    Wrap unspaced tokens with `overflow-wrap: anywhere; min-inline-size: 0`.

## 4. Reversible vs. One-Way Confirmation & Action Semantics

Every action declares its `door` (`read | two-way | one-way`) and whether it is
**resolving** or **non-resolving** (see
[../copy-and-verbs.md](../copy-and-verbs.md) and
[../interactions-and-motion.md](../interactions-and-motion.md)):

| Action | Door | Resolving? | `0 ms` Visual Behavior |
| --- | --- | --- | --- |
| `Choose` (reversible option) | `two-way` | Yes (to B2) | Move card immediately to `Answered · waiting on agent`, decrement B0/nav count, focus next open card, morph working `<imp-toast>` via `createWorkingToasts` with `Undo`. |
| `Choose` (irreversible option) | `one-way` | Yes (after confirm) | Open `<imp-confirm-gate reversibility="one-way">` showing the **full untruncated** target, consequence, and `escapeApprovalText`-sanitized payload (plus `require-match` for destructive/high-blast actions). Fail closed offline (`E_OFFLINE_ONE_WAY`). On confirm, show working state and move to B2. |
| `Other direction` | `two-way` | Yes (to B2) | Submit freeform alternative answer (optional note preserved on error); move to B2 with `Undo`. |
| `Ask a question` | `two-way` | **No** | Keep card **open** in B1 with all options intact; enter `clarifying` state and append the inline Q&A entry. Never flip a blocked task to `in_progress`. |
| `Ping lead` | `two-way` | **No** | Keep card **in place**; morph inline chip/button to `Pinged lead · just now` + polite toast. Never remove the card (prevents snap-back). |
| `Retry` / `Run` | `two-way` (or `one-way` if external) | **No** until confirmed | Keep card **in place** with per-item pending state until the server confirms resolution. |
| `Snooze` | `two-way` | Yes (to B3) | `<imp-menu>` with identical presets on mobile and desktop (`1h`, `4h`, `Tomorrow 9 AM`, `1 week`). Writes `snoozed_until_ms`; moves card to B3 across all views with `Undo`. |

-   **Per-item overlays & rollback:** Key optimistic overlays by item ID and
    operation token — never lock or highlight sibling cards. On `4xx`, `5xx`,
    or `409`, drop the overlay, restore the card and any typed note/draft, and
    morph the toast to `warn` (`409`) or `danger` + `Retry`.
-   **Open the user's thread:** Clicking to inspect context opens the user's
    `discussion_thread_id` / `origin_thread_id` newest-first, never an internal
    worker coordination thread.

## 5. Clear Zero-State & All Queue States

Distinguish every empty or degraded condition cleanly (never render `loading`
and `error` together):

-   **Truly clear (`0` open, no filter):** Calm `<imp-state-card kind="empty">`
    confirming nothing needs judgment right now (e.g., *"All caught up"*),
    showing quiet counts if B2 (`Answered`) or B3 (`Snoozed`) still hold items
    and zero celebratory bloat or fake CTAs. Keep B2/B3 reachable below.
-   **Filter-empty (`0` match active filter):** `<imp-state-card kind="empty">`
    stating how many open items are hidden by the filter, with a single
    `Clear filters` `<imp-button>` in `data-slot="actions"`.
-   **Cold loading:** Height-matched `<imp-skeleton>` (default `120ms` delay)
    only when `!error && !hasLkg`. On warm reload, keep last-known-good (LKG)
    cards mounted — never flash `cards -> empty -> cards`.
-   **Error / offline:** Cold error uses `<imp-state-card kind="error">` with
    plain-English cause + `Retry`; warm error retains LKG cards under
    `<imp-callout tone="danger">`. Offline keeps LKG cards with `Data as of`,
    queues `two-way` actions as `(queued)`, and disables `one-way` options with
    an explicit offline reason (`E_OFFLINE_ONE_WAY`).
-   **Re-check on return:** Recompute empty vs. populated when switching tabs,
    returning from a detail view, or settling a status change.

## 6. Primary Primitives

-   `<imp-scroll>` (with `rowSwipe` from `clients/web/components/swipe_helpers.ts` for
    short/long 4-slot touch triage; always pair every swipe with a visible
    button/menu and keyboard equivalent)
-   `<imp-decision-card>`, `<imp-button>` (bind `imp-action`, not `click`
    alone), `<imp-confirm-gate>`, `<imp-menu>` (Snooze presets & overflow,
    `trigger="manual"` guard when opened imperatively)
-   `<imp-badge>` (read-only `door` / status pill, `20-24px`), `<imp-chip>`
    (evidence/filter), `<imp-section>` (B2/B3/L2), `<imp-state-card>`,
    `<imp-callout>`, `<imp-toast>` (`createWorkingToasts`), `<imp-sheet>`,
    `<imp-drawer>`, `<imp-split>`

## 7. Responsive Composition (Mobile-First, First-Class Foldable & Desktop)

-   **Mobile (`375×812`, `443×862 @2.44x`):** Full-width vertical card stack
    with `var(--imp-space-2)` to `var(--imp-space-3)` gaps, inline option tap
    (`>= 44×44px` coarse hit targets), 4-slot `rowSwipe`, and `<imp-sheet>` for
    deep thread/evidence inspection. Keep the last card clear of the bottom bar
    and floating composer via `var(--imp-reserve-bottom)`.
-   **Mobile keyboard-up (`443×511 @2.44x`):** When typing an `Ask a question`
    reply, `Other direction`, or optional note, keep the active question, input,
    and submit button reachable inside the single bounded scroller; never trap
    the submit button behind the soft keyboard.
-   **Unfolded foldable (`851×785 @2.44x`):** Queue list paired with a trailing
    `<imp-drawer>` for the selected origin thread or evidence diff — never a
    single stretched `851px`-wide text block. Keep card prose at
    `var(--imp-measure)` and place option metadata/door badge inline.
-   **Split-pane (`600px` `@container`):** Collapse to the single-column card
    layout via `@container (max-inline-size: 40rem)` while keeping fine-pointer
    desktop control sizing (`24-34px`).
-   **Desktop (`1440×900`) & tall desktop (`1680×1822`):** First-class
    `<imp-split>` list/detail: decision queue in a comfortable reading column
    paired with the docked origin thread (newest-first) and inline evidence
    preview on selection. Collapse the detail pane to `0px` (`inert`) when
    nothing is selected — never show an empty 35% *"Nothing selected"* pane.
    When unselected on wide screens, align the queue with a readable measure
    and structured side-by-side option comparison rows where options are short,
    instead of stretching single-line cards across `1440px`.

## 8. Failure Traps to Reject

-   Scraping `blocked_reason` into canned `Fix:` boilerplate or defaulting
    `options[0]` to primary.
-   Truncating option labels or replacing long labels with `"Accept default"`.
-   Putting `Fix:` above `Why:`, or printing raw UUIDs in the headline or body.
-   Optimistically hiding a card on non-resolving `Ping lead`, `Retry`, or
    `Ask a question`.
-   Different `Snooze` durations on mobile vs. desktop, or per-view-only hide.
-   Opening an internal worker thread instead of the user's origin thread.
