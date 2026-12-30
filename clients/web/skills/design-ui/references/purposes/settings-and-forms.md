# Purpose Blueprint: Settings, Forms & Onboarding

Use this blueprint for settings panels, schema-driven configuration editors,
onboarding wizards, CRUD forms, and provider/workspace setup flows.

-   **5-second question:** *"What is currently configured or modified, and how
    do I change it safely?"*
-   **Primary action:** Change one setting or complete the current form step
    with `<= 1` primary CTA per card, step, or form.
-   **Core invariant:** Instant cached paint, collapsed-by-default hierarchy,
    honest `Modified (N)` parity, container-first reflow, zero raw `<select>`,
    and zero unconfirmed destructive mutations.

## 1. Canonical Band Anatomy (Top to Bottom)

| Band | Contents | Rules |
| --- | --- | --- |
| **B0 — Header** | Single-row title + `Modified (N)` filter + `<= 1` `<imp-filter-box>` + middle-truncated LTR config path + `View raw` | Fits on 1 row at `>= 40rem`. `Modified (N)` is computed from the **exact** visible-section filter (never count hidden/stripped sections). |
| **B1 — Conditional notice** | Pending-restart or unsaved-conflict `<imp-callout>` | Hidden when nominal. Deduplicate copy (never repeat the same restart warning in every row); place the single CTA in `data-slot="actions"` at inline-end. Use valid callout tones: `info`, `success`, `warning`, `danger`. |
| **B2 — Sticky L1 groups** | Hierarchically **collapsed-by-default** `<imp-section sticky lazy>` groups | Order by operational urgency: Versions/Updates first, then core settings and providers, then tail sections (such as Spaces and Config Notices) last. Collapsed sections are non-sticky. |
| **B3 — Controls inside group** | `minmax(0, 1fr) auto` boolean rows, CSS `subgrid` key/value maps, labeled `<imp-field>` controls | Keep descriptions `<= 2` lines (full text in disclosure or `title`). Full-width inputs on narrow containers (`@container (max-inline-size: 40rem)`). |

### Performance & Cognitive-Load Budgets

-   **Instant cached paint:** Split lightweight persisted values from heavy
    lazy schemas so settings render immediately on open. Mount heavy section
    bodies via `<imp-section lazy>` (`renderBody`).
-   **`+0 B` cold root CSS:** Load specialized settings/detail stylesheets
    lazily via `adoptedStyleSheets` wrapped in `@layer widgets` (never bloat
    the initial shell bundle, and never borrow unrelated component CSS
    wrappers).
-   **`<= 1` primary CTA per card, step, dialog, or form:** Use
    `variant="primary"` strictly for the single forward/commit action;
    secondary actions (`Reset`, `Test connection`, `View raw`) use
    `secondary`, `outline`, or `ghost`.
-   **Prefer minimal creation flows:** Before building a 15-field manual
    creation form, check whether a minimal prompt or 2–3 required fields with
    sensible defaults (and optional fields in a collapsed `Advanced`
    `<imp-section>`) solves the job better.

## 2. Control Selection (Strictly No Raw `<select>`)

Always compose `<imp-*>` form primitives — never emit raw OS `<select>`,
`<dialog>`, unstyled `<input>`, or raw underlined `<button>` elements:

| Input Need | Canonical Primitive | Key Rule |
| --- | --- | --- |
| Immediate on/off setting | `<imp-switch>` | Use inside `minmax(0, 1fr) auto` row; applies at `0 ms` with rollback on error. |
| Multi-select / form-submitted boolean | `<imp-checkbox>` | Supports `indeterminate` for parent groups; reserve `<imp-switch>` for live toggles. |
| `2-4` mutually exclusive short modes | `<imp-tabs variant="pill">` | All options visible at once without opening a popup. |
| `5..~100` discrete options | `<imp-select>` | **Never** raw `<select>`. Pass `options` via JS prop; pair with `<imp-field>`. |
| Large / unbounded option sets (`> 100`) | `<imp-filter-box>` + virtualized `<imp-list>` | Never dump thousands of options into `<imp-select>` (prevents DOM freeze). |
| Single-line text, number, URL, secret | `<imp-input>` | Set exact `type`, `inputmode`, `autocomplete`, `spellcheck`, `enterkeyhint`, and `clearable` where helpful. Never block paste on secret/token fields. |
| Multi-line prose, prompt, list | `<imp-textarea>` | Use `auto-resize` + bounded `max-rows`; honor `composing` (IME safety). |
| Label, hint, required, inline error | `<imp-field>` | Connects label, `hint`, and `error` accessibly; put inline row actions in `data-slot="actions"`. |
| Multi-field transactional form | `<imp-form>` | Tracks `dirty`, `busy`, `errors`, `validate-on` (`blur \| change \| submit`), and `data-slot="footer"`. |

