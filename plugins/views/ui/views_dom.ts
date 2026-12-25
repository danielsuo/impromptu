// plugins/views/ui/views_dom.ts — Keyed DOM reconciliation, preserveDom guard, and @imp/components helpers.
// Zero I/O, zero unsafe HTML sinks, zero inline styles, zero cross-plugin imports.

import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ButtonVariant, type ImpButton, defineButton } from '@imp/components/button';
import { defineCallout } from '@imp/components/callout';
import type { ImpCheckbox } from '@imp/components/checkbox';
import { moveChild } from '@imp/components/element';
import { type IconName, RTL_FLIP_ICONS, defineIcon, hasIcon, renderIconSvg } from '@imp/components/icon';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpPopover } from '@imp/components/popover';
import '@imp/components/popover';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, type StateCardKind, defineStateCard } from '@imp/components/state_card';
import { defineTabs } from '@imp/components/tabs';
import type { ImpTextarea } from '@imp/components/textarea';
import type { ImpMarkdown } from '@imp/components/markdown';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast';
import { type Dispatcher, createDispatcher } from '@imp/core/dispatch';
import { createConfirmSeal, defaultUndoStack } from '@imp/core/doors';
import { isEditableElement } from '@imp/core/focus';
import {
  isPlainObject,
  isProtoKey,
  type NodeQuerySpec,
  type QueryResult,
  type ReadonlySignal,
  type TableQuerySpec,
  type UiDocument,
  type UiPatch,
  type UiState,
} from '@imp/core/mount';
import { effect } from '@imp/core/reactive';
import { ERR_OFFLINE_ONE_WAY, ERR_TAINT_BLOCKED, formatErrorMessage, isAbortError, isViewConflictError, viewErrorStatus } from './views_model.js';
import type { JsonValue } from './views_types.js';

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
  'imp-avatar': () => import('@imp/components/avatar'), 'imp-checkbox': () => import('@imp/components/checkbox'),
  'imp-chip': () => import('@imp/components/chip'), 'imp-code-block': () => import('@imp/components/code_block'),
  'imp-confirm-gate': () => import('@imp/components/confirm_gate'), 'imp-dialog': () => import('@imp/components/dialog'),
  'imp-error-boundary': () => import('@imp/components/error_boundary'), 'imp-feed': () => import('@imp/components/feed'),
  'imp-field': () => import('@imp/components/field'), 'imp-filter-box': () => import('@imp/components/filter_box'),
  'imp-form': () => import('@imp/components/form'), 'imp-grid': () => import('@imp/components/grid'),
  'imp-kbd': () => import('@imp/components/kbd'), 'imp-kpi': () => import('@imp/components/kpi'),
  'imp-list': () => import('@imp/components/list'), 'imp-markdown': () => import('@imp/components/markdown'),
  'imp-message': () => import('@imp/components/message'), 'imp-meter': () => import('@imp/components/meter'),
  'imp-plot': () => import('@imp/components/plot'), 'imp-progress': () => import('@imp/components/progress'),
  'imp-row': () => import('@imp/components/row'), 'imp-scroll': () => import('@imp/components/scroll'),
  'imp-section': () => import('@imp/components/section'), 'imp-sheet': () => import('@imp/components/sheet'),
  'imp-sparkline': () => import('@imp/components/sparkline'), 'imp-spinner': () => import('@imp/components/spinner'),
  'imp-split': () => import('@imp/components/split'), 'imp-stack': () => import('@imp/components/stack'),
  'imp-switch': () => import('@imp/components/switch'), 'imp-table': () => import('@imp/components/table'),
  'imp-textarea': () => import('@imp/components/textarea'), 'imp-toolbar': () => import('@imp/components/toolbar'),
  'imp-tooltip': () => import('@imp/components/tooltip'),
});

const pendingLoads = new Map<string, Promise<void>>();
function collectTags(n: unknown, out: Set<string>, d: number): void {
  if (!isPlainObject(n) || d > 20) return;
  if (typeof n['tag'] === 'string' && Object.hasOwn(DECL_LOADERS, n['tag'])) out.add(n['tag']);
  if (isPlainObject(n['each'])) collectTags(n['each']['template'], out, d + 1);
  if (Array.isArray(n['children'])) for (const c of n['children']) collectTags(c, out, d + 1);
}

