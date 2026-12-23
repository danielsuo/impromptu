# Widget Reference: Forms, Theme-Matched `<imp-select>` & Collapsible Trees

Controls inside live SSE-backed panes must survive background refreshes without
losing user input, render cleanly in both light and dark modes, and avoid visual
overlap on compact viewports.

## 1. Theme-Matched `<imp-select>` Controls

Raw native `<select>`/`<option>`/`<optgroup>` elements open OS-themed pickers
and are rejected in `ui/components/` and `plugins/*/ui/` by
`verifiers/doctor.sh` (`#10d`, `token-and-primitive-purity`):

-   **Always use `<imp-select>` (`@imp/components/select`)**: Set `options`
    (flat or grouped `SelectEntry[]`), `value`, `size` (`'sm' | 'md' | 'lg'`),
    `placeholder`, `disabled`, and `aria-label` (or wrap in `<imp-field>`), and
    listen to `imp-change`. Both the trigger and Top-Layer `popover="manual"`
    listbox render with `--imp-*` tokens, `>= 44px` coarse-pointer targets,
    viewport/safe-area clamping, and full keyboard/typeahead navigation.
-   **Keep open menus alive across SSE**: Reuse persistent `<imp-select>` hosts
    or defer container re-renders while `imp-select[open]` is present (flushing
    on `imp-open-change`). Do not wrap `<imp-select>` inside an implicit
    `<label>` element; pair with `<imp-field>` or an explicit label.
-   **Never crush `<imp-select>` width**: Give toolbars `min-inline-size: 0`
    and `max-inline-size: 100%` so narrow panes truncate long labels cleanly
    without overflowing.

## 2. Native Controls & Interactive Hierarchy

-   **Native HTML first**: Use `<button type="button">` for actions,
    `<label for>` for fields, `<details>` / `<summary>` for progressive
    disclosure, and `<imp-dialog>` (`role="dialog"`, `aria-modal="true"`) for
    modal forms.
-   **No nested interactives**: When a list/tree row is clickable and also has
    trailing buttons/selects/tags, use `<imp-row>` (`createItemRow`:
    `<button class="imp-row-trigger">` with `::after` overlay + `z-index: 1` on
    `.imp-row-control` siblings).

## 3. Recursive Collapsible Trees with Search Auto-Expand

When rendering hierarchical config or schema trees (modeled on
`plugins/workbench/ui/settings.ts`):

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
