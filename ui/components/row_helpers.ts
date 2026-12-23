// Reusable incremental-disclosure helpers for `<imp-row data-disclosure>` (styled in `./row.css`).
// Keeps the host non-interactive with strictly sibling, non-overlapping toggle, open link, and
// `presence()`-driven detail region so expand/collapse, navigation, and text selection never collide.

import { isSafeUrl } from '../core/format';
import { type SubscribableSignal, presence } from '../core/motion';
import { type IconName, defineIcon } from './icon';
import type { ImpRow } from './row';

const INTERACTIVE_SEL =
  'a[href],button,input,textarea,select,summary,[role="button"],[role="link"],' +
  '[contenteditable=""]:not([contenteditable="false"]),[contenteditable="true"]';
const DRAG_SLOP_PX = 6;
let disclosureSeq = 0;

/** Keyed, scope-aware expanded-row set that survives live refreshes and prunes/resets cleanly. */
export interface DisclosureState {
  readonly scope: string;
  readonly size: number;
  isOpen(key: string): boolean;
  set(key: string, open: boolean): boolean;
  toggle(key: string): boolean;
  prune(activeKeys: ReadonlySet<string>): number;
  /** Clears expanded keys when `nextScope` differs from the current scope (or unconditionally when omitted). */
  reset(nextScope?: string): boolean;
  keys(): readonly string[];
}

/** Creates a keyed `DisclosureState` tracker for incremental-disclosure row lists. */
export function createDisclosureState(initialScope = ''): DisclosureState {
  const open = new Set<string>();
  let scope = initialScope;
  return {
    get scope(): string { return scope; },
    get size(): number { return open.size; },
    isOpen: (key) => open.has(key),
    set(key, next) {
      if (!key) return false;
      if (next) {
        if (open.has(key)) return false;
        open.add(key);
        return true;
      }
      return open.delete(key);
    },
    toggle(key) {
      if (!key) return false;
      if (open.has(key)) { open.delete(key); return false; }
      open.add(key);
      return true;
    },
    prune(activeKeys) {
      let removed = 0;
      for (const k of open) {
        if (!activeKeys.has(k)) { open.delete(k); removed++; }
      }
      return removed;
    },
    reset(nextScope) {
      if (nextScope !== undefined && nextScope === scope) return false;
      if (nextScope !== undefined) scope = nextScope;
      else scope = '';
      open.clear();
      return true;
    },
    keys: () => Array.from(open),
  };
}

function containsNode(root: Node | null | undefined, target: unknown): boolean {
  if (!root || !target || typeof target !== 'object') return false;
  if (root === target) return true;
  if (typeof root.contains === 'function') {
    try { return root.contains(target as Node); } catch { return false; }
  }
  let cur = (target as { parentNode?: unknown }).parentNode;
  while (cur && typeof cur === 'object') {
    if (cur === root) return true;
    cur = (cur as { parentNode?: unknown }).parentNode;
  }
  return false;
}

/** Returns `true` when a non-collapsed text selection intersects `scope` (or the document if omitted). */
export function hasActiveTextSelection(doc: Document | null | undefined, scope?: Node | null): boolean {
  const sel = doc?.defaultView?.getSelection?.();
  if (!sel || sel.isCollapsed) return false;
  if (!String(sel).trim()) return false;
  if (!scope) return true;
  if (typeof sel.containsNode === 'function') {
    try { return sel.containsNode(scope, true); } catch { /* fall through */ }
  }
  return containsNode(scope, sel.anchorNode) || containsNode(scope, sel.focusNode);
}

/** Reconciles direct children in place without wiping unchanged nodes or dropping descendant focus. */
export function reconcileDisclosureChildren(
  parent: HTMLElement,
  desired: readonly HTMLElement[],
  doc?: Document | null,
): void {
  const keep = new Set<HTMLElement>(desired);
  for (const child of Array.from(parent.children) as HTMLElement[]) {
    if (!keep.has(child)) child.remove();
  }
  const active = (doc ?? parent.ownerDocument)?.activeElement as HTMLElement | null | undefined;
  for (let i = 0; i < desired.length; i++) {
    const node = desired[i]!;
    const cur = parent.children[i] ?? null;
    if (cur === node) continue;
    const restore = active && containsNode(node, active) ? active : null;
    parent.insertBefore(node, cur);
    if (restore && typeof restore.focus === 'function') restore.focus({ preventScroll: true });
  }
}