export async function ensureDocumentComponents(doc: UiDocument): Promise<void> {
  ensureViewsComponents();
  if (typeof customElements === 'undefined') return;
  const tags = new Set<string>();
  collectTags(doc.root, tags, 0);
  for (const n of doc.nodes ?? []) collectTags(n, tags, 0);
  await Promise.all([...tags].filter((t) => !customElements.get(t)).map((t) => {
    let p = pendingLoads.get(t);
    if (!p && DECL_LOADERS[t]) pendingLoads.set(t, p = DECL_LOADERS[t]!().then(() => undefined, () => { pendingLoads.delete(t); }));
    return p;
  }));
}

export function shouldPreserveDom(c: HTMLElement): boolean {
  const a = c.ownerDocument?.activeElement ?? null;
  return Boolean((a && c.contains(a) && isEditableElement(a)) || c.querySelector('imp-select[open], imp-popover[open]'));
}

export function el<K extends keyof HTMLElementTagNameMap>(doc: Document, tag: K, cls?: string, text?: string): HTMLElementTagNameMap[K] {
  const n = doc.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  return n;
}

export const setText = (n: Node, t: string): void => { if (n.textContent !== t) n.textContent = t; };
export const setAttr = (n: Element, k: string, v: string | null | undefined): void => {
  if (v == null) { if (n.hasAttribute(k)) n.removeAttribute(k); }
  else if (n.getAttribute(k) !== v) n.setAttribute(k, v);
};
export const setBoolAttr = (n: Element, k: string, on: boolean): void => { if (n.hasAttribute(k) !== on) n.toggleAttribute(k, on); };

export function syncChildren(parent: HTMLElement, next: readonly Node[]): void {
  const keep = new Set(next);
  for (let cur = parent.firstChild, sib: ChildNode | null; cur; cur = sib) {
    sib = cur.nextSibling;
    if (!keep.has(cur)) parent.removeChild(cur);
  }
  next.forEach((w, i) => { const at = parent.childNodes[i] ?? null; if (at !== w) moveChild(parent, w, at); });
}

export const safeIconName = (raw: string | undefined, fb: IconName = 'eye'): IconName => (raw && hasIcon(raw) ? raw : fb);
export const mkIcon = (doc: Document, name: IconName, size: 'sm' | 'md' = 'sm'): SVGSVGElement => {
  const s = renderIconSvg(doc, name, size);
  if (RTL_FLIP_ICONS.has(name)) s.setAttribute('data-flip-rtl', '');
  return s;
};

export function mkBadge(doc: Document, text: string, tone: BadgeTone = 'neutral', variant: 'soft' | 'outline' | 'solid' = 'soft'): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  setAttr(b, 'tone', tone); setAttr(b, 'size', 'sm'); setAttr(b, 'variant', variant);
  b.textContent = text;
  return b;
}

interface ButtonBase {
  readonly variant?: ButtonVariant; readonly size?: 'sm' | 'md'; readonly action?: string; readonly part?: string;
  readonly title?: string; readonly disabled?: boolean; readonly onAction: () => void;
}
export type IconButtonOpts = ButtonBase & { readonly icon: IconName; readonly ariaLabel: string; readonly iconOnly?: true };
export type LabelButtonOpts = ButtonBase & { readonly icon?: never; readonly iconOnly?: never; readonly ariaLabel?: string };

/** Builds an exclusively icon-only (with aria-label + title) or label-only `<imp-button>`. */
export function mkButton(doc: Document, label: '', o: IconButtonOpts): ImpButton;
export function mkButton(doc: Document, label: string, o: LabelButtonOpts): ImpButton;
export function mkButton(doc: Document, label: string, o: IconButtonOpts | LabelButtonOpts): ImpButton {
  const b = doc.createElement('imp-button') as ImpButton;
  setAttr(b, 'variant', o.variant ?? 'secondary'); setAttr(b, 'size', o.size ?? 'sm');
  setAttr(b, 'data-action', o.action); setAttr(b, 'data-part', o.part);
  setAttr(b, 'aria-label', o.ariaLabel);
  setAttr(b, 'title', o.title ?? (o.icon ? o.ariaLabel : undefined));
  if (o.disabled) setBoolAttr(b, 'disabled', true);
  if (o.icon) { setBoolAttr(b, 'icon-only', true); b.appendChild(mkIcon(doc, o.icon)); }
  else if (label) b.appendChild(el(doc, 'span', 'vw-btn-label', label));
  b.addEventListener('imp-action', () => o.onAction());
  return b;
}

