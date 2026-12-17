# Widget Reference: Forms, Theme-Matched `<select>` & Collapsible Trees

Controls inside live SSE-backed panes must survive background refreshes without
losing user input, render cleanly in both light and dark modes, and avoid visual
overlap on compact viewports.

## 1. Theme-Matched `<select>` Controls

Native `<select>` popups fall back to dark/OS-default backgrounds in Light mode
unless both the closed control and picker rules are configured cleanly:

-   **Use `createField({ kind: 'select', ... })` (`imp-field-select`)**:
    Inherits `var(--imp-surface-high)`, `border-radius: var(--imp-radius-sm)`,
    `min-height: 28px` to `32px` (`44px` on coarse/mobile), and
    `padding-right >= 24px` for the chevron so labels never collide with the
    arrow.
-   **Separate `appearance: base-select` vs fallback**:
    -   Inside `@supports not (appearance: base-select)`: set `appearance: none`
        plus `background-image: var(--select-chev)`,
        `background-repeat: no-repeat`, `background-position: right 8px center`.
    -   Style `select option` with `var(--surface)` / `var(--fg)` and keep
        `color-scheme: light` vs `dark` aligned with `html[data-theme]`.
-   **Never crush `<select>` width**: Always give toolbars `min-width: 0` and
    sensible `min-width` floors on `<select>` so narrow panes do not collapse
    labels to 1 character.

## 2. Native Controls & Interactive Hierarchy

-   **Native HTML first**: Use `<button type="button">` for actions,
    `<label for>` for fields, `<details>` / `<summary>` for progressive
    disclosure, and `<imp-popup>` (`role="dialog"`, `aria-modal="true"`) for
    modal forms.
-   **No nested interactives**: When a list/tree row is clickable and also has
    trailing buttons/selects/tags, use `<imp-row>` (`createItemRow`:
    `<button class="imp-row-trigger">` with `::after` overlay + `z-index: 1` on
    `.imp-row-control` siblings).

## 3. Recursive Collapsible Trees with Search Auto-Expand

When rendering hierarchical config, file, or schema trees (modeled on
`ui/assets/settings_widget.ts`):

-   **Separate user collapse state from search state**:
    -   Maintain `expandedNodes: Set<string>` for normal browsing.
    -   Maintain `searchExpandOverrides: Map<string, boolean>` while a search
        query is active so matching branches auto-expand immediately without
        destroying the user's baseline collapse preferences once search clears.
-   **Accessible disclosure state**: Toggle `data-collapsed="0" | "1"` on the
    section card, `aria-expanded="true" | "false"` on the toggle `<button>`, and
    `bodyEl.hidden = !expanded`.
-   **Subtree & global controls**: Provide `Expand All` / `Collapse All` in the
    toolbar and per-branch `Expand Subtree` / `Collapse Subtree` actions (hidden
    for leaf nodes), plus a clear `"No matches"` `<imp-state-card>` with a
    `Clear search` CTA when filtering yields zero hits.

## 4. `preserveDom` & Zero Overlapping Floating Pills

-   **Guard live forms against SSE clobbering**: Set `preserveDom: true` in
    `registerWidget` (and `body.dataset.preserveDom = pane.kind`). During
    updates, diff-patch non-focused status/banners without recreating `<input>`,
    `<textarea>`, or `<select>` nodes that hold focus or dirty edits.
-   **Reserve clearance for docks & FABs**: Never float pills, jump-to-bottom
    buttons, or pull-to-refresh indicators directly over history banners,
    timestamps, or form inputs. Reserve explicit container padding
    (`padding-top: 40px` while PTR is active; `--imp-bottom-clearance` /
    `--imp-fab-clearance` at the bottom of scrollable panes).
