// plugins/views/ui/views_dom.ts — Keyed DOM reconciliation, preserveDom guard, and @imp/components helpers.
// Zero I/O, zero unsafe HTML sinks, zero inline styles, zero cross-plugin imports.

import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ButtonVariant, type ImpButton, defineButton } from '@imp/components/button';
import { defineCallout } from '@imp/components/callout';
import type { ImpCheckbox } from '@imp/components/checkbox';
import { moveChild } from '@imp/components/element';
import { type IconName, defineIcon, hasIcon, renderIconSvg } from '@imp/components/icon';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, type StateCardKind, defineStateCard } from '@imp/components/state_card';
import { defineTabs } from '@imp/components/tabs';
import type { ImpTextarea } from '@imp/components/textarea';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast';
import { isEditableElement } from '@imp/core/focus';
import { isPlainObject, type UiDocument } from '@imp/core/mount';
import { formatErrorMessage, isAbortError, isViewConflictError, viewErrorStatus } from './views_model.js';

let defined = false;

/** Registers the minimal `@imp/components` set shared by the Views catalog (idempotent). */
export function ensureViewsComponents(): void {
  if (defined || typeof customElements === 'undefined') return;
  defined = true;
  defineBadge();
  defineButton();
  defineCallout();
  defineIcon();
  defineInput();
  defineSelect();
  defineSkeleton();
  defineStateCard();
  defineTabs();
}

const DECL_LOADERS: Readonly<Record<string, () => Promise<unknown>>> = Object.freeze({
  'imp-avatar': () => import('@imp/components/avatar'),
  'imp-checkbox': () => import('@imp/components/checkbox'),
  'imp-chip': () => import('@imp/components/chip'),
  'imp-code-block': () => import('@imp/components/code_block'),
  'imp-confirm-gate': () => import('@imp/components/confirm_gate'),
  'imp-dialog': () => import('@imp/components/dialog'),
  'imp-error-boundary': () => import('@imp/components/error_boundary'),
  'imp-feed': () => import('@imp/components/feed'),
  'imp-field': () => import('@imp/components/field'),
  'imp-filter-box': () => import('@imp/components/filter_box'),
  'imp-form': () => import('@imp/components/form'),
  'imp-grid': () => import('@imp/components/grid'),
  'imp-kbd': () => import('@imp/components/kbd'),
  'imp-kpi': () => import('@imp/components/kpi'),
  'imp-list': () => import('@imp/components/list'),
  'imp-markdown': () => import('@imp/components/markdown'),
  'imp-message': () => import('@imp/components/message'),
  'imp-meter': () => import('@imp/components/meter'),
  'imp-plot': () => import('@imp/components/plot'),
  'imp-progress': () => import('@imp/components/progress'),
  'imp-row': () => import('@imp/components/row'),
  'imp-scroll': () => import('@imp/components/scroll'),
  'imp-section': () => import('@imp/components/section'),
  'imp-sheet': () => import('@imp/components/sheet'),
  'imp-sparkline': () => import('@imp/components/sparkline'),
  'imp-spinner': () => import('@imp/components/spinner'),
  'imp-split': () => import('@imp/components/split'),
  'imp-stack': () => import('@imp/components/stack'),
  'imp-switch': () => import('@imp/components/switch'),
  'imp-table': () => import('@imp/components/table'),
  'imp-textarea': () => import('@imp/components/textarea'),
  'imp-toolbar': () => import('@imp/components/toolbar'),
  'imp-tooltip': () => import('@imp/components/tooltip'),
});

const pendingLoads = new Map<string, Promise<void>>();

function collectTags(node: unknown, out: Set<string>, depth: number): void {
  if (!isPlainObject(node) || depth > 20) return;
  const tag = node['tag'];
  if (typeof tag === 'string' && Object.hasOwn(DECL_LOADERS, tag)) out.add(tag);
  if (isPlainObject(node['each'])) collectTags(node['each']['template'], out, depth + 1);
  if (Array.isArray(node['children'])) {
    for (const ch of node['children']) collectTags(ch, out, depth + 1);
  }
}