export const setBtnLabel = (b: Element, label: string, title = label): void => {
  setAttr(b, 'aria-label', label); setAttr(b, 'title', title);
};

export function mkPopover(doc: Document, part: string, ariaLabel: string, anchor: HTMLElement): ImpPopover {
  const p = doc.createElement('imp-popover') as ImpPopover;
  p.className = 'vw-pop'; p.dataset['part'] = part; p.hidden = true;
  setAttr(p, 'placement', 'bottom-end'); setAttr(p, 'aria-label', ariaLabel);
  p.anchor = anchor;
  return p;
}

export function closePopover(p: ImpPopover): void {
  if (!p.open) return;
  for (const s of p.querySelectorAll<ImpSelect>('imp-select[open]')) s.open = false;
  p.hide();
}

export function mkDetails(doc: Document, part: string, label: string, open: boolean, ...kids: Node[]): HTMLDetailsElement {
  const d = el(doc, 'details', 'vw-details');
  d.dataset['part'] = part; d.open = open;
  d.append(el(doc, 'summary', undefined, label), ...kids);
  return d;
}

export function watchCompact(
  target: HTMLElement, maxPx: number, signal: AbortSignal, onChange: (compact: boolean) => void,
): () => boolean {
  const win = target.ownerDocument.defaultView;
  let last: boolean | null = null;
  const read = (w?: number): boolean => ((w && w > 0 ? w : target.clientWidth || win?.innerWidth || 1280) < maxPx);
  const check = (w?: number): void => {
    if (signal.aborted) return;
    const next = read(w);
    if (next !== last) { last = next; onChange(next); }
  };
  const ro = typeof ResizeObserver === 'function'
    ? new ResizeObserver((es) => { const w = es[0]?.contentRect.width ?? 0; if (w > 0) check(w); })
    : null;
  ro?.observe(target);
  win?.addEventListener('resize', () => check(), { signal });
  signal.addEventListener('abort', () => ro?.disconnect(), { once: true });
  return () => { last = read(); return last; };
}

export function mkSelect(doc: Document, ariaLabel: string, part: string, onChange: (value: string) => void): ImpSelect {
  const s = doc.createElement('imp-select') as ImpSelect;
  setAttr(s, 'size', 'sm'); setAttr(s, 'aria-label', ariaLabel); s.dataset['part'] = part;
  s.addEventListener('imp-change', (ev) => { const v = (ev as CustomEvent<{ value?: string }>).detail?.value; onChange(typeof v === 'string' ? v : s.value); });
  return s;
}

export function syncSelect(sel: ImpSelect, options: readonly SelectOption[], value: string): void {
  const sig = options.map((o) => `${o.value}\0${o.label}\0${+Boolean(o.disabled)}`).join('\x01');
  if (sel.dataset['optSig'] !== sig) { sel.dataset['optSig'] = sig; sel.options = options; }
  if (sel.value !== value) sel.value = value;
}

export function mkStateCard(doc: Document, kind: StateCardKind, title: string, description: string, actions?: readonly HTMLElement[]): ImpStateCard {
  const card = Object.assign(doc.createElement('imp-state-card') as ImpStateCard, { title, description });
  setAttr(card, 'kind', kind);
  if (actions?.length) { const s = el(doc, 'div', 'vw-row-actions'); s.dataset['slot'] = 'actions'; s.append(...actions); card.appendChild(s); }
  return card;
}

export function mkInput(
  doc: Document,
  o: { readonly label: string; readonly part: string; readonly value?: string; readonly placeholder?: string; readonly type?: 'text' | 'number'; readonly disabled?: boolean; readonly spellcheck?: boolean },
): ImpInput {
  const inp = doc.createElement('imp-input') as ImpInput;
  setAttr(inp, 'size', 'sm'); setAttr(inp, 'aria-label', o.label); setAttr(inp, 'autocomplete', 'off');
  setAttr(inp, 'type', o.type); setAttr(inp, 'placeholder', o.placeholder); inp.dataset['part'] = o.part;
  if (o.disabled) setBoolAttr(inp, 'disabled', true);
  if (o.spellcheck === false) setAttr(inp, 'spellcheck', 'false');
  if (o.value !== undefined) inp.value = o.value;
  return inp;
}