function isModifiedClick(ev: {
  readonly metaKey?: boolean;
  readonly ctrlKey?: boolean;
  readonly shiftKey?: boolean;
  readonly altKey?: boolean;
  readonly button?: number;
}): boolean {
  return Boolean(
    ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey
    || (typeof ev.button === 'number' && ev.button !== 0),
  );
}

function makeBoolCell(initial: boolean): {
  readonly sig: SubscribableSignal<boolean>;
  write(next: boolean): void;
} {
  let value = initial;
  const subs = new Set<(v: boolean) => void>();
  return {
    sig: {
      get value(): boolean { return value; },
      peek: () => value,
      subscribe(fn) { subs.add(fn); return () => { subs.delete(fn); }; },
    },
    write(next) {
      if (value === next) return;
      value = next;
      for (const fn of subs) fn(next);
    },
  };
}

function makeSmallIcon(doc: Document, name: string, part?: string): HTMLElement {
  const ic = doc.createElement('imp-icon');
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  ic.setAttribute('aria-hidden', 'true');
  if (part) ic.dataset['part'] = part;
  return ic;
}

function setAttrIf(el: HTMLElement, name: string, value: string): void {
  if (el.getAttribute(name) !== value) el.setAttribute(name, value);
}

/** Options passed once when attaching incremental-disclosure controls to an `<imp-row>`. */
export interface RowDisclosureOptions {
  readonly doc: Document;
  readonly signal: AbortSignal;
  readonly onToggle: (nextOpen: boolean) => void;
  readonly onOpen?: () => void;
  readonly idPrefix?: string;
}

/** Per-render state synced onto an attached `<imp-row data-disclosure>` without recreating DOM. */
export interface RowDisclosureSync {
  readonly label: string;
  readonly expandable: boolean;
  readonly expanded: boolean;
  readonly href?: string | null;
  readonly openLabel?: string;
  readonly openTitle?: string;
  readonly toggleLabel?: string;
}

/** Handle returned by `attachRowDisclosure`. */
export interface RowDisclosureHandle {
  readonly row: ImpRow;
  readonly toggle: HTMLButtonElement;
  readonly openLink: HTMLAnchorElement;
  readonly panel: HTMLDivElement;
  readonly body: HTMLDivElement;
  sync(state: RowDisclosureSync): void;
  /** Keeps the disclosure panel last in DOM/tab order after `ImpRow` connects and appends `[data-part="body"]`. */
  ensureOrder(): void;
  dispose(): void;
}

/**
 * Attaches non-nested, sibling disclosure (`<button aria-expanded>` + `presence()` `role="region"`
 * panel) and optional canonical navigation (`<a href>`) controls to an `<imp-row>`.
 */