/** Lazily loads any `@imp/components` referenced inside a declarative `UiDocument`. */
export async function ensureDocumentComponents(doc: UiDocument): Promise<void> {
  ensureViewsComponents();
  if (typeof customElements === 'undefined') return;
  const tags = new Set<string>();
  collectTags(doc.root, tags, 0);
  for (const n of doc.nodes ?? []) collectTags(n, tags, 0);
  const waits: Promise<void>[] = [];
  for (const tag of tags) {
    if (customElements.get(tag)) continue;
    let job = pendingLoads.get(tag);
    if (!job) {
      const loader = DECL_LOADERS[tag];
      if (!loader) continue;
      job = loader().then(() => undefined).catch(() => { pendingLoads.delete(tag); });
      pendingLoads.set(tag, job);
    }
    waits.push(job);
  }
  if (waits.length) await Promise.all(waits);
}

/** Returns true when `container` holds active user editing focus or an open `<imp-select>` (preserveDom). */
export function shouldPreserveDom(container: HTMLElement): boolean {
  const active = container.ownerDocument?.activeElement ?? null;
  if (active && container.contains(active) && isEditableElement(active)) return true;
  if (container.querySelector('imp-select[open]')) return true;
  return false;
}

export function el<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const n = doc.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  return n;
}

export function setText(node: Node, text: string): void {
  if (node.textContent !== text) node.textContent = text;
}

export function setAttr(node: Element, name: string, value: string | null | undefined): void {
  if (value === null || value === undefined) {
    if (node.hasAttribute(name)) node.removeAttribute(name);
  } else if (node.getAttribute(name) !== value) {
    node.setAttribute(name, value);
  }
}

export function setBoolAttr(node: Element, name: string, on: boolean): void {
  if (node.hasAttribute(name) !== on) node.toggleAttribute(name, on);
}

/** Reconciles `parent`'s children in place via `moveChild`, preserving mounted DOM identity & focus. */
export function syncChildren(parent: HTMLElement, next: readonly Node[]): void {
  const keep = new Set<Node>(next);
  let cur = parent.firstChild;
  while (cur) {
    const sib = cur.nextSibling;
    if (!keep.has(cur)) parent.removeChild(cur);
    cur = sib;
  }
  for (let i = 0; i < next.length; i++) {
    const want = next[i]!;
    const at = parent.childNodes[i] ?? null;
    if (at !== want) moveChild(parent, want, at);
  }
}

export function safeIconName(raw: string | undefined, fallback: IconName = 'eye'): IconName {
  return raw && hasIcon(raw) ? raw : fallback;
}

export function mkIcon(doc: Document, name: IconName, size: 'sm' | 'md' = 'sm'): SVGSVGElement {
  return renderIconSvg(doc, name, size);
}

export function mkBadge(
  doc: Document,
  text: string,
  tone: BadgeTone = 'neutral',
  variant: 'soft' | 'outline' | 'solid' = 'soft',
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('tone', tone);
  b.setAttribute('size', 'sm');
  b.setAttribute('variant', variant);
  b.textContent = text;
  return b;
}

export function mkButton(
  doc: Document,
  label: string,
  opts: {
    readonly variant?: ButtonVariant;
    readonly size?: 'sm' | 'md';
    readonly action?: string;
    readonly part?: string;
    readonly ariaLabel?: string;
    readonly title?: string;
    readonly icon?: IconName;
    readonly iconOnly?: boolean;
    readonly disabled?: boolean;
    readonly onAction: () => void;
  },
): ImpButton {
  const b = doc.createElement('imp-button') as ImpButton;
  b.setAttribute('variant', opts.variant ?? 'secondary');
  b.setAttribute('size', opts.size ?? 'sm');
  if (opts.action) b.dataset['action'] = opts.action;
  if (opts.part) b.dataset['part'] = opts.part;
  if (opts.ariaLabel) b.setAttribute('aria-label', opts.ariaLabel);
  if (opts.title) b.setAttribute('title', opts.title);
  if (opts.iconOnly) b.setAttribute('icon-only', '');
  if (opts.disabled) b.setAttribute('disabled', '');
  if (opts.icon) {
    const ic = mkIcon(doc, opts.icon, 'sm');
    if (!opts.iconOnly) ic.setAttribute('data-slot', 'leading');
    b.appendChild(ic);
  }
  if (!opts.iconOnly && label) {
    b.appendChild(el(doc, 'span', 'vw-btn-label', label));
  }
  b.addEventListener('imp-action', () => opts.onAction());
  return b;
}