export function mkTextarea(
  doc: Document,
  o: { readonly label: string; readonly part: string; readonly value?: string; readonly rows?: number; readonly placeholder?: string },
): ImpTextarea {
  const ta = doc.createElement('imp-textarea') as ImpTextarea;
  setAttr(ta, 'aria-label', o.label); setAttr(ta, 'autocomplete', 'off'); setAttr(ta, 'spellcheck', 'false');
  setAttr(ta, 'auto-resize', 'false'); setAttr(ta, 'rows', String(o.rows ?? 6)); setAttr(ta, 'placeholder', o.placeholder);
  ta.dataset['part'] = o.part;
  if (o.value !== undefined) ta.value = o.value;
  return ta;
}

export function mkCheckbox(doc: Document, label: string, part: string, checked: boolean): ImpCheckbox {
  const cb = doc.createElement('imp-checkbox') as ImpCheckbox;
  cb.dataset['part'] = part; setAttr(cb, 'aria-label', label); cb.checked = checked;
  cb.appendChild(el(doc, 'span', undefined, label));
  return cb;
}

export function mkLabeled(doc: Document, label: string, control: HTMLElement, hint?: string): HTMLDivElement {
  const w = el(doc, 'div', 'vw-field');
  w.append(el(doc, 'span', 'vw-field-label', label), control, ...(hint ? [el(doc, 'span', 'vw-muted', hint)] : []));
  return w;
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

export function createViewsActionRunner(
  doc: Document, signal: AbortSignal, opts: { readonly isOffline: () => boolean; readonly onConflict: () => void },
): ViewsActionRunner {
  const busy = new Set<string>(), toasts = createWorkingToasts(doc, signal);
  const warnOffline = (description = 'Reconnect to update views.'): void => {
    toasts.emit({ tone: 'warn', title: 'Unavailable offline', description, durationMs: 3000 });
  };
  return {
    toasts, warnOffline,
    async run(key, pending, fn, onError) {
      if (signal.aborted || busy.has(key)) return null;
      if (opts.isOffline()) { warnOffline(); return null; }
      busy.add(key);
      const wt = toasts.open(pending);
      try {
        const r = await fn();
        if (signal.aborted) { toasts.dismiss(wt); return null; }
        toasts.settle(wt, r.toast);
        return r.value;
      } catch (e) {
        onError?.(e);
        if (signal.aborted || isAbortError(e) || viewErrorStatus(e) === 401) { toasts.dismiss(wt); return null; }
        const c = isViewConflictError(e);
        toasts.settle(wt, { tone: c ? 'warn' : 'danger', message: formatErrorMessage(e), durationMs: 5000 });
        if (c) opts.onConflict();
        return null;
      } finally { busy.delete(key); }
    },
  };
}

export const mkCallout = (doc: Document, tone: string, title: string, body: string): HTMLElement => {
  const c = doc.createElement('imp-callout'); setAttr(c, 'tone', tone); setAttr(c, 'title', title); c.textContent = body; return c;
};

export function syncPromotedPageHost(doc: Document, page: HTMLElement, paneId: string, slug: string): void {
  if (paneId !== 'slot:views.page' || !slug || page.closest<HTMLElement>('[data-wb-view]')?.dataset['wbView'] === slug) return;
  for (const s of doc.querySelectorAll<HTMLElement>('[data-wb-view] [data-widget-slot="views.page"]')) {
    if (s.closest<HTMLElement>('[data-wb-view]')?.dataset['wbView'] === slug) { if (page.parentElement !== s) syncChildren(s, [page]); break; }
  }
}

const subQuery = (src: ReadonlySignal<QueryResult>, sig?: AbortSignal): ReadonlySignal<QueryResult> & { subscribe(fn: () => void): () => void } => ({
  get value() { return src.value; }, peek: () => src.peek(),
  subscribe(fn) {
    let first = true;
    const stop = effect(() => { void src.value; if (first) first = false; else fn(); });
    sig?.addEventListener('abort', stop, { once: true });
    return () => { sig?.removeEventListener('abort', stop); stop(); };
  },
});

export function wrapInstanceUiState(raw: UiState, pfx: string, isOffline: () => boolean): UiState {
  const ms = <S extends { readonly phase: string }>(s: S): S => (isOffline() && s.phase !== 'offline' ? { ...s, phase: 'offline' } : s);
  return Object.freeze<UiState>({
    ...raw,
    ...(raw.sync && { sync: { get value() { return ms(raw.sync!.value); }, peek: () => ms(raw.sync!.peek()) } }),
    ...(raw.query && { query: (s: NodeQuerySpec, o?: { readonly signal?: AbortSignal }) => subQuery(raw.query!(s, o), o?.signal) }),
    ...(raw.queryTable && { queryTable: (s: TableQuerySpec, o?: { readonly signal?: AbortSignal }) => subQuery(raw.queryTable!(s, o), o?.signal) }),
    local: <T extends JsonValue>(sc: 'transient' | 'persisted' | 'url', k: string, fb: T) => raw.local(sc === 'url' ? 'transient' : sc, `${pfx}:${k}`, fb),
    ...(raw.clearLocalPrefix && { clearLocalPrefix: (sc, p, x) => (p ? raw.clearLocalPrefix!(sc, `${pfx}:${p}`, x) : 0) }),
  });
}

export function applyOfflineCompleteness(box: HTMLElement, offline: boolean): void {
  for (const [tag, stale] of [['imp-kpi', 'stale'], ['imp-plot', 'stale-offline']] as const) {
    for (const n of box.querySelectorAll<HTMLElement>(tag)) {
      if (offline) { n.dataset['vwPrevComp'] ??= n.getAttribute('completeness') ?? ''; setAttr(n, 'completeness', stale); }
      else if (n.dataset['vwPrevComp'] !== undefined) { const p = n.dataset['vwPrevComp']; delete n.dataset['vwPrevComp']; setAttr(n, 'completeness', p || null); }
    }
  }
}

const directChild = (p: Element, pred: (c: HTMLElement) => boolean): HTMLElement | null => {
  for (const c of p.children) if (pred(c as HTMLElement)) return c as HTMLElement;
  return null;
};

const syncSlotText = (
  parent: HTMLElement,
  attr: string,
  tag: string,
  text: string | null,
  prepend?: boolean,
  init?: (n: HTMLElement) => void,
): void => {
  let cur = directChild(parent, (c) => c.getAttribute(attr) === '1');
  if (text === null || text.length === 0) { cur?.remove(); return; }
  if (!cur) {
    cur = parent.ownerDocument.createElement(tag);
    cur.setAttribute(attr, '1');
    init?.(cur);
    if (prepend && parent.firstChild) parent.insertBefore(cur, parent.firstChild);
    else parent.appendChild(cur);
  }
  setText(cur, text);
};

/** Projects declarative `imp.doc@1` scalar content attributes onto Light-DOM `@imp/components`. */
export function syncDocContent(box: HTMLElement): void {
  for (const n of box.querySelectorAll<HTMLElement>('imp-markdown[markdown],imp-badge,imp-button,imp-callout,imp-row,imp-list')) {
    const t = n.tagName;
    if (t === 'IMP-MARKDOWN') {
      const raw = n.getAttribute('markdown'), md = n as ImpMarkdown;
      if (raw !== null && !md.hasAttribute('src') && md.src !== raw) md.src = raw;
    } else if (t === 'IMP-BADGE') {
      syncSlotText(n, 'data-vw-text', 'span', n.getAttribute('text') ?? n.getAttribute('label'));
    } else if (t === 'IMP-BUTTON') {
      syncSlotText(n, 'data-vw-text', 'span', n.hasAttribute('icon-only') ? null : n.getAttribute('label'), true);
    } else if (t === 'IMP-CALLOUT') {
      const body = directChild(n, (c) => c.getAttribute('data-part') === 'body') ?? n;
      syncSlotText(body, 'data-vw-text', 'p', n.getAttribute('text'));
    } else if (t === 'IMP-ROW') {
      syncSlotText(n, 'data-vw-badge', 'imp-badge', n.getAttribute('badge'), false, (b) => {
        b.setAttribute('data-slot', 'trailing');
        b.setAttribute('size', 'sm');
      });
    } else if (t === 'IMP-LIST') {
      const empty = n.getAttribute('empty-label');
      const hasRow = directChild(n, (c) => c.tagName === 'IMP-ROW' && !c.hidden && !c.hasAttribute('hidden')) !== null;
      syncSlotText(n, 'data-vw-empty', 'div', hasRow ? null : empty, false, (d) => { d.className = 'vw-muted'; });
    }
  }
}

/** Reuses the host-sealed `Dispatcher` (or creates a scoped one) with offline `E_OFFLINE_ONE_WAY` cues. */
export function createDocDispatcher(
  doc: Document,
  isOffline: () => boolean,
  signal: AbortSignal,
  hostDispatcher?: Dispatcher,
  cmdIds?: ReadonlyMap<string, string>,
): { readonly dispatcher: Dispatcher; readonly toasts: ReturnType<typeof createWorkingToasts> } {
  const toasts = createWorkingToasts(doc, signal);
  let dispatcher = hostDispatcher;
  if (!dispatcher) {
    const seal = createConfirmSeal();
    seal.seal(async (intent, sig) => {
      const { confirmGate, CONFIRM_GUARD_MS } = await import('@imp/components/confirm_gate');
      return confirmGate({
        title: intent.title,
        description: intent.target ? `${intent.summary} (${intent.target})` : intent.summary,
        ...(intent.actionLabel && { confirmLabel: intent.actionLabel }),
        ...(intent.tone && { tone: intent.tone }),
        reversibility: 'one-way',
        intent,
        signal: sig,
        requireTrusted: true,
        guardMs: CONFIRM_GUARD_MS,
        ...(doc.body && { host: doc.body }),
      });
    });
    dispatcher = createDispatcher({ confirmSeal: seal, isOffline, undoStack: defaultUndoStack });
  }
  dispatcher.onDispatch((ev) => {
    if (ev.phase !== 'after' || ev.result.ok) return;
    if (hostDispatcher && (ev.source !== 'mount' || (cmdIds && !cmdIds.has(ev.commandId)))) return;
    if (ev.result.code === 'E_OFFLINE_ONE_WAY') {
      toasts.emit({ tone: 'warn', title: 'Unavailable offline', description: `${ERR_OFFLINE_ONE_WAY}: reconnect to run '${ev.commandId}'.`, durationMs: 4000 });
    } else if (ev.result.code === 'E_TAINT_BLOCKED') {
      toasts.emit({ tone: 'danger', message: `${ERR_TAINT_BLOCKED}: blocked on read-only view.`, durationMs: 4000 });
    }
  }, signal);
  return { dispatcher, toasts };
}

const readPath = (obj: unknown, path: string): unknown => {
  let cur = obj;
  for (const seg of path.split('.')) {
    if (!seg || isProtoKey(seg) || !isPlainObject(cur)) return undefined;
    cur = cur[seg];
  }
  return cur;
};

const findByNodeId = (box: HTMLElement, sel: string, id: string): HTMLElement | null => {
  for (const n of box.querySelectorAll<HTMLElement>(sel)) if (n.getAttribute('data-node-id') === id) return n;
  return null;
};

/** Applies `UiPatch`es while preserving open `<imp-section>`/`<imp-tabs>` state, focus, and bridged props. */
export function applyDocPatches(box: HTMLElement, apply: (p: readonly UiPatch[]) => unknown, patches: readonly UiPatch[]): void {
  if (!patches.length) return;
  const openSecs = new Map<string, boolean>(), tabVals = new Map<string, string>();
  for (const s of box.querySelectorAll<HTMLElement>('imp-section[data-node-id]')) {
    openSecs.set(s.getAttribute('data-node-id')!, s.hasAttribute('open'));
  }
  for (const t of box.querySelectorAll<HTMLElement>('imp-tabs[data-node-id]')) {
    const v = (t as HTMLElement & { value?: string }).value ?? t.getAttribute('value');
    if (v) tabVals.set(t.getAttribute('data-node-id')!, v);
  }
  const active = box.ownerDocument.activeElement;
  const focusHost = active && box.contains(active) ? active.closest<HTMLElement>('[data-node-id]')?.getAttribute('data-node-id') : null;
  const isInp = (x: unknown): x is HTMLInputElement => typeof HTMLInputElement !== 'undefined' && x instanceof HTMLInputElement;
  const inp = isInp(active) ? { s: active.selectionStart, e: active.selectionEnd } : null;
  apply(patches);
  for (const [id, open] of openSecs) {
    const s = findByNodeId(box, 'imp-section[data-node-id]', id);
    if (s) setBoolAttr(s, 'open', open);
  }
  for (const [id, val] of tabVals) {
    const t = findByNodeId(box, 'imp-tabs[data-node-id]', id) as (HTMLElement & { value?: string }) | null;
    if (t && t.value !== val) t.value = val;
  }
  syncDocContent(box);
  if (focusHost) {
    const host = findByNodeId(box, '[data-node-id]', focusHost);
    const target = (inp ? host?.querySelector<HTMLInputElement>('input') : null) ?? host;
    target?.focus({ preventScroll: true });
    if (inp && isInp(target) && inp.s !== null) {
      try { target.setSelectionRange(inp.s, inp.e ?? inp.s); } catch { /* non-text input */ }
    }
  }
}

/** Collects `form.set` (`src_*`) and static `imp-kpi` `value` patches from a refreshed `UiDocument`. */
export function buildRpcRefreshPatches(next: UiDocument, prev?: UiDocument): UiPatch[] {
  const patches: UiPatch[] = [];
  for (const [k, f] of Object.entries(next.form ?? {})) {
    if (!k.startsWith('src_') || isProtoKey(k)) continue;
    if (prev?.form?.[k] && JSON.stringify(prev.form[k]!.default) === JSON.stringify(f.default)) continue;
    patches.push({ op: 'form.set', key: k, value: f.default });
  }
  const kpis = (d?: UiDocument): Map<string, JsonValue> => {
    const m = new Map<string, JsonValue>();
    const walk = (n: unknown): void => {
      if (!isPlainObject(n)) return;
      if (n['tag'] === 'imp-kpi' && typeof n['id'] === 'string' && isPlainObject(n['props'])) {
        const v = n['props']['value'];
        if (v !== undefined && !isPlainObject(v)) m.set(n['id'], v as JsonValue);
      }
      if (Array.isArray(n['children'])) for (const c of n['children']) walk(c);
    };
    if (d) { walk(d.root); for (const n of d.nodes ?? []) walk(n); }
    return m;
  };
  const oldK = kpis(prev);
  for (const [id, v] of kpis(next)) {
    if (oldK.get(id) !== v) patches.push({ op: 'node.props', id, props: { value: v } });
  }
  return patches;
}

/** Wires `imp-table` / `imp-list` `[data-select-as]` clicks into `form.selected` for split-detail `kv` atoms. */
export function bindDocSelection(
  box: HTMLElement, apply: (p: readonly UiPatch[]) => unknown, getForm: () => UiDocument['form'], signal: AbortSignal,
): void {
  let lastKey = '';
  const pick = (host: HTMLElement, key: string | undefined, rowKey: string, rows: unknown): void => {
    const list = Array.isArray(rows) ? rows : (isPlainObject(rows) && Array.isArray(rows['items']) ? rows['items'] : []);
    const row = key ? list.find((r) => isPlainObject(r) && String(readPath(r, rowKey) ?? '') === key) : undefined;
    const tag = `${host.getAttribute('data-node-id') ?? ''}:${key ?? ''}`;
    if (tag === lastKey) return;
    lastKey = tag;
    applyDocPatches(box, apply, [{ op: 'form.set', key: 'selected', value: (isPlainObject(row) ? row : {}) as JsonValue }]);
    const nid = host.getAttribute('data-node-id');
    if (nid && key) {
      const next = findByNodeId(box, 'imp-table[data-node-id]', nid) as (HTMLElement & { selectedKeys?: readonly string[] }) | null;
      if (next) next.selectedKeys = [key];
    }
  };
  box.addEventListener('imp-select', (ev) => {
    const tbl = (ev.target as Element | null)?.closest<HTMLElement>('imp-table[data-select-as]');
    if (!tbl || !box.contains(tbl)) return;
    const keys = (ev as CustomEvent<{ keys?: readonly string[] }>).detail?.keys;
    const rows = (tbl as HTMLElement & { rows?: unknown }).rows;
    pick(tbl, keys?.[0], tbl.getAttribute('row-key') || 'id', rows);
  }, { signal });
  box.addEventListener('click', (ev) => {
    const rowEl = (ev.target as Element | null)?.closest<HTMLElement>('imp-list[data-select-as] imp-row[data-row-key]');
    const listEl = rowEl?.closest<HTMLElement>('imp-list[data-select-as]');
    if (!rowEl || !listEl || !box.contains(listEl)) return;
    const src = listEl.getAttribute('data-source') ?? '';
    const formRows = getForm()?.[`src_${src}`]?.default;
    pick(listEl, rowEl.getAttribute('data-row-key') ?? undefined, listEl.getAttribute('data-row-key') || 'id', formRows);
  }, { signal });
}