export function attachRowDisclosure(row: ImpRow, opts: RowDisclosureOptions): RowDisclosureHandle {
  defineIcon();
  const { doc } = opts;
  const uid = `${opts.idPrefix || 'imp-rd'}-${++disclosureSeq}`;
  const ac = new AbortController();
  const sig = ac.signal;
  const onParentAbort = (): void => ac.abort();
  if (opts.signal.aborted) ac.abort();
  else opts.signal.addEventListener('abort', onParentAbort, { once: true });

  row.interactive = false;
  row.dataset['disclosure'] = '';
  row.removeAttribute('aria-label');

  const toggle = doc.createElement('button');
  toggle.type = 'button';
  toggle.id = `${uid}-toggle`;
  toggle.dataset['part'] = 'disclosure-toggle';
  toggle.dataset['action'] = 'toggle-detail';
  toggle.setAttribute('aria-expanded', 'false');
  toggle.appendChild(makeSmallIcon(doc, 'chevron-right', 'disclosure-chevron'));

  const panel = doc.createElement('div');
  panel.id = `${uid}-panel`;
  panel.dataset['part'] = 'disclosure-panel';
  panel.setAttribute('role', 'region');
  panel.setAttribute('aria-labelledby', toggle.id);
  panel.hidden = true;
  panel.inert = true;
  panel.dataset['state'] = 'closed';
  toggle.setAttribute('aria-controls', panel.id);

  const body = doc.createElement('div');
  body.dataset['part'] = 'disclosure-body';
  panel.appendChild(body);

  const openLink = doc.createElement('a');
  openLink.dataset['part'] = 'disclosure-open';
  openLink.dataset['action'] = 'open-row';
  openLink.setAttribute('draggable', 'false');

  const cue = doc.createElement('span');
  cue.dataset['part'] = 'disclosure-cue';
  cue.setAttribute('aria-hidden', 'true');
  cue.appendChild(makeSmallIcon(doc, 'arrow-right'));

  const openCell = makeBoolCell(false);
  const usePresence = Boolean(
    (panel as { style?: unknown }).style
    && (panel as { ownerDocument?: unknown }).ownerDocument,
  );
  if (usePresence) {
    presence(panel, openCell.sig, { keepAlive: true, signal: sig });
  }

  let expandable = false;
  let expanded = false;
  let safeHref = '';
  let downPt: { x: number; y: number } | null = null;
  let dragged = false;

  const setPanelOpen = (next: boolean): void => {
    if (usePresence) {
      openCell.write(next);
    } else {
      panel.hidden = !next;
      panel.inert = !next;
      panel.dataset['state'] = next ? 'open' : 'closed';
    }
  };

  const triggerOpen = (): void => {
    if (!safeHref || sig.aborted) return;
    if (opts.onOpen) opts.onOpen();
    else openLink.click();
  };

  toggle.addEventListener('click', (ev?: MouseEvent) => {
    ev?.stopPropagation?.();
    if (!expandable || sig.aborted) return;
    opts.onToggle(!expanded);
  }, { signal: sig });

  openLink.addEventListener('click', (ev?: MouseEvent) => {
    ev?.stopPropagation?.();
    if (!safeHref || sig.aborted) { ev?.preventDefault?.(); return; }
    if (hasActiveTextSelection(doc, row)) { ev?.preventDefault?.(); return; }
    if (ev && isModifiedClick(ev)) return;
    if (opts.onOpen) {
      ev?.preventDefault?.();
      opts.onOpen();
    }
  }, { signal: sig });

  openLink.addEventListener('keydown', (ev?: KeyboardEvent) => {
    if (!ev || (ev.key !== ' ' && ev.key !== 'Spacebar')) return;
    if (!safeHref || sig.aborted) return;
    ev.stopPropagation?.();
    ev.preventDefault?.();
    triggerOpen();
  }, { signal: sig });

  row.addEventListener('pointerdown', (ev?: PointerEvent) => {
    dragged = false;
    if (!ev || typeof ev.clientX !== 'number' || typeof ev.clientY !== 'number') { downPt = null; return; }
    downPt = { x: ev.clientX, y: ev.clientY };
  }, { passive: true, signal: sig });

  row.addEventListener('pointerup', (ev?: PointerEvent) => {
    if (downPt && ev && typeof ev.clientX === 'number' && typeof ev.clientY === 'number') {
      dragged = Math.hypot(ev.clientX - downPt.x, ev.clientY - downPt.y) > DRAG_SLOP_PX;
    }
    downPt = null;
  }, { passive: true, signal: sig });

  row.addEventListener('click', (ev?: MouseEvent) => {
    const wasDragged = dragged;
    dragged = false;
    if (!safeHref || !opts.onOpen || sig.aborted) return;
    const target = ev?.target;
    if (target && target !== row) {
      if (containsNode(toggle, target) || containsNode(panel, target) || containsNode(openLink, target)) return;
      const closest = (target as { closest?: (s: string) => Element | null }).closest;
      if (typeof closest === 'function') {
        const hit = closest.call(target, INTERACTIVE_SEL);
        if (hit && hit !== row && containsNode(row, hit)) return;
      }
    }
    if (wasDragged || hasActiveTextSelection(doc, row)) return;
    if (ev && isModifiedClick(ev)) {
      if (ev.button === 0 && (ev.metaKey || ev.ctrlKey || ev.shiftKey)) {
        doc.defaultView?.open?.(safeHref, '_blank', 'noopener,noreferrer');
      }
      return;
    }
    opts.onOpen();
  }, { signal: sig });

  const ensureOrder = (): void => {
    const active = doc.activeElement;
    if (expandable && toggle.parentNode === row && row.children[0] !== toggle && !containsNode(toggle, active)) {
      row.insertBefore(toggle, row.children[0] ?? null);
    }
    if (safeHref && openLink.parentNode === row) {
      const wantIdx = expandable && toggle.parentNode === row ? 1 : 0;
      if (row.children[wantIdx] !== openLink && !containsNode(openLink, active)) {
        row.insertBefore(openLink, row.children[wantIdx] ?? null);
      }
    }
    if (expandable && panel.parentNode === row) {
      const last = row.children[row.children.length - 1];
      if (last !== panel && !containsNode(panel, active)) row.appendChild(panel);
    }
  };

  const sync = (state: RowDisclosureSync): void => {
    if (row.interactive) row.interactive = false;
    const label = state.label.trim() || 'item';
    const nextExpandable = Boolean(state.expandable);
    const nextExpanded = nextExpandable && Boolean(state.expanded);
    const rawHref = typeof state.href === 'string' ? state.href.trim() : '';
    const nextHref = rawHref && isSafeUrl(rawHref) ? rawHref : '';

    expandable = nextExpandable;
    expanded = nextExpanded;
    safeHref = nextHref;

    if (nextExpandable) {
      row.dataset['expandable'] = '';
      if (nextExpanded) row.dataset['expanded'] = '';
      else delete row.dataset['expanded'];
      if (toggle.parentNode !== row) row.insertBefore(toggle, row.children[0] ?? null);
      if (panel.parentNode !== row) row.appendChild(panel);
      setAttrIf(toggle, 'aria-expanded', nextExpanded ? 'true' : 'false');
      setAttrIf(toggle, 'aria-label', state.toggleLabel?.trim() || `Details for ${label}`);
      const tip = nextExpanded ? 'Collapse details' : 'Expand details';
      if (toggle.title !== tip) toggle.title = tip;
      setPanelOpen(nextExpanded);
    } else {
      delete row.dataset['expandable'];
      delete row.dataset['expanded'];
      setAttrIf(toggle, 'aria-expanded', 'false');
      setPanelOpen(false);
      if (toggle.parentNode === row) toggle.remove();
      if (panel.parentNode === row) panel.remove();
    }

    if (nextHref) {
      row.dataset['navigable'] = '';
      setAttrIf(openLink, 'href', nextHref);
      setAttrIf(openLink, 'aria-label', state.openLabel?.trim() || `Open ${label}`);
      const oTip = state.openTitle?.trim() ?? '';
      if (openLink.title !== oTip) openLink.title = oTip;
      if (openLink.parentNode !== row) {
        const ref = nextExpandable && toggle.parentNode === row ? (row.children[1] ?? null) : (row.children[0] ?? null);
        row.insertBefore(openLink, ref);
      }
      if (cue.parentNode !== row) {
        row.insertBefore(cue, panel.parentNode === row ? panel : null);
      }
    } else {
      delete row.dataset['navigable'];
      openLink.removeAttribute('href');
      openLink.removeAttribute('aria-label');
      if (openLink.parentNode === row) openLink.remove();
      if (cue.parentNode === row) cue.remove();
    }
    ensureOrder();
  };

  const dispose = (): void => {
    opts.signal.removeEventListener('abort', onParentAbort);
    ac.abort();
  };

  return { row, toggle, openLink, panel, body, sync, ensureOrder, dispose };
}