## 3. Instant Validation, Clear Defaults & Placeholders

-   **Validate at the right moment:** Default `<imp-form>` to
    `validate-on="blur"` (never scold a user mid-first-keystroke), then clear
    an active error immediately on `change`/`input` as soon as the value
    becomes valid. On invalid submit, focus the first invalid field and keep
    every entered value intact.
-   **Never truncate errors or placeholders:** Validation messages wrap in full
    inside `<imp-field error="...">` and state *how to fix* the value (e.g.,
    *"Enter a whole number between 1 and 60"*, not *"Invalid input"*). Author
    short placeholders that never clip at `375px` or `600px` (e.g.,
    `New secret…`, `Paste redirect URL…`). Never use a placeholder as the only
    label.
-   **Clear defaults & modified state:** Show the effective default value
    plainly (in `hint` or as a quiet `Default: …` cue), mark overridden fields
    with a subtle `Modified` `<imp-badge>` (never a `3px` one-sided accent bar
    on a rounded card!), and provide a 1-tap `Reset to default` (`two-way`,
    with `Undo` toast).
-   **Secrets & paths:** Never echo existing secret values in plaintext or put
    secrets in URLs/logs; show a configured/unconfigured state badge plus
    `Replace` / `Clear`. Middle-truncate file/config paths so the trailing
    filename stays visible, isolate with
    `direction: ltr; unicode-bidi: isolate`, and expose the full path in
    `title` plus a copy `<imp-button copy>`.
-   **Unspaced dotted keys:** Apply `overflow-wrap: anywhere;
    min-inline-size: 0` to dotted config keys, hashes, and error tokens inside
    notices and dialogs so `375px` never overflows horizontally.
-   **Alignment with CSS `subgrid`:** Align populated key/value map rows and
    their trailing "add entry" inputs on one shared CSS `subgrid` so edges line
    up within `<= 1px`.
-   **Non-lossy drafts & unsaved guard:** Preserve typed input on `4xx`/`5xx`/
    `409` (show `<imp-callout tone="danger">` with `Retry`). Warn before
    discarding a `dirty` multi-field form on close or navigation; never wipe a
    focused input during a background SSE refresh.

## 4. Safe Destructive & `one-way` Actions

-   **Separate reversible from irreversible:**
    -   `two-way` edits (toggles, renaming, resetting a field) apply at `0 ms`
        with `createWorkingToasts` and `Undo` — no nagging confirmation modal.
    -   `one-way` actions (deleting a workspace/view, revoking a device or API
        key, wiping data, pushing an external migration) **must** gate behind
        `<imp-confirm-gate reversibility="one-way">` (`variant="modal"` or
        `variant="inline"`).
-   **Honest confirmation details:** Show the **full untruncated** target name
    or URL (sanitized with `escapeApprovalText` from `clients/web/core/format.ts`), the
    concrete impact/blast radius (e.g., dependent instances affected), and a
    specific verb on `confirm-label` (`Revoke key`, `Delete workspace` — never
    `OK` or `Confirm`). Use `require-match` for high-blast irreversible
    deletes, and `guard-ms` to prevent accidental double-tap confirmation.
-   **Zero nested/duplicate modals:** Never open a second confirm dialog on top
    of an already-open delete dialog. Keep `variant="danger"` on the
    destructive trigger, never as a default primary button.
-   **Fail closed offline:** Disable `one-way` actions when offline with an
    explicit reason (`E_OFFLINE_ONE_WAY`). Queue `two-way` edits only if
    backed by the outbox; otherwise fail fast with a `warn` toast (no
    flash-away).

