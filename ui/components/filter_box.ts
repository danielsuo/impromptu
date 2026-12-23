// <imp-filter-box> — Reusable expandable filter input with toggleable shortcut chips & two-stage Escape.

import type { DrivableSpec, JsonObject } from '../core/drivable';
import { announce } from '../core/focus';
import type { InputModality } from '../core/press';
import { batch, signal, untrack } from '../core/reactive';
import { type ButtonActionDetail, type ImpButton, defineButton } from './button';
import { type ImpChip, defineChip } from './chip';
import { ImpElement, type PropSpec, controlLabel, defineComponent, moveChild } from './element';
import { type IconName, type ImpIcon, defineIcon } from './icon';
import { type ImpInput, type InputSize, type InputValueDetail, defineInput } from './input';

export const IMP_FILTER_BOX_TAG = 'imp-filter-box' as const;

export interface FilterBoxShortcut {
  readonly id: string;
  readonly label: string;
  readonly icon?: IconName;
  readonly active: boolean;
  readonly count?: number;
  readonly disabled?: boolean;
}

export type FilterBoxClearReason = 'button' | 'escape' | 'command';
export type FilterBoxCloseReason = 'escape' | 'toggle' | 'shortcut' | 'clear' | 'command';
export type FilterBoxEscapeAction = 'clear' | 'close' | 'noop';

export interface FilterBoxQueryDetail {
  readonly value: string;
  readonly active: boolean;
}

export interface FilterBoxToggleDetail {
  readonly id: string;
  readonly active: boolean;
  readonly activeShortcuts: readonly string[];
  readonly hasActive: boolean;
  readonly modality?: InputModality;
}

export interface FilterBoxClearDetail {
  readonly value: '';
  readonly clearedQuery: boolean;
  readonly clearedShortcuts: readonly string[];
  readonly reason: FilterBoxClearReason;
  readonly modality?: InputModality;
}

export interface FilterBoxChangeDetail {
  readonly value: string;
  readonly activeShortcuts: readonly string[];
  readonly active: boolean;
}

export interface FilterBoxCloseDetail {
  readonly reason: FilterBoxCloseReason;
}

interface MountedShortcut {
  readonly chip: ImpChip;
  readonly icon: ImpIcon;
  readonly label: HTMLSpanElement;
  readonly count: HTMLSpanElement;
}

const EMPTY_SHORTCUTS: readonly FilterBoxShortcut[] = Object.freeze([]);

const isComposingKey = (ev: KeyboardEvent, active: boolean): boolean =>
  active || ev.isComposing || ev.keyCode === 229 || ev.key === 'Process' || ev.key === 'Dead';

/** Returns true when a query string or any shortcut toggle is actively filtering. */
export function isFilterBoxActive(
  value: string,
  shortcuts: readonly Pick<FilterBoxShortcut, 'active'>[] = EMPTY_SHORTCUTS,
): boolean {
  return value.trim().length > 0 || shortcuts.some((s) => s.active);
}

/** Resolves two-stage Escape behavior: clear active query/shortcuts first, then collapse when open. */
export function resolveFilterBoxEscape(
  value: string,
  shortcuts: readonly Pick<FilterBoxShortcut, 'active'>[],
  open: boolean,
): FilterBoxEscapeAction {
  if (value.length > 0 || shortcuts.some((s) => s.active)) return 'clear';
  return open ? 'close' : 'noop';
}

function normalizeShortcuts(list: readonly FilterBoxShortcut[]): readonly FilterBoxShortcut[] {
  if (!Array.isArray(list) || list.length === 0) return EMPTY_SHORTCUTS;
  const out: FilterBoxShortcut[] = [];
  const seen = new Set<string>();
  for (const item of list) {
    const id = typeof item?.id === 'string' ? item.id.trim() : '';
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const count = typeof item.count === 'number' && Number.isFinite(item.count) && item.count >= 0
      ? Math.floor(item.count)
      : undefined;
    out.push(Object.freeze({
      id,
      label: String(item.label ?? id),
      ...(item.icon ? { icon: item.icon } : {}),
      active: Boolean(item.active),
      ...(count !== undefined ? { count } : {}),
      ...(item.disabled ? { disabled: true } : {}),
    }));
  }
  return out.length > 0 ? Object.freeze(out) : EMPTY_SHORTCUTS;
}