export function setButtonLabel(btn: HTMLElement, label: string): void {
  const sp = btn.querySelector(':scope > .vw-btn-label');
  if (sp) setText(sp, label);
  else setText(btn, label);
}

export function mkSelect(
  doc: Document,
  ariaLabel: string,
  part: string,
  onChange: (value: string) => void,
): ImpSelect {
  const s = doc.createElement('imp-select') as ImpSelect;
  s.setAttribute('size', 'sm');
  s.setAttribute('aria-label', ariaLabel);
  s.dataset['part'] = part;
  s.addEventListener('imp-change', (ev) => {
    const d = (ev as CustomEvent<{ value?: string }>).detail;
    onChange(typeof d?.value === 'string' ? d.value : s.value);
  });
  return s;
}

export function syncSelect(sel: ImpSelect, options: readonly SelectOption[], value: string): void {
  const sig = options.map((o) => `${o.value}\0${o.label}\0${o.disabled ? 1 : 0}`).join('\x01');
  if (sel.dataset['optSig'] !== sig) {
    sel.dataset['optSig'] = sig;
    sel.options = options;
  }
  if (sel.value !== value) sel.value = value;
}

export function mkStateCard(
  doc: Document,
  kind: StateCardKind,
  title: string,
  description: string,
  actions?: readonly HTMLElement[],
): ImpStateCard {
  const card = doc.createElement('imp-state-card') as ImpStateCard;
  card.setAttribute('kind', kind);
  card.title = title;
  card.description = description;
  if (actions && actions.length) {
    const slot = el(doc, 'div', 'vw-row-actions');
    slot.setAttribute('data-slot', 'actions');
    slot.append(...actions);
    card.appendChild(slot);
  }
  return card;
}

export function mkInput(
  doc: Document,
  opts: {
    readonly label: string;
    readonly part: string;
    readonly value?: string;
    readonly placeholder?: string;
    readonly type?: 'text' | 'number';
    readonly disabled?: boolean;
    readonly spellcheck?: boolean;
  },
): ImpInput {
  const inp = doc.createElement('imp-input') as ImpInput;
  inp.setAttribute('size', 'sm');
  inp.setAttribute('aria-label', opts.label);
  inp.setAttribute('autocomplete', 'off');
  inp.dataset['part'] = opts.part;
  if (opts.type) inp.setAttribute('type', opts.type);
  if (opts.placeholder) inp.setAttribute('placeholder', opts.placeholder);
  if (opts.disabled) inp.setAttribute('disabled', '');
  if (opts.spellcheck === false) inp.setAttribute('spellcheck', 'false');
  if (opts.value !== undefined) inp.value = opts.value;
  return inp;
}

export function mkTextarea(
  doc: Document,
  opts: {
    readonly label: string;
    readonly part: string;
    readonly value?: string;
    readonly rows?: number;
    readonly placeholder?: string;
  },
): ImpTextarea {
  const ta = doc.createElement('imp-textarea') as ImpTextarea;
  ta.setAttribute('aria-label', opts.label);
  ta.setAttribute('autocomplete', 'off');
  ta.setAttribute('spellcheck', 'false');
  ta.setAttribute('auto-resize', 'false');
  ta.setAttribute('rows', String(opts.rows ?? 6));
  ta.dataset['part'] = opts.part;
  if (opts.placeholder) ta.setAttribute('placeholder', opts.placeholder);
  if (opts.value !== undefined) ta.value = opts.value;
  return ta;
}