## 5. Sticky Headers & Zero-Overlap Discipline

Settings views frequently nest L1 and L2 sticky `<imp-section>` headers with
lazy-mounted bodies:

-   Use `attachStickySections` (`clients/web/components/section.ts`) and re-measure on
    `ResizeObserver`, `matchMedia` (coarse-pointer flips), and async/lazy
    section mount so L1 and L2 headers never overlap.
-   Paint sticky headers with an opaque surface token (`--imp-surface-1` /
    `--imp-surface-2`) and seal fractional-DPR (`2.44x`) subpixel seams with
    `box-shadow: 0 -2px 0 var(--imp-surface-2)` (reset to `none` under
    `@media (forced-colors: active)`).
-   Use `overflow-x: clip` only on non-scrolling sticky wrappers (never paired
    with `overflow-y: auto`). Match `scroll-padding-block-start` to total
    stuck height so focused fields never tuck behind a sticky header.
-   Keep cards and status rows flat with uniform subtle borders + `<imp-badge
    dot>` — **never** `2-4px` one-sided `border-inline-start` accent bars on
    rounded boxes.

## 6. Responsive Composition (Mobile-First, First-Class Foldable & Desktop)

-   **Mobile (`375×812`, `443×862 @2.44x`):** Single-column stacked fields,
    full-width inputs, `minmax(0, 1fr) auto` boolean rows (`<= 48px` coarse
    row height, `>= 44×44px` hit targets), `0px` horizontal scroll. Keep
    labels and adjacent buttons from colliding with `min-inline-size: 0` and
    `max-inline-size: 100%`.
-   **Mobile keyboard-up (`443×511 @2.44x`):** Keep the form inside one bounded
    scroller (`min-block-size: 0; overflow-y: auto`) so the focused input, its
    validation message, and the submit/save button remain reachable above the
    soft keyboard.
-   **Unfolded foldable (`851×785 @2.44x`):** Two-column horizontal field rows
    (label + description on start, bounded control on end) and single-row B0
    header, with coarse-pointer `>= 44×44px` hit sizing preserved. Decouple
    `@media (any-pointer: coarse)` hit sizing from narrow stacking!
-   **Split-pane (`600px` `@container`):** Drive narrow stacking strictly via
    `@container (max-inline-size: 40rem)` (not viewport `@media` alone) so a
    settings pane docked inside `1440×900` stacks inputs cleanly while keeping
    fine-pointer `24-34px` control heights.
-   **Desktop (`1440×900`) & tall desktop (`1680×1822`):** First-class
    structured layout: optional compact section-jump rail beside a readable,
    measure-bounded settings column (or crisp 2-column label/control grid with
    `subgrid`-aligned key/value maps and bounded input widths — never
    `1200px`-wide text inputs for a 6-character port or toggle). Keep
    onboarding steps centered at a calm readable width with `<= 1` primary CTA.

## 7. Primary Primitives

`<imp-section>` (`sticky`, `lazy`, `attachStickySections`), `<imp-form>`,
`<imp-field>`, `<imp-input>`, `<imp-textarea>`, `<imp-select>`, `<imp-switch>`,
`<imp-checkbox>`, `<imp-tabs>`, `<imp-chip>`, `<imp-badge>`, `<imp-callout>`,
`<imp-confirm-gate>`, `<imp-dialog>`, `<imp-button>`, `<imp-code-block>`
(`View raw`), `<imp-meter>` (guard `max <= min` with `tone="neutral"`),
`<imp-toast>`.

## 8. Failure Traps to Reject

-   Raw `<select>`, raw `<dialog>`, or raw underlined `<button>`.
-   Sticky L1/L2 overlap after lazy mount/resize, or `1px` seam at
    `dpr: 2.44`.
-   `Modified (N)` disagreeing with the visible filtered sections.
-   `2-4px` one-sided left accent bars on rounded cards.
-   Clipped secret/URL placeholders or unspaced dotted-token overflow at
    `375px`.
-   Borrowing unrelated CSS wrappers or coupling coarse-pointer sizing to
    narrow-width stacking.
-   Painting `0 B` capacity as `danger` on `<imp-meter>`, or leaving
    `"Loading…"` visible during an error.