/** Semantic callout banner inside a disclosure drawer. */
export interface DisclosureBanner {
  readonly tone: 'warn' | 'danger' | 'info' | 'neutral';
  readonly text: string;
}

/** Key/value metadata entry rendered inside `[data-part="disclosure-kv"]`. */
export interface DisclosureField<T> {
  readonly key: string;
  readonly label: string;
  readonly value: string;
  readonly mono?: boolean;
  readonly href?: string | null;
  readonly target?: T | null;
  readonly rich?: boolean;
  readonly richKey?: string;
}

/** Checklist line rendered inside `[data-part="disclosure-list"]`. */
export interface DisclosureCheckItem {
  readonly state: 'done' | 'active' | 'todo' | 'more';
  readonly text: string;
}

/** Linked or plain related entry rendered inside `[data-part="disclosure-list"]`. */
export interface DisclosureSubItem<T> {
  readonly key: string;
  readonly label: string;
  readonly meta?: string;
  readonly href?: string | null;
  readonly target?: T | null;
}

/** Action link chip rendered inside `[data-part="disclosure-actions"]`. */
export interface DisclosureAction<T> {
  readonly key: string;
  readonly label: string;
  readonly icon: IconName;
  readonly href: string;
  readonly target: T;
  readonly action?: string;
}