export function mkCheckbox(doc: Document, label: string, part: string, checked: boolean): ImpCheckbox {
  const cb = doc.createElement('imp-checkbox') as ImpCheckbox;
  cb.dataset['part'] = part;
  cb.setAttribute('aria-label', label);
  cb.checked = checked;
  cb.appendChild(el(doc, 'span', undefined, label));
  return cb;
}

export function mkLabeled(doc: Document, label: string, control: HTMLElement, hint?: string): HTMLDivElement {
  const wrap = el(doc, 'div', 'vw-field');
  wrap.appendChild(el(doc, 'span', 'vw-field-label', label));
  wrap.appendChild(control);
  if (hint) wrap.appendChild(el(doc, 'span', 'vw-muted', hint));
  return wrap;
}
export interface ViewsActionRunner {
  readonly toasts: ReturnType<typeof createWorkingToasts>;
  warnOffline(description?: string): void;
  run<T>(
    key: string,
    pending: string,
    fn: () => Promise<{ readonly value: T; readonly toast: ToastOptions }>,
    onError?: (err: unknown) => void,
  ): Promise<T | null>;
}

/** Single-flight per-key action wrapper with offline guard, in-place working toast, and 409 re-sync. */
export function createViewsActionRunner(
  doc: Document,
  signal: AbortSignal,
  opts: { readonly isOffline: () => boolean; readonly onConflict: () => void },
): ViewsActionRunner {
  const busy = new Set<string>();
  const toasts = createWorkingToasts(doc, signal);
  const warnOffline = (description = 'Reconnect to update views.'): void => {
    toasts.emit({ tone: 'warn', title: 'Unavailable offline', description, durationMs: 3000 });
  };
  const run = async <T>(
    key: string,
    pending: string,
    fn: () => Promise<{ readonly value: T; readonly toast: ToastOptions }>,
    onError?: (err: unknown) => void,
  ): Promise<T | null> => {
    if (signal.aborted || busy.has(key)) return null;
    if (opts.isOffline()) { warnOffline(); return null; }
    busy.add(key);
    const wt = toasts.open(pending);
    try {
      const res = await fn();
      if (signal.aborted) { toasts.dismiss(wt); return null; }
      toasts.settle(wt, res.toast);
      return res.value;
    } catch (err) {
      onError?.(err);
      if (signal.aborted || isAbortError(err) || viewErrorStatus(err) === 401) {
        toasts.dismiss(wt);
        return null;
      }
      const conflict = isViewConflictError(err);
      toasts.settle(wt, { tone: conflict ? 'warn' : 'danger', message: formatErrorMessage(err), durationMs: 5000 });
      if (conflict) opts.onConflict();
      return null;
    } finally {
      busy.delete(key);
    }
  };
  return { toasts, warnOffline, run };
}

export function mkCallout(doc: Document, tone: string, title: string, body: string): HTMLElement {
  const c = doc.createElement('imp-callout');
  c.setAttribute('tone', tone);
  c.setAttribute('title', title);
  c.textContent = body;
  return c;
}

/** Reparents the shared `slot:views.page` widget root into the active promoted `v_<slug>` pane. */
export function syncPromotedPageHost(doc: Document, page: HTMLElement, paneId: string, pageSlug: string): void {
  if (paneId !== 'slot:views.page' || !pageSlug) return;
  if (page.closest<HTMLElement>('[data-wb-view]')?.dataset['wbView'] === pageSlug) return;
  const slots = doc.querySelectorAll<HTMLElement>('[data-wb-view] [data-widget-slot="views.page"]');
  for (const slot of slots) {
    if (slot.closest<HTMLElement>('[data-wb-view]')?.dataset['wbView'] === pageSlug) {
      if (page.parentElement !== slot) syncChildren(slot, [page]);
      break;
    }
  }
}