function sameShortcuts(a: readonly FilterBoxShortcut[], b: readonly FilterBoxShortcut[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!, y = b[i]!;
    if (x.id !== y.id || x.label !== y.label || x.icon !== y.icon
        || x.active !== y.active || x.count !== y.count || Boolean(x.disabled) !== Boolean(y.disabled)) {
      return false;
    }
  }
  return true;
}

export class ImpFilterBox extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    value: { kind: 'string', default: '', reflect: false },
    placeholder: { kind: 'string', default: '' },
    open: { kind: 'boolean', default: false },
    size: { kind: 'string', default: 'sm', values: ['sm', 'md', 'lg'] },
    disabled: { kind: 'boolean', default: false },
  });
  static readonly observedAttributes: readonly string[] = ['aria-label', 'aria-labelledby'];

  declare value: string;
  declare placeholder: string;
  declare open: boolean;
  declare size: InputSize;
  declare disabled: boolean;

  readonly #shortcuts = signal<readonly FilterBoxShortcut[]>(EMPTY_SHORTCUTS);
  readonly #observed = signal(false);
  #observerCount = 0;
  readonly #mounted = new Map<string, MountedShortcut>();
  #row: HTMLDivElement | null = null;
  #input: ImpInput | null = null;
  #shortcutsEl: HTMLDivElement | null = null;
  #clearAllBtn: ImpButton | null = null;
  #trigger: HTMLElement | null = null;
  #syncingChips = false;
  #dismissRestoreFocus = false;

  get shortcuts(): readonly FilterBoxShortcut[] { return this.#shortcuts.value; }
  set shortcuts(next: readonly FilterBoxShortcut[]) {
    const norm = normalizeShortcuts(next);
    if (sameShortcuts(this.#shortcuts.peek(), norm)) return;
    this.#shortcuts.value = norm;
    this.bumpEpoch();
  }

  get active(): boolean {
    return isFilterBoxActive(this.value, this.#shortcuts.value);
  }

  get activeShortcuts(): readonly string[] {
    return this.#shortcuts.value.filter((s) => s.active).map((s) => s.id);
  }

  /** True while an external host (e.g. a search overlay) is displaying this box's filter state. */
  get observed(): boolean {
    return this.#observed.value;
  }

  /** Marks this box's filter state as externally visible until released or `sig` aborts. */
  observe(sig?: AbortSignal): () => void {
    if (sig?.aborted) return () => {};
    let active = true;
    const release = (): void => {
      if (!active) return;
      active = false;
      sig?.removeEventListener('abort', release);
      this.#observerCount = Math.max(0, this.#observerCount - 1);
      if (this.#observerCount === 0) this.#observed.value = false;
    };
    this.#observerCount += 1;
    if (this.#observerCount === 1) this.#observed.value = true;
    sig?.addEventListener('abort', release, { once: true });
    return release;
  }

  get inputElement(): HTMLInputElement | null {
    return this.#input?.inputElement ?? null;
  }

  get triggerElement(): HTMLElement | null { return this.#trigger; }
  set triggerElement(el: HTMLElement | null) { this.#trigger = el; }

  override attributeChangedCallback(attr: string, oldVal: string | null, newVal: string | null): void {
    super.attributeChangedCallback(attr, oldVal, newVal);
    if (this.#input && (attr === 'aria-label' || attr === 'aria-labelledby')) {
      this.#syncInputLabel();
    }
  }

  #syncInputLabel(): void {
    const inp = this.#input;
    if (!inp) return;
    const by = this.getAttribute('aria-labelledby');
    const lbl = this.getAttribute('aria-label');
    if (by !== null) inp.setAttribute('aria-labelledby', by);
    else inp.removeAttribute('aria-labelledby');
    if (lbl !== null) inp.setAttribute('aria-label', lbl);
    else if (by === null) inp.setAttribute('aria-label', 'Filter');
    else inp.removeAttribute('aria-label');
  }

  #buildDom(): void {
    defineInput(); defineChip(); defineButton(); defineIcon();
    const doc = this.ownerDocument;
    if (!this.hasAttribute('role')) this.setAttribute('role', 'search');

    if (!this.#row) {
      const row = doc.createElement('div');
      row.setAttribute('data-part', 'row');
      const inp = doc.createElement('imp-input') as ImpInput;
      inp.setAttribute('data-part', 'input');
      inp.type = 'search';
      inp.clearable = true;
      row.appendChild(inp);
      this.#row = row;
      this.#input = inp;
    }
    if (!this.#shortcutsEl) {
      const group = doc.createElement('div');
      group.setAttribute('data-part', 'shortcuts');
      group.setAttribute('role', 'group');
      group.setAttribute('aria-label', 'Filter shortcuts');
      group.hidden = true;
      const clr = doc.createElement('imp-button') as ImpButton;
      clr.setAttribute('data-part', 'clear-all');
      clr.type = 'button';
      clr.variant = 'ghost';
      clr.size = 'sm';
      clr.setAttribute('aria-label', 'Clear all filters');
      clr.textContent = 'Clear';
      clr.hidden = true;
      group.appendChild(clr);
      this.#shortcutsEl = group;
      this.#clearAllBtn = clr;
    }
    if (this.#row.parentElement !== this) this.appendChild(this.#row);
    if (this.#shortcutsEl.parentElement !== this) this.appendChild(this.#shortcutsEl);
    this.#syncInputLabel();
  }

  #syncShortcuts(list: readonly FilterBoxShortcut[], size: InputSize, disabled: boolean): void {
    const group = this.#shortcutsEl;
    const clr = this.#clearAllBtn;
    if (!group || !clr) return;
    const doc = this.ownerDocument;
    this.#syncingChips = true;
    try {
      const keep = new Set<string>();
      let hasActiveShortcut = false;
      for (const s of list) {
        keep.add(s.id);
        if (s.active) hasActiveShortcut = true;
        let entry = this.#mounted.get(s.id);
        if (!entry) {
          const chip = doc.createElement('imp-chip') as ImpChip;
          chip.setAttribute('data-part', 'shortcut');
          chip.dataset['shortcutId'] = s.id;
          chip.value = s.id;
          const icon = doc.createElement('imp-icon') as ImpIcon;
          icon.size = 'sm';
          icon.setAttribute('aria-hidden', 'true');
          icon.hidden = true;
          const label = doc.createElement('span');
          label.setAttribute('data-part', 'shortcut-label');
          const count = doc.createElement('span');
          count.setAttribute('data-part', 'shortcut-count');
          count.hidden = true;
          chip.append(icon, label, count);
          entry = { chip, icon, label, count };
          this.#mounted.set(s.id, entry);
        }
        const { chip, icon, label, count } = entry;
        if (chip.size !== size) chip.size = size;
        const wantDisabled = disabled || Boolean(s.disabled);
        if (chip.disabled !== wantDisabled) chip.disabled = wantDisabled;
        if (chip.selected !== s.active) chip.selected = s.active;
        if (s.icon) {
          if (icon.name !== s.icon) icon.name = s.icon;
          if (icon.hidden) icon.hidden = false;
        } else if (!icon.hidden) {
          icon.hidden = true;
        }
        if (label.textContent !== s.label) label.textContent = s.label;
        const countText = s.count !== undefined ? String(s.count) : '';
        if (count.textContent !== countText) count.textContent = countText;
        const hideCount = countText === '';
        if (count.hidden !== hideCount) count.hidden = hideCount;
        const ariaLabel = countText ? `${s.label} (${countText})` : s.label;
        if (chip.getAttribute('aria-label') !== ariaLabel) chip.setAttribute('aria-label', ariaLabel);
      }
      for (const [id, entry] of this.#mounted) {
        if (!keep.has(id)) {
          entry.chip.remove();
          this.#mounted.delete(id);
        }
      }
      // Preserve existing chip DOM nodes & focus; only insert or move when order differs.
      let before: Node = clr;
      for (let i = list.length - 1; i >= 0; i--) {
        const chip = this.#mounted.get(list[i]!.id)!.chip;
        if (chip.parentNode !== group) {
          group.insertBefore(chip, before);
        } else if (chip.nextSibling !== before) {
          moveChild(group, chip, before);
        }
        before = chip;
      }
      if (clr.size !== size) clr.size = size;
      clr.disabled = disabled;
      clr.hidden = !hasActiveShortcut;
      group.hidden = list.length === 0;
    } finally {
      this.#syncingChips = false;
    }
  }

  #emitChange(): void {
    const activeShortcuts = this.#shortcuts.peek().filter((s) => s.active).map((s) => s.id);
    this.emit<FilterBoxChangeDetail>('imp-change', {
      value: this.value,
      activeShortcuts,
      active: this.value.trim().length > 0 || activeShortcuts.length > 0,
    });
  }

  protected override setup(sig: AbortSignal): void {
    const bag = this as unknown as Record<string, unknown>;
    if (Object.prototype.hasOwnProperty.call(this, 'shortcuts')) {
      const init = bag['shortcuts'];
      delete bag['shortcuts'];
      if (Array.isArray(init)) this.shortcuts = init as readonly FilterBoxShortcut[];
    }
    this.#buildDom();
    const inp = this.#input!;
    const group = this.#shortcutsEl!;
    const clr = this.#clearAllBtn!;

    this.effect(() => {
      const val = this.value;
      const ph = this.placeholder;
      const sz = this.size;
      const dis = this.disabled;
      const isOpen = this.open;
      const list = this.#shortcuts.value;
      // Read/write child ImpElement props untracked so inner edits (e.g. typing into <imp-input>)
      // do not re-trigger this effect and overwrite the child before `imp-input` fires.
      untrack(() => {
        if (inp.placeholder !== ph) inp.placeholder = ph;
        if (inp.size !== sz) inp.size = sz;
        if (inp.disabled !== dis) inp.disabled = dis;
        if (inp.value !== val) inp.value = val;
        this.#syncShortcuts(list, sz, dis);
        this.dataset['active'] = isFilterBoxActive(val, list) ? 'true' : 'false';
        this.hidden = !isOpen;
      });
    });

    inp.addEventListener('imp-input', (ev) => {
      ev.stopPropagation();
      const d = (ev as CustomEvent<InputValueDetail>).detail;
      const next = typeof d?.value === 'string' ? d.value : inp.value;
      this.value = next;
      this.emit<FilterBoxQueryDetail>('imp-input', {
        value: next,
        active: isFilterBoxActive(next, this.#shortcuts.peek()),
      });
    }, { signal: sig });

    inp.addEventListener('imp-change', (ev) => {
      ev.stopPropagation();
      const d = (ev as CustomEvent<InputValueDetail>).detail;
      const next = typeof d?.value === 'string' ? d.value : inp.value;
      if (this.value !== next) this.value = next;
      this.#emitChange();
    }, { signal: sig });

    group.addEventListener('imp-change', (ev) => {
      ev.stopPropagation();
      if (this.#syncingChips || this.disabled) return;
      const target = ev.target as HTMLElement | null;
      const chip = target?.closest?.('[data-part="shortcut"]') as HTMLElement | null;
      const id = chip?.dataset['shortcutId'] ?? '';
      if (!id) return;
      const d = (ev as CustomEvent<{ readonly selected?: boolean; readonly modality?: InputModality }>).detail;
      this.#toggleShortcut(id, typeof d?.selected === 'boolean' ? d.selected : undefined, d?.modality);
    }, { signal: sig });

    clr.addEventListener('imp-action', (ev) => {
      ev.stopPropagation();
      if (this.disabled) return;
      const d = (ev as CustomEvent<ButtonActionDetail>).detail;
      if (this.#clear('button', d?.modality) && this.open) this.focus({ preventScroll: true });
    }, { signal: sig });
    clr.addEventListener('click', (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
    }, { signal: sig });

    // Capture Escape before inner <imp-input> stops propagation so first Escape clears both
    // active query and shortcut toggles together, and second Escape collapses to the trigger.
    this.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key !== 'Escape' || ev.defaultPrevented || this.disabled) return;
      if (ev.metaKey || ev.ctrlKey || ev.altKey || ev.shiftKey) return;
      if (isComposingKey(ev, Boolean(inp.composing))) return;
      const action = resolveFilterBoxEscape(this.value, this.#shortcuts.peek(), this.open);
      if (action === 'clear') {
        ev.preventDefault();
        ev.stopPropagation();
        const wasOnClear = Boolean(clr.contains(this.ownerDocument.activeElement));
        if (!this.open) this.open = true;
        this.clear('escape');
        if (wasOnClear) this.focus({ preventScroll: true });
      } else if (action === 'close' && this.close('escape')) {
        ev.preventDefault();
        ev.stopPropagation();
      }
    }, { capture: true, signal: sig });
  }

  toggleShortcut(id: string, force?: boolean): boolean {
    return this.#toggleShortcut(id, force);
  }

  #toggleShortcut(id: string, force?: boolean, modality?: InputModality): boolean {
    if (this.disabled) return false;
    const cur = this.#shortcuts.peek();
    const idx = cur.findIndex((s) => s.id === id);
    if (idx < 0 || cur[idx]!.disabled) return false;
    const prev = cur[idx]!;
    const nextActive = force ?? !prev.active;
    if (nextActive === prev.active) return nextActive;
    const next = Object.freeze(cur.map((s, i) => (i === idx ? Object.freeze({ ...s, active: nextActive }) : s)));
    const activeShortcuts = next.filter((s) => s.active).map((s) => s.id);
    const prevRestore = this.#dismissRestoreFocus;
    this.#dismissRestoreFocus = modality === 'keyboard' || modality === 'virtual';
    try {
      // Batch state update, disclosure close, and host listeners into one flush so effects
      // never observe a stale pre-toggle active state or overwrite the toggled chip.
      batch(() => {
        this.#shortcuts.value = next;
        this.bumpEpoch();
        this.emit<FilterBoxToggleDetail>('imp-toggle', {
          id,
          active: nextActive,
          activeShortcuts,
          hasActive: this.value.trim().length > 0 || activeShortcuts.length > 0,
          ...(modality ? { modality } : {}),
        });
        this.#emitChange();
      });
    } finally {
      this.#dismissRestoreFocus = prevRestore;
    }
    return nextActive;
  }

  /** Updates the query text and emits `imp-input` + `imp-change` while preserving active shortcuts. */
  setQuery(next: string): boolean {
    if (this.disabled) return false;
    const v = typeof next === 'string' ? next : String(next ?? '');
    if (this.value === v) return false;
    this.value = v;
    if (this.#input && this.#input.value !== v) this.#input.value = v;
    this.bumpEpoch();
    this.emit<FilterBoxQueryDetail>('imp-input', {
      value: v,
      active: isFilterBoxActive(v, this.#shortcuts.peek()),
    });
    this.#emitChange();
    return true;
  }

  clear(reason: FilterBoxClearReason = 'command'): boolean {
    return this.#clear(reason);
  }

  #clear(reason: FilterBoxClearReason, modality?: InputModality): boolean {
    if (this.disabled) return false;
    const prevVal = this.value;
    const cur = this.#shortcuts.peek();
    const clearedShortcuts = cur.filter((s) => s.active).map((s) => s.id);
    const clearedQuery = prevVal.length > 0;
    if (!clearedQuery && clearedShortcuts.length === 0) return false;
    const prevRestore = this.#dismissRestoreFocus;
    this.#dismissRestoreFocus = modality === 'keyboard' || modality === 'virtual';
    try {
      batch(() => {
        if (clearedQuery) {
          this.value = '';
          if (this.#input && this.#input.value !== '') this.#input.value = '';
        }
        if (clearedShortcuts.length > 0) {
          this.#shortcuts.value = Object.freeze(cur.map((s) => (s.active ? Object.freeze({ ...s, active: false }) : s)));
        }
        this.bumpEpoch();
        announce('Filters cleared', 'polite', this.ownerDocument);
        this.emit<FilterBoxClearDetail>('imp-clear', {
          value: '',
          clearedQuery,
          clearedShortcuts,
          reason,
          ...(modality ? { modality } : {}),
        });
        this.#emitChange();
      });
    } finally {
      this.#dismissRestoreFocus = prevRestore;
    }
    return true;
  }

  close(reason: FilterBoxCloseReason = 'command'): boolean {
    if (!this.open) return false;
    const ev = this.emit<FilterBoxCloseDetail>('imp-close', { reason }, { cancelable: true });
    if (ev.defaultPrevented) return false;
    const dismissByControl = reason === 'shortcut' || reason === 'clear';
    if (reason === 'escape' || (dismissByControl && this.#dismissRestoreFocus)) {
      this.#trigger?.focus({ preventScroll: true });
    }
    if (dismissByControl) {
      // Release focus before hiding so mobile virtual keyboards dismiss cleanly on touch taps.
      const ae = this.ownerDocument?.activeElement as HTMLElement | null;
      if (ae && this.contains(ae)) ae.blur();
    }
    this.open = false;
    this.hidden = true;
    return true;
  }

  toggle(force?: boolean, opts?: { readonly focus?: boolean }): boolean {
    const next = force ?? !this.open;
    if (!next) {
      this.close('toggle');
      return this.open;
    }
    this.open = true;
    this.hidden = false;
    if (opts?.focus !== false) this.focus({ preventScroll: true });
    return true;
  }

  override focus(options?: FocusOptions): void {
    if (this.#input) this.#input.focus(options);
    else super.focus(options);
  }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'filter-box',
      label: () => controlLabel(this, this.inputElement, 'Filter'),
      state: () => ({
        open: this.open,
        value: this.value,
        active: this.active,
        activeShortcuts: [...this.activeShortcuts],
        disabled: this.disabled,
      }),
      commands: [
        {
          id: 'filter_box.set',
          title: 'Set filter query',
          description: 'Sets the filter box query text.',
          door: 'two-way',
          capabilities: ['ui.select'],
          run: (args) => {
            if (this.disabled) return false;
            const prev = this.value;
            const next = typeof args['value'] === 'string' ? args['value'] : '';
            this.setQuery(next);
            return { value: next, undo: () => { this.setQuery(prev); } };
          },
        },
        {
          id: 'filter_box.toggle',
          title: 'Toggle filter shortcut or box',
          description: 'Toggles a named shortcut chip, or expands/collapses the filter box.',
          door: 'two-way',
          capabilities: ['ui.select'],
          run: (args) => {
            const id = typeof args['id'] === 'string' ? args['id'].trim() : '';
            if (id) {
              const prev = this.#shortcuts.peek().find((s) => s.id === id)?.active;
              if (prev === undefined || this.disabled) return false;
              const next = this.toggleShortcut(id);
              return { value: next, undo: () => { this.toggleShortcut(id, prev); } };
            }
            return this.toggle(typeof args['open'] === 'boolean' ? args['open'] : undefined);
          },
        },
        {
          id: 'filter_box.clear',
          title: 'Clear filters',
          description: 'Clears active query text and shortcut toggles.',
          door: 'two-way',
          capabilities: ['ui.select'],
          run: () => this.clear('command'),
        },
      ],
    };
  }
}

export interface FilterBoxDisclosureTarget extends EventTarget {
  open: boolean;
  hidden: boolean | string;
  readonly active?: boolean;
  triggerElement?: HTMLElement | null;
  readonly inputElement?: HTMLElement | null;
  focus(options?: FocusOptions): void;
  clear?(reason?: FilterBoxClearReason): boolean;
  close?(reason?: FilterBoxCloseReason): boolean;
  contains?(other: Node | null): boolean;
}

export interface FilterBoxDisclosureOptions {
  readonly signal: AbortSignal;
  readonly isActive: () => boolean;
  readonly isAlwaysOpen?: () => boolean;
  readonly isVisible?: () => boolean;
}

export interface FilterBoxDisclosure {
  /** Reads the reactive open latch and computes whether the filter box should be shown. */
  sync(active: boolean, alwaysOpen?: boolean): boolean;
  /** Handles an explicit tap/click on a header trigger button (opens & focuses, or collapses when inactive). */
  toggle(): void;
  /** Binds the live header trigger element for Escape focus restoration. */
  setTrigger(el: HTMLElement | null): void;
  /** Clears the manual open latch (e.g. when leaving a view). */
  reset(): void;
  /** Keeps the docked filter box dismissed across an externally applied filter (e.g. page-search overlay). */
  dismiss(expectActive?: boolean): void;
  /** Focuses the inner query input without scrolling. */
  focusInput(): void;
}

type DisclosureMode = 'auto' | 'open' | 'dismissed';

/**
 * Shared expandable disclosure controller for `<imp-filter-box>` + a header toggle button.
 * Auto-expands on active filters without stealing focus, latches open once focused or edited
 * so typing or first `Escape` preserves focus, dismisses on shortcut `imp-toggle` (keeping the
 * toggled filter active) or button-triggered clear (`Clear` / `×`), and collapses on `imp-close` or toggle.
 */
export function createFilterBoxDisclosure(
  box: FilterBoxDisclosureTarget,
  opts: FilterBoxDisclosureOptions,
): FilterBoxDisclosure {
  const { signal: sig } = opts;
  const version = signal(0);
  let mode: DisclosureMode = 'auto';
  let awaitingActive = false;
  const setMode = (next: DisclosureMode): void => {
    if (next !== 'dismissed') awaitingActive = false;
    if (mode === next) return;
    mode = next;
    version.value = version.peek() + 1;
  };
  const alwaysOpenNow = (): boolean => opts.isAlwaysOpen?.() === true;
  const focusInput = (): void => {
    (box.inputElement ?? box).focus({ preventScroll: true });
  };
  const focusWhenReady = (): void => {
    const ready = (): boolean => !sig.aborted && !box.hidden && (opts.isVisible?.() ?? true);
    if (ready()) focusInput();
    else queueMicrotask(() => { if (ready()) focusInput(); });
  };
  const isShownNow = (): boolean => box.open && !box.hidden && (opts.isVisible?.() ?? true);
  const latch = (): void => {
    // Only latch an already-visible box; external clears/edits on a hidden box must not pop it open.
    if (!alwaysOpenNow() && isShownNow()) setMode('open');
  };
  const dismiss = (reason: 'shortcut' | 'clear', nextActive: boolean, restoreFocus: boolean): void => {
    const prevMode = mode;
    const prevAwaiting = awaitingActive;
    awaitingActive = nextActive;
    if (box.open && typeof box.close === 'function') {
      if (!box.close(reason)) {
        awaitingActive = prevAwaiting;
        setMode(prevMode);
        return;
      }
    } else if (box.open) {
      if (restoreFocus) {
        box.triggerElement?.focus({ preventScroll: true });
      } else {
        box.inputElement?.blur?.();
      }
      untrack(() => {
        box.open = false;
        box.hidden = true;
      });
    }
    // Re-apply after close/blur so an IME compositionend `imp-input` cannot re-latch open.
    awaitingActive = typeof box.active === 'boolean' ? box.active : nextActive;
    setMode('dismissed');
  };
  for (const type of ['focusin', 'imp-input'] as const) {
    box.addEventListener(type, latch, { capture: type !== 'focusin', signal: sig });
  }
  box.addEventListener('click', (ev) => {
    if (alwaysOpenNow() || typeof box.clear !== 'function') return;
    const hit = (ev.target as Element | null)?.closest?.('[data-part="clear"]') as (HTMLElement & { disabled?: boolean }) | null;
    if (!hit || hit.disabled || (typeof box.contains === 'function' && !box.contains(hit))) return;
    ev.preventDefault();
    ev.stopPropagation();
    const restore = (ev as MouseEvent).detail === 0;
    if (box.clear('button')) {
      if (box.open) focusInput();
      else if (restore) box.triggerElement?.focus({ preventScroll: true });
    }
  }, { capture: true, signal: sig });
  box.addEventListener('imp-clear', (ev) => {
    if (alwaysOpenNow()) return;
    const d = (ev as CustomEvent<Partial<FilterBoxClearDetail>> | undefined)?.detail;
    if (d?.reason === 'button') {
      dismiss('clear', false, d.modality === 'keyboard' || d.modality === 'virtual');
    } else if (box.open) {
      latch();
    }
  }, { capture: true, signal: sig });
  box.addEventListener('imp-toggle', (ev) => {
    if (alwaysOpenNow()) return;
    const d = (ev as CustomEvent<Partial<FilterBoxToggleDetail>> | undefined)?.detail;
    const nextActive = typeof d?.hasActive === 'boolean'
      ? d.hasActive
      : (typeof box.active === 'boolean' ? box.active : opts.isActive());
    dismiss('shortcut', nextActive, d?.modality === 'keyboard' || d?.modality === 'virtual');
  }, { signal: sig });
  box.addEventListener('imp-close', (ev) => {
    if (alwaysOpenNow()) {
      ev.preventDefault();
      return;
    }
    const reason = (ev as CustomEvent<Partial<FilterBoxCloseDetail>> | undefined)?.detail?.reason;
    if (reason === 'shortcut' || reason === 'clear') {
      setMode('dismissed');
      return;
    }
    const activeNow = typeof box.active === 'boolean' ? box.active : opts.isActive();
    if (activeNow) {
      ev.preventDefault();
      return;
    }
    setMode('auto');
  }, { signal: sig });

  return {
    sync(active, alwaysOpen = alwaysOpenNow()): boolean {
      void version.value;
      if (mode === 'dismissed') {
        if (active) awaitingActive = false;
        else if (!awaitingActive) mode = 'auto';
      }
      const show = alwaysOpen || mode === 'open' || (mode === 'auto' && active);
      untrack(() => {
        if (box.open !== show) box.open = show;
        if (Boolean(box.hidden) !== !show) box.hidden = !show;
      });
      return show;
    },
    toggle(): void {
      if (opts.isActive()) {
        setMode('open');
        box.open = true;
        box.hidden = false;
        focusWhenReady();
        return;
      }
      const next = mode !== 'open';
      setMode(next ? 'open' : 'auto');
      if (next) focusWhenReady();
    },
    setTrigger(el): void {
      box.triggerElement = el;
    },
    reset(): void {
      setMode('auto');
    },
    dismiss(expectActive = false): void {
      if (alwaysOpenNow()) return;
      awaitingActive = expectActive;
      setMode('dismissed');
    },
    focusInput,
  };
}

export const defineFilterBox = (): typeof ImpFilterBox => defineComponent(IMP_FILTER_BOX_TAG, ImpFilterBox);
defineFilterBox();