/** Structured, domain-free content synced into an expanded `<imp-row data-disclosure>` drawer. */
export interface DisclosureBodySpec<T> {
  readonly banner?: DisclosureBanner;
  readonly prose?: string;
  readonly fields: readonly DisclosureField<T>[];
  readonly checklistLabel?: string;
  readonly checklist?: readonly DisclosureCheckItem[];
  readonly itemsLabel?: string;
  readonly items?: readonly DisclosureSubItem<T>[];
  readonly actions?: readonly DisclosureAction<T>[];
}

/** Keyed in-place structured drawer renderer returned by `createDisclosureBody`. */
export interface DisclosureBodyHandle<T> {
  update(spec: DisclosureBodySpec<T>): void;
}

const CHECK_GLYPH: Readonly<Record<DisclosureCheckItem['state'], string>> = {
  done: '\u2713', active: '\u25d0', todo: '\u25cb', more: '\u2026',
};

function setTextIf(el: HTMLElement, next: string): void {
  if (el.textContent !== next) el.textContent = next;
}

function setHiddenIf(el: HTMLElement, next: boolean): void {
  if (el.hidden !== next) el.hidden = next;
}

function bindDisclosureAnchor<T>(
  doc: Document,
  a: HTMLAnchorElement,
  getTarget: () => T | null,
  onNavigate: (target: T) => void,
  sig: AbortSignal,
): void {
  a.addEventListener('click', (ev?: MouseEvent) => {
    ev?.stopPropagation?.();
    const target = getTarget();
    if (target === null || sig.aborted) { ev?.preventDefault?.(); return; }
    if (hasActiveTextSelection(doc, a)) { ev?.preventDefault?.(); return; }
    if (ev && isModifiedClick(ev)) return;
    ev?.preventDefault?.();
    onNavigate(target);
  }, { signal: sig });
  a.addEventListener('keydown', (ev?: KeyboardEvent) => {
    if (!ev || (ev.key !== ' ' && ev.key !== 'Spacebar')) return;
    const target = getTarget();
    if (target === null || sig.aborted) return;
    ev.stopPropagation?.();
    ev.preventDefault?.();
    onNavigate(target);
  }, { signal: sig });
}

interface KvEntry<T> {
  readonly dt: HTMLElement;
  readonly dd: HTMLElement;
  link: HTMLAnchorElement | null;
  target: T | null;
  sig: string;
}

interface SubEntry<T> {
  readonly li: HTMLLIElement;
  readonly link: HTMLAnchorElement;
  readonly text: HTMLSpanElement;
  readonly meta: HTMLSpanElement;
  target: T | null;
  sig: string;
}

interface ActEntry<T> {
  readonly a: HTMLAnchorElement;
  readonly icon: HTMLElement;
  readonly label: HTMLSpanElement;
  target: T;
  sig: string;
}

/**
 * Mounts a keyed, in-place structured drawer renderer (banner, prose, KV grid, checklist,
 * related items, and action links) inside `handle.body` using `row.css` `data-part` styles.
 */
export function createDisclosureBody<T>(
  doc: Document,
  body: HTMLElement,
  opts: {
    readonly signal: AbortSignal;
    readonly onNavigate: (target: T) => void;
    readonly renderRichText?: (el: HTMLElement, text: string) => void;
  },
): DisclosureBodyHandle<T> {
  defineIcon();
  const { signal: sig, onNavigate, renderRichText } = opts;
  const mkPart = <K extends keyof HTMLElementTagNameMap>(tag: K, part: string): HTMLElementTagNameMap[K] => {
    const el = doc.createElement(tag);
    el.dataset['part'] = part;
    return el;
  };
  const writeRich = (el: HTMLElement, text: string): void => {
    if (renderRichText) renderRichText(el, text);
    else setTextIf(el, text);
  };

  const banner = mkPart('p', 'disclosure-banner');
  const prose = mkPart('div', 'disclosure-prose');
  const kv = mkPart('dl', 'disclosure-kv');
  const checkGroup = mkPart('div', 'disclosure-group');
  const checkLabel = mkPart('div', 'disclosure-label');
  const checkList = mkPart('ul', 'disclosure-list');
  checkGroup.append(checkLabel, checkList);
  const itemGroup = mkPart('div', 'disclosure-group');
  const itemLabel = mkPart('div', 'disclosure-label');
  const itemList = mkPart('ul', 'disclosure-list');
  itemGroup.append(itemLabel, itemList);
  const actions = mkPart('div', 'disclosure-actions');
  body.append(banner, prose, kv, checkGroup, itemGroup, actions);

  const kvSlots = new Map<string, KvEntry<T>>();
  const checkEls: HTMLLIElement[] = [];
  const itemSlots = new Map<string, SubEntry<T>>();
  const actSlots = new Map<string, ActEntry<T>>();

  const update = (spec: DisclosureBodySpec<T>): void => {
    setHiddenIf(banner, !spec.banner);
    if (spec.banner) {
      if (banner.dataset['tone'] !== spec.banner.tone) banner.dataset['tone'] = spec.banner.tone;
      writeRich(banner, spec.banner.text);
    }
    setHiddenIf(prose, !spec.prose);
    if (spec.prose) writeRich(prose, spec.prose);

    const kvNodes: HTMLElement[] = [];
    const kvSeen = new Set<string>();
    for (const f of spec.fields) {
      if (!f.value) continue;
      kvSeen.add(f.key);
      const href = f.href && isSafeUrl(f.href) ? f.href : '';
      const fSig = `${f.label}\0${f.value}\0${f.mono ? 1 : 0}\0${href}\0${f.rich ? (f.richKey ?? '1') : ''}`;
      let ks = kvSlots.get(f.key);
      if (!ks) {
        const dt = doc.createElement('dt');
        const dd = doc.createElement('dd');
        dd.dataset['field'] = f.key;
        ks = { dt, dd, link: null, target: null, sig: '' };
        kvSlots.set(f.key, ks);
      }
      ks.target = href ? (f.target ?? null) : null;
      if (ks.sig !== fSig) {
        ks.sig = fSig;
        setTextIf(ks.dt, f.label);
        if (f.mono) ks.dd.dataset['mono'] = '';
        else delete ks.dd.dataset['mono'];
        if (href) {
          if (!ks.link) {
            const a = mkPart('a', 'disclosure-item-link');
            const ref = ks;
            bindDisclosureAnchor(doc, a, () => ref.target, onNavigate, sig);
            ks.link = a;
          }
          setAttrIf(ks.link, 'href', href);
          setTextIf(ks.link, f.value);
          if (ks.dd.children.length !== 1 || ks.dd.children[0] !== ks.link) {
            delete ks.dd.dataset['raw'];
            ks.dd.replaceChildren(ks.link);
          }
        } else if (f.rich && renderRichText) {
          if (ks.link?.parentNode === ks.dd) { ks.dd.replaceChildren(); delete ks.dd.dataset['raw']; }
          renderRichText(ks.dd, f.value);
        } else {
          delete ks.dd.dataset['raw'];
          if (ks.dd.children.length > 0) ks.dd.replaceChildren();
          setTextIf(ks.dd, f.value);
        }
      }
      kvNodes.push(ks.dt, ks.dd);
    }
    for (const k of kvSlots.keys()) if (!kvSeen.has(k)) kvSlots.delete(k);
    reconcileDisclosureChildren(kv, kvNodes, doc);
    setHiddenIf(kv, kvNodes.length === 0);

    const checks = spec.checklist ?? [];
    setHiddenIf(checkGroup, checks.length === 0);
    if (checks.length > 0) {
      setTextIf(checkLabel, spec.checklistLabel || 'Checklist');
      const want: HTMLLIElement[] = [];
      for (let i = 0; i < checks.length; i++) {
        const ch = checks[i]!;
        let li = checkEls[i];
        if (!li) {
          li = doc.createElement('li');
          const mark = mkPart('span', 'disclosure-marker');
          mark.setAttribute('aria-hidden', 'true');
          li.append(mark, doc.createElement('span'));
          checkEls.push(li);
        }
        if (li.dataset['state'] !== ch.state) li.dataset['state'] = ch.state;
        setTextIf(li.children[0] as HTMLElement, CHECK_GLYPH[ch.state]);
        setTextIf(li.children[1] as HTMLElement, ch.text);
        want.push(li);
      }
      reconcileDisclosureChildren(checkList, want, doc);
    }

    const items = spec.items ?? [];
    setHiddenIf(itemGroup, items.length === 0);
    if (items.length > 0) {
      setTextIf(itemLabel, spec.itemsLabel || 'Items');
      const want: HTMLLIElement[] = [];
      const seen = new Set<string>();
      for (const it of items) {
        seen.add(it.key);
        const href = it.href && isSafeUrl(it.href) ? it.href : '';
        const sSig = `${it.label}\0${it.meta ?? ''}\0${href}`;
        let ss = itemSlots.get(it.key);
        if (!ss) {
          const li = doc.createElement('li');
          const link = mkPart('a', 'disclosure-item-link');
          const text = doc.createElement('span');
          const meta = mkPart('span', 'disclosure-item-meta');
          const created: SubEntry<T> = { li, link, text, meta, target: null, sig: '' };
          bindDisclosureAnchor(doc, link, () => created.target, onNavigate, sig);
          itemSlots.set(it.key, created);
          ss = created;
        }
        ss.target = href ? (it.target ?? null) : null;
        if (ss.sig !== sSig) {
          ss.sig = sSig;
          const kids: HTMLElement[] = [];
          if (href) { setAttrIf(ss.link, 'href', href); setTextIf(ss.link, it.label); kids.push(ss.link); }
          else { setTextIf(ss.text, it.label); kids.push(ss.text); }
          if (it.meta) { setTextIf(ss.meta, it.meta); kids.push(ss.meta); }
          reconcileDisclosureChildren(ss.li, kids, doc);
        }
        want.push(ss.li);
      }
      for (const k of itemSlots.keys()) if (!seen.has(k)) itemSlots.delete(k);
      reconcileDisclosureChildren(itemList, want, doc);
    }

    const wantActs: HTMLElement[] = [];
    const actSeen = new Set<string>();
    for (const act of spec.actions ?? []) {
      if (!isSafeUrl(act.href)) continue;
      actSeen.add(act.key);
      const aSig = `${act.label}\0${act.icon}\0${act.href}\0${act.action ?? ''}`;
      let as = actSlots.get(act.key);
      if (!as) {
        const a = mkPart('a', 'disclosure-link');
        const icon = makeSmallIcon(doc, act.icon);
        const label = doc.createElement('span');
        a.append(icon, label);
        const created: ActEntry<T> = { a, icon, label, target: act.target, sig: '' };
        bindDisclosureAnchor(doc, a, () => created.target, onNavigate, sig);
        actSlots.set(act.key, created);
        as = created;
      }
      as.target = act.target;
      if (as.sig !== aSig) {
        as.sig = aSig;
        setAttrIf(as.a, 'href', act.href);
        if (act.action) as.a.dataset['action'] = act.action;
        else delete as.a.dataset['action'];
        setAttrIf(as.icon, 'name', act.icon);
        setTextIf(as.label, act.label);
      }
      wantActs.push(as.a);
    }
    for (const k of actSlots.keys()) if (!actSeen.has(k)) actSlots.delete(k);
    reconcileDisclosureChildren(actions, wantActs, doc);
    setHiddenIf(actions, wantActs.length === 0);
  };

  return { update };
}
