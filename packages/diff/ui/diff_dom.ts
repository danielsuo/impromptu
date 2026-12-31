// packages/diff/ui/diff_dom.ts — Keyed DOM reconciliation, @imp/components helpers, lazy CSS,
// draft persistence, prefetch health/intent wiring, keyboard/viewport/sync bindings, and drivable.

import { defineAvatar } from '@imp/components/avatar';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ButtonVariant, type ImpButton, defineButton } from '@imp/components/button';
import { defineCallout } from '@imp/components/callout';
import { defineCheckbox } from '@imp/components/checkbox';
import { defineChip } from '@imp/components/chip';
import '@imp/components/drawer';
import { moveChild } from '@imp/components/element';
import { defineFilterBox } from '@imp/components/filter_box';
import { type IconName, defineIcon, renderIconSvg } from '@imp/components/icon';
import { defineInput } from '@imp/components/input';
import { defineMarkdown } from '@imp/components/markdown';
import { defineMeter } from '@imp/components/meter';
import '@imp/components/popover';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import '@imp/components/sheet';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpSplit, defineSplit } from '@imp/components/split';
import { defineStateCard } from '@imp/components/state_card';
import { defineTabs } from '@imp/components/tabs';
import { defineTextarea } from '@imp/components/textarea';

import type { DiffViewMode, DiffViewSelection, ImpDiffView } from '@imp/components/diff_view';
import { isInHorizontalScroller } from '@imp/components/nav_stack';
import type { CommandContext, CommandSpec } from '@imp/core/dispatch';
import type { Capability, DoorClass } from '@imp/core/doors';
import { type DrivableHandle, attachDrivable } from '@imp/core/drivable';
import { hasOpenOverlay, isEditableElement, isRovingTypeaheadActive } from '@imp/core/focus';
import { isSafeUrl } from '@imp/core/format';
import { attachDrag, isInOsEdgeGuard } from '@imp/core/gesture';
import { createPlatformAdapter } from '@imp/core/host/platform';
import { type Signal, effect } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import type { DiffApiOptions, DiffDwellChannel, DiffPrefetchTarget, DiffPurgeReason } from './diff_api.js';
import {
  type ThreadIndex,
  type TourIndex,
  buildMultiHunkAnchor,
  formatAnchorLabel,
  hasChangeScheme,
  indexTour,
  makeClientOpId,
  nextSliceFilePaths,
  parseDiffRoute,
  parseDraftChunks,
  parseFocus,
  resolveActiveTab,
  resolveCanonicalChangeRef,
  serializeDraftChunks,
  shortChangeRef,
  sliceFilePaths,
} from './diff_model.js';
import {
  type AnchorSpan,
  type ChangeSnapshot,
  type ChangeTour,
  type CommentAnchor,
  type CommentStatus,
  type ComposerPublishState,
  DIFF_LOADING_DELAY_MS,
  DIFF_PREFETCH_MAX_SLICE_FILES,
  type DiffCallbacks,
  type DiffCommentView,
  type DiffCommitBadgeInfo,
  type DiffComposerState,
  type DiffDefaultTab,
  type DiffDraft,
  type DiffProgressView,
  type DiffReviewResp,
  type DiffRouteState,
  type DiffTab,
  type FileDiff,
  type ProviderDescribe,
} from './diff_types.js';
import type { DiffStoreDeltaEvent, DiffSubscribeStoreDelta, DiffWidgetHost } from './index.js';

let defined = false;

/** Registers all non-lazy `@imp/components` used by Diff Mode (idempotent). */
export function ensureDiffComponents(): void {
  if (defined || typeof customElements === 'undefined') return;
  defined = true;
  defineAvatar();
  defineBadge();
  defineButton();
  defineCallout();
  defineCheckbox();
  defineChip();
  defineFilterBox();
  defineIcon();
  defineInput();
  defineMarkdown();
  defineMeter();
  defineSelect();
  defineSkeleton();
  defineSplit();
  defineStateCard();
  defineTabs();
  defineTextarea();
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
  const fc = node.firstChild;
  if (fc && fc === node.lastChild && fc.nodeType === 3) {
    if (fc.nodeValue !== text) fc.nodeValue = text;
  } else if (node.textContent !== text) {
    node.textContent = text;
  }
}

export function setHidden(node: HTMLElement, on: boolean): void {
  if (node.hidden !== on) node.hidden = on;
}

/** Allows only safe absolute `http(s)://` URLs so schemeless external links never 404 on this origin. */
export function isSafeExternalUrl(url: string | null | undefined): url is string {
  return Boolean(url && /^https?:\/\//i.test(url.trim()) && isSafeUrl(url));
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

/** Reconciles `parent`'s children in place via `moveChild`, preserving mounted DOM & focus. */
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

export function mkIcon(doc: Document, name: IconName, size: 'sm' | 'md' = 'sm'): SVGSVGElement {
  return renderIconSvg(doc, name, size);
}

export function mkBadge(
  doc: Document,
  text: string,
  tone: BadgeTone = 'neutral',
  variant?: 'soft' | 'outline' | 'solid',
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('tone', tone);
  b.setAttribute('size', 'sm');
  if (variant) b.setAttribute('variant', variant);
  b.textContent = text;
  return b;
}

/** Creates a shared immediate (`0 ms`) Pending / Queued / Needs review `<imp-badge>`. */
export function mkCommitBadge(doc: Document, info: DiffCommitBadgeInfo): ImpBadge {
  const b = mkBadge(doc, info.badge.label, info.badge.tone);
  b.dataset['part'] = 'commit-badge';
  b.dataset['commitState'] = info.badge.state;
  b.dataset['opId'] = info.clientOpId;
  if (info.error) b.title = info.error;
  return b;
}

/** Updates an existing `<imp-badge>` in place with zero DOM churn or layout shift. */
export function syncCommitBadgeEl(b: ImpBadge, info: DiffCommitBadgeInfo | null | undefined): void {
  if (!info) {
    setHidden(b, true);
    setAttr(b, 'data-commit-state', null);
    setAttr(b, 'data-op-id', null);
    return;
  }
  setHidden(b, false);
  setAttr(b, 'tone', info.badge.tone);
  setAttr(b, 'data-commit-state', info.badge.state);
  setAttr(b, 'data-op-id', info.clientOpId);
  setText(b, info.badge.label);
  b.title = info.error ?? '';
}

/** Picks the highest-severity commit badge across a set of reviewed hashes. */
export function pickProgressBadge(
  hashes: readonly string[],
  map: ReadonlyMap<string, DiffCommitBadgeInfo> | undefined,
): DiffCommitBadgeInfo | null {
  if (!map?.size || !hashes.length) return null;
  const rank = { pending: 1, queued: 2, review: 3 } as const;
  let best: DiffCommitBadgeInfo | null = null;
  for (const h of hashes) {
    const info = map.get(h);
    if (info && (!best || rank[info.badge.state] > rank[best.badge.state])) best = info;
  }
  return best;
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
    readonly icon?: IconName;
    readonly iconOnly?: boolean;
    readonly onAction: () => void;
  },
): ImpButton {
  const b = doc.createElement('imp-button') as ImpButton;
  b.setAttribute('variant', opts.variant ?? 'secondary');
  b.setAttribute('size', opts.size ?? 'sm');
  if (opts.action) b.dataset['action'] = opts.action;
  if (opts.part) b.dataset['part'] = opts.part;
  if (opts.ariaLabel) b.setAttribute('aria-label', opts.ariaLabel);
  if (opts.iconOnly) b.setAttribute('icon-only', '');
  if (opts.icon) {
    const ic = mkIcon(doc, opts.icon, 'sm');
    if (!opts.iconOnly) ic.setAttribute('data-slot', 'leading');
    b.appendChild(ic);
  }
  if (!opts.iconOnly && label) {
    const sp = el(doc, 'span', 'df-btn-label', label);
    b.appendChild(sp);
  }
  b.addEventListener('imp-action', () => opts.onAction());
  return b;
}

export function setButtonLabel(btn: HTMLElement, label: string): void {
  const sp = btn.querySelector(':scope > .df-btn-label');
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

export function mkDelta(doc: Document, added: number, deleted: number): HTMLSpanElement {
  const wrap = el(doc, 'span', 'df-delta');
  const add = el(doc, 'span', 'df-add', `+${added}`);
  const del = el(doc, 'span', 'df-del', `-${deleted}`);
  wrap.append(add, del);
  return wrap;
}

export function syncDelta(wrap: HTMLElement, added: number, deleted: number): void {
  const a = wrap.firstChild;
  const d = wrap.lastChild;
  if (a) setText(a, `+${added}`);
  if (d && d !== a) setText(d, `-${deleted}`);
}

export function mkSkeleton(doc: Document, lines: number): HTMLElement {
  const sk = doc.createElement('imp-skeleton');
  sk.setAttribute('lines', String(lines));
  sk.setAttribute('delay', String(DIFF_LOADING_DELAY_MS));
  return sk;
}

/** Mounts a single delayed `<imp-skeleton>` only once `visible` is true (quiet during 0-120 ms). */
export function syncDelayedSkeleton(host: HTMLElement, lines: number, visible: boolean): void {
  if (!visible) {
    if (host.firstChild) syncChildren(host, []);
    return;
  }
  const cur = host.firstElementChild;
  if (cur?.tagName === 'IMP-SKELETON' && host.childNodes.length === 1) {
    setAttr(cur, 'lines', String(lines));
    return;
  }
  syncChildren(host, [mkSkeleton(host.ownerDocument, lines)]);
}

/** Moves keyboard focus across a vertical list of items (step `-1`/`1`, `home`, or `end`). */
export function stepListNav(container: HTMLElement, selector: string, step: -1 | 1 | 'home' | 'end'): boolean {
  const items = Array.from(container.querySelectorAll<HTMLElement>(selector));
  if (!items.length) return false;
  const active = container.ownerDocument.activeElement;
  const idx = items.findIndex((it) => it === active || (typeof Node !== 'undefined' && active instanceof Node && it.contains(active)));
  const next = step === 'home' ? 0
    : step === 'end' ? items.length - 1
    : idx < 0 ? (step > 0 ? 0 : items.length - 1)
    : Math.max(0, Math.min(items.length - 1, idx + step));
  items[next]?.focus();
  return true;
}

export function handleListNavKey(ev: KeyboardEvent, container: HTMLElement, selector: string): boolean {
  if (ev.defaultPrevented || ev.isComposing || ev.ctrlKey || ev.metaKey || ev.altKey) return false;
  const k = ev.key;
  const step = k === 'ArrowDown' ? 1 : k === 'ArrowUp' ? -1 : k === 'Home' ? 'home' : k === 'End' ? 'end' : null;
  if (step === null || !stepListNav(container, selector, step)) return false;
  ev.preventDefault();
  return true;
}

const cssEsc = (s: string): string => (typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(s) : s.replace(/["\\]/g, '\\$&'));

export function applyDiffFocus(
  page: HTMLElement,
  focus: string,
  tab: DiffTab,
  tIdx: TourIndex,
  activeHunkId: string,
  activeSliceId: string,
  findDv: (tab: DiffTab, path: string, hunkId: string, sliceId?: string) => ImpDiffView | null,
): { readonly done: boolean; readonly commentId?: string } {
  const pf = parseFocus(focus);
  if (!pf) return { done: true };
  if (pf.kind === 'comment') {
    const node = page.querySelector<HTMLElement>(`[data-comment-id="${cssEsc(pf.commentId)}"]`);
    if (!node) return { done: false };
    node.scrollIntoView({ block: 'center' });
    return { done: true, commentId: pf.commentId };
  }
  if (pf.kind === 'hunk') {
    const f = tIdx.hunkToFile.get(pf.hunkId);
    if (!f) return { done: true };
    const dv = findDv(tab, f.path, pf.hunkId, tIdx.hunkToSlice.get(pf.hunkId)?.slice_id);
    if (!dv || !dv.focusHunk(pf.hunkId)) return { done: false };
    dv.scrollIntoView({ block: 'nearest' });
    return { done: true };
  }
  const dv = findDv(tab, pf.path, activeHunkId, activeSliceId);
  if (pf.start && dv) { dv.scrollToLine(pf.start, pf.side ?? 'new'); return { done: true }; }
  if (!pf.start) {
    const card = page.querySelector<HTMLElement>(`[data-file-path="${cssEsc(pf.path)}"]`);
    if (card) { card.scrollIntoView({ block: 'start' }); return { done: true }; }
  }
  return { done: false };
}

export function seedSnapshotFocus(
  snap: ChangeSnapshot,
  focus: string,
  expandedFiles: Map<string, boolean>,
): { readonly path: string; readonly hunkId: string } {
  let path = snap.files[0]?.path ?? '';
  let hunkId = snap.files[0]?.hunk_ids[0] ?? '';
  const pf = parseFocus(focus);
  if (pf?.kind === 'file') {
    path = pf.path;
    hunkId = snap.files.find((x) => x.path === pf.path)?.hunk_ids[0] ?? '';
    expandedFiles.set(pf.path, true);
  } else if (pf?.kind === 'hunk') {
    hunkId = pf.hunkId;
    const f = snap.files.find((x) => x.hunk_ids.includes(pf.hunkId));
    if (f) { path = f.path; expandedFiles.set(f.path, true); }
  }
  return { path, hunkId };
}

export function focusPickerRow(page: HTMLElement, ref: string): boolean {
  const row = page.querySelector<HTMLElement>(`.df-picker-row[data-change-ref="${cssEsc(ref)}"]`);
  if (!row) return false;
  row.focus({ preventScroll: true });
  return true;
}

export function createChromeEmitter(page: HTMLElement, enabled: boolean, signal: AbortSignal) {
  let clearedActions = false, lastCrumb = '';
  return (snap: ChangeSnapshot | null, routeChange: string, routeTask: string): void => {
    if (!enabled || signal.aborted) return;
    if (!clearedActions) {
      clearedActions = true;
      page.dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
        bubbles: true,
        detail: { view: 'diff', signal, tabs: null, actions: [] },
      }));
    }
    const cSig = snap ? `${routeChange}:${snap.rev.rev_id}:${routeTask}` : '';
    if (cSig !== lastCrumb) {
      lastCrumb = cSig;
      const segments = snap ? [
        ...(routeTask ? [{ label: routeTask, patch: { view: 'tasks', task: routeTask } }] : []),
        { label: shortChangeRef(snap.change_ref), title: snap.title },
        { label: `rev ${snap.rev.rev_id}` },
      ] : [];
      page.dispatchEvent(new CustomEvent('imp-workbench-detail', {
        bubbles: true,
        detail: { view: 'diff', keys: routeChange ? [routeChange] : [], segments },
      }));
    }
  };
}

export interface DiffKeyHandlers {
  readonly isActive: () => boolean;
  readonly hasSnapshot: () => boolean;
  readonly onEscape: (opts?: { readonly nonEmptyEditable?: boolean; readonly fromShell?: boolean }) => boolean;
  readonly onPickerStep?: (delta: -1 | 1) => boolean;
  readonly stepComment: (delta: -1 | 1, unresolvedOnly: boolean) => void;
  readonly expandContext: () => void;
  readonly toggleReviewed: () => void;
  readonly focusFilter: () => void;
  readonly toggleMultiHunk: () => void;
  readonly openComment: () => void;
  readonly registerCommand?: (spec: CommandSpec, signal: AbortSignal) => void;
  readonly page?: HTMLElement;
  readonly forwardKeyDown?: (ev: KeyboardEvent) => boolean;
}

const DIFF_BLOCKED_TARGET_SEL = 'imp-omnibox, imp-composer, imp-filter-box, imp-select, [data-focus-capture]:not([data-focus-capture="false"])';
const DIFF_OVERLAY_SEL = 'imp-dialog[open], imp-confirm-gate[open], imp-popover[open]:not([data-hud]), imp-menu[open], imp-select[open], imp-sheet[open], imp-drawer[open]:not([pin="docked"]), imp-omnibox[open], imp-omnibox[data-page-search], dialog[open]';

/** Binds Tier-2 Escape unwind and registers Diff Mode `[[ui.shortcuts]]` commands (specs/diff-mode.md). */
export function bindDiffKeys(doc: Document, signal: AbortSignal, cb: DiffCallbacks, h: DiffKeyHandlers): void {
  doc.addEventListener('imp-workbench-escape', (ev) => {
    if (!h.isActive() || ev.defaultPrevented || hasOpenOverlay(doc)) return;
    const d = (ev as CustomEvent<{ nonEmptyEditable?: boolean }>).detail;
    if (h.onEscape({ nonEmptyEditable: Boolean(d?.nonEmptyEditable), fromShell: true })) ev.preventDefault();
  }, { signal });
  doc.addEventListener('keydown', (ev) => {
    if (ev.key !== 'Escape' || ev.shiftKey || !h.isActive() || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229 || ev.ctrlKey || ev.metaKey || ev.altKey || hasOpenOverlay(doc)) return;
    const ae = doc.activeElement;
    const nonEmptyEditable = isEditableElement(ae) && !ae?.closest?.('imp-filter-box');
    if (h.onEscape({ nonEmptyEditable, fromShell: false })) ev.preventDefault();
  }, { signal });
  // Inside Diff Mode, route standalone <imp-diff-view>'s built-in j/k/c/e keys straight to the
  // shared Workbench KeyEngine so rebound/unbound diff.* shortcuts govern focused diff rows too.
  if (h.page && h.forwardKeyDown) {
    const fwd = h.forwardKeyDown;
    h.page.addEventListener('keydown', (ev) => {
      const k = ev.key;
      if (
        (k !== 'j' && k !== 'k' && k !== 'c' && k !== 'e')
        || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229
        || ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey
        || !h.isActive() || hasOpenOverlay(doc)
      ) return;
      const t = ev.target && (ev.target as Node).nodeType === 1 ? (ev.target as Element) : null;
      if (
        !t?.closest?.('imp-diff-view')
        || t.closest('[data-part="annotation-body"]')
        || t.closest(DIFF_BLOCKED_TARGET_SEL)
        || isEditableElement(t)
        || isRovingTypeaheadActive(t)
      ) return;
      ev.stopPropagation();
      fwd(ev);
    }, { capture: true, signal });
  }
  if (!h.registerCommand) return;
  const cmds: ReadonlyArray<readonly [string, string, string, DoorClass, Capability, () => void, (-1 | 1)?]> = [
    ['diff.hunk.next', 'Diff: Next hunk', 'Move to the next diff hunk or change picker row.', 'read', 'ui.navigate', () => cb.onStepHunk(1), 1],
    ['diff.hunk.prev', 'Diff: Previous hunk', 'Move to the previous diff hunk or change picker row.', 'read', 'ui.navigate', () => cb.onStepHunk(-1), -1],
    ['diff.comment.next', 'Diff: Next comment', 'Jump to the next review comment thread.', 'read', 'ui.navigate', () => h.stepComment(1, false)],
    ['diff.comment.prev', 'Diff: Previous comment', 'Jump to the previous review comment thread.', 'read', 'ui.navigate', () => h.stepComment(-1, false)],
    ['diff.unresolved.next', 'Diff: Next unresolved', 'Jump to the next unresolved review thread.', 'read', 'ui.navigate', () => h.stepComment(1, true)],
    ['diff.unresolved.prev', 'Diff: Previous unresolved', 'Jump to the previous unresolved review thread.', 'read', 'ui.navigate', () => h.stepComment(-1, true)],
    ['diff.unit.prev', 'Diff: Previous file or slice', 'Move to the previous file or tour slice.', 'read', 'ui.navigate', () => cb.onStepUnit(-1)],
    ['diff.unit.next', 'Diff: Next file or slice', 'Move to the next file or tour slice.', 'read', 'ui.navigate', () => cb.onStepUnit(1)],
    ['diff.pivot', 'Diff: Pivot Tour/Files', 'Switch between Tour and Files on the active hunk.', 'two-way', 'ui.navigate', () => cb.onPivot()],
    ['diff.mode.toggle', 'Diff: Toggle split mode', 'Switch between unified and split diff layout.', 'two-way', 'ui.navigate', () => cb.onToggleMode()],
    ['diff.wrap.toggle', 'Diff: Toggle line wrap', 'Toggle soft wrapping for diff lines.', 'two-way', 'ui.navigate', () => cb.onToggleWrap()],
    ['diff.context.expand', 'Diff: Expand context', 'Expand the nearest hidden diff context gap.', 'read', 'state.read:diff', h.expandContext],
    ['diff.blame.toggle', 'Diff: Toggle blame', 'Toggle the blame gutter when supported.', 'read', 'state.read:diff', () => cb.onToggleBlame()],
    ['diff.reviewed.toggle', 'Diff: Toggle reviewed', 'Toggle reviewed state on the active file or slice.', 'two-way', 'state.write:diff', h.toggleReviewed],
    ['diff.filter.focus', 'Diff: Focus filter', 'Focus the Diff file path filter.', 'read', 'ui.navigate', h.focusFilter],
    ['diff.comment.open', 'Diff: Comment', 'Open a comment composer on the active selection, hunk, file, or slice.', 'two-way', 'state.write:diff', h.openComment],
    ['diff.multihunk.toggle', 'Diff: Toggle multi-hunk', 'Add or remove the active hunk in the multi-hunk comment selection.', 'two-way', 'ui.navigate', h.toggleMultiHunk],
  ];
  for (const [id, title, description, door, cap, fn, pickerDelta] of cmds) {
    h.registerCommand({
      id,
      title,
      description,
      category: 'Diff',
      door,
      capabilities: [cap],
      run: (_args: Record<string, unknown>, cmdCtx?: CommandContext) => {
        if (signal.aborted || !h.isActive()) return { value: false };
        if (cmdCtx?.source === 'keyboard') {
          const t = cmdCtx.target ?? doc.activeElement;
          if (
            isEditableElement(t)
            || isEditableElement(doc.activeElement)
            || isRovingTypeaheadActive(t)
            || t?.closest?.(DIFF_BLOCKED_TARGET_SEL)
            || hasOpenOverlay(doc)
            || doc.querySelector?.(DIFF_OVERLAY_SEL)
          ) {
            return { value: false };
          }
        }
        if (!h.hasSnapshot()) {
          return { value: pickerDelta ? Boolean(h.onPickerStep?.(pickerDelta)) : false };
        }
        fn();
        return { value: true };
      },
    }, signal);
  }
}

export function bindStepperSwipe(
  stepper: HTMLElement | null, page: HTMLElement, signal: AbortSignal,
  getWidth: () => number, onStepUnit: (delta: -1 | 1) => void,
): void {
  if (!stepper) return;
  attachDrag(stepper, {
    role: 'swipe-row',
    axis: 'x',
    signal,
    canStart: (ev) => !isInOsEdgeGuard(ev.clientX, getWidth()) && !isInHorizontalScroller(page, ev.target),
    onFrame: (fr) => { if (fr.phase === 'end' && Math.abs(fr.inlineDx) >= 64) onStepUnit(fr.inlineDx < 0 ? 1 : -1); },
  });
}

export interface DiffIntentTarget {
  readonly kind: 'change' | 'slice' | 'file';
  readonly id: string;
  readonly el: HTMLElement;
}

export function resolveDiffIntentTarget(node: EventTarget | null): DiffIntentTarget | null {
  if (!node || typeof (node as Element).closest !== 'function') return null;
  const hit = (node as Element).closest<HTMLElement>(
    '.df-picker-row[data-change-ref], .df-slice-nav-btn[data-slice-id], .df-slice-toggle, .df-tree-file-btn[data-path], .df-file-toggle, [data-action="load-diff"]',
  );
  if (!hit) return null;
  const changeRef = hit.dataset['changeRef'];
  if (changeRef) return { kind: 'change', id: changeRef, el: hit };
  const sliceId = hit.dataset['sliceId'] || hit.closest<HTMLElement>('.df-slice-card[data-slice-id]')?.dataset['sliceId'];
  if (sliceId && (hit.dataset['sliceId'] || hit.classList.contains('df-slice-toggle'))) {
    return { kind: 'slice', id: sliceId, el: hit };
  }
  const path = hit.dataset['path'] || hit.closest<HTMLElement>('[data-file-path]')?.dataset['filePath'];
  return path ? { kind: 'file', id: path, el: hit } : null;
}

/** Delegated hover/focus dwell and primary-button pointerdown intent bindings (zero timers). */
export function bindDiffIntent(
  root: HTMLElement,
  signal: AbortSignal,
  h: {
    readonly onDwell: (channel: 'hover' | 'focus', target: DiffIntentTarget) => void;
    readonly onLeave: (channel: 'hover' | 'focus') => void;
    readonly onPromote: (target: DiffIntentTarget) => void;
  },
): void {
  let hover: DiffIntentTarget | null = null;
  let focus: DiffIntentTarget | null = null;
  const same = (a: DiffIntentTarget | null, b: DiffIntentTarget | null): boolean =>
    Boolean(a && b && a.kind === b.kind && a.id === b.id);
  const contains = (el: HTMLElement, rel: EventTarget | null): boolean =>
    Boolean(rel && typeof el.contains === 'function' && typeof Node !== 'undefined' && rel instanceof Node && el.contains(rel));
  const enterHover = (ev: Event): void => {
    if ((ev as PointerEvent).pointerType === 'touch') return;
    const t = resolveDiffIntentTarget(ev.target);
    if (same(hover, t)) { if (t) hover = t; return; }
    if (hover) { hover = null; h.onLeave('hover'); }
    if (t) { hover = t; h.onDwell('hover', t); }
  };
  root.addEventListener('pointerover', enterHover, { passive: true, signal });
  root.addEventListener('pointerenter', enterHover, { capture: true, passive: true, signal });
  root.addEventListener('pointerout', (ev) => {
    if (!hover || (ev.target !== hover.el && !contains(hover.el, ev.target)) || contains(hover.el, (ev as PointerEvent).relatedTarget)) return;
    hover = null;
    h.onLeave('hover');
  }, { passive: true, signal });
  root.addEventListener('pointerleave', (ev) => {
    if (!hover || (ev.target !== root && ev.target !== hover.el)) return;
    hover = null;
    h.onLeave('hover');
  }, { capture: true, passive: true, signal });
  root.addEventListener('focusin', (ev) => {
    const t = resolveDiffIntentTarget(ev.target);
    if (same(focus, t)) { if (t) focus = t; return; }
    if (focus) { focus = null; h.onLeave('focus'); }
    if (t) { focus = t; h.onDwell('focus', t); }
  }, { passive: true, signal });
  root.addEventListener('focusout', (ev) => {
    if (!focus || (ev.target !== focus.el && !contains(focus.el, ev.target)) || contains(focus.el, (ev as FocusEvent).relatedTarget)) return;
    focus = null;
    h.onLeave('focus');
  }, { passive: true, signal });
  root.addEventListener('pointerdown', (ev) => {
    const pe = ev as PointerEvent;
    if ((typeof pe.button === 'number' && pe.button !== 0) || pe.metaKey || pe.ctrlKey || pe.shiftKey || pe.altKey) return;
    const t = resolveDiffIntentTarget(ev.target);
    if (!t) return;
    if (same(hover, t)) { hover = null; h.onLeave('hover'); }
    if (same(focus, t)) { focus = null; h.onLeave('focus'); }
    h.onPromote(t);
  }, { passive: true, signal });
}

export interface DiffConnectionLike {
  readonly saveData?: boolean;
  readonly effectiveType?: string;
  readonly type?: string;
  readonly metered?: boolean;
  readonly expensive?: boolean;
  readonly isExpensive?: boolean;
  readonly isConstrained?: boolean;
  addEventListener?: (type: string, fn: () => void, opts?: AddEventListenerOptions) => void;
}

export interface DiffNavigatorLike {
  readonly onLine?: boolean;
  readonly connection?: DiffConnectionLike | null;
  readonly mozConnection?: DiffConnectionLike | null;
  readonly webkitConnection?: DiffConnectionLike | null;
}

export interface DiffPrefetchGateInput {
  readonly offline?: boolean;
  readonly disabled?: boolean;
  readonly expensive?: boolean;
  readonly doc?: Pick<Document, 'hidden' | 'visibilityState'> | null;
  readonly nav?: DiffNavigatorLike | null;
  readonly el?: { readonly isConnected?: boolean; readonly hidden?: boolean | string; closest?: (s: string) => Element | null } | null;
  readonly isActive?: () => boolean;
}

const HEX16_RE = /^[0-9a-f]{16}$/;
const getConn = (nav?: DiffNavigatorLike | null): DiffConnectionLike | null =>
  nav?.connection ?? nav?.mozConnection ?? nav?.webkitConnection ?? null;
const unrefTimer = (t: unknown): void => { (t as { unref?: () => void } | null)?.unref?.(); };

export function canDiffPrefetch(g: DiffPrefetchGateInput): boolean {
  if (g.disabled || g.offline || g.expensive) return false;
  if (g.isActive && !g.isActive()) return false;
  if (g.doc && (g.doc.hidden === true || g.doc.visibilityState === 'hidden')) return false;
  if (g.el) {
    if (g.el.isConnected === false || Boolean(g.el.hidden)) return false;
    if (g.el.closest?.('[hidden], [data-pane-inactive="true"]')) return false;
  }
  const nav = g.nav;
  if (nav) {
    if (nav.onLine === false) return false;
    const c = getConn(nav);
    if (c) {
      if (c.saveData === true || c.type === 'none') return false;
      if (c.effectiveType === 'slow-2g' || c.effectiveType === '2g') return false;
      if (c.metered === true || c.expensive === true || c.isExpensive === true || c.isConstrained === true) return false;
    }
  }
  return true;
}

/** Watches visibility, offline, connection, and native `isExpensive`/`isConstrained` link signals. */
export function watchPrefetchHealth(doc: Document, win: Window | null, signal: AbortSignal, onCheck: () => void): () => boolean {
  if (signal.aborted) return () => false;
  let constrained = false;
  doc.addEventListener('visibilitychange', onCheck, { signal });
  win?.addEventListener('offline', onCheck, { signal });
  win?.addEventListener('online', onCheck, { signal });
  getConn((win?.navigator ?? globalThis.navigator ?? null) as DiffNavigatorLike | null)
    ?.addEventListener?.('change', onCheck, { signal });
  if (win) {
    try {
      const plat = createPlatformAdapter({ window: win, document: doc, navigator: win.navigator });
      if (plat.kind !== 'web') {
        const refresh = (): void => {
          void plat.offline.getWarmPolicy().then((p) => {
            if (signal.aborted) return;
            constrained = Boolean(p.isExpensive || p.isConstrained);
            onCheck();
          }).catch(() => {});
        };
        refresh();
        const offNet = plat.lifecycle.onNetworkChange((on) => { if (on) refresh(); else onCheck(); });
        const offRes = plat.lifecycle.onResume(refresh);
        signal.addEventListener('abort', () => { offNet(); offRes(); }, { once: true });
      }
    } catch { /* ignore restricted platform probe */ }
  }
  return () => constrained;
}

/** Timer-gated boolean used to hold cold loading skeletons quiet for `>= 120 ms`. */
export function createDelayedFlag(delayMs: number, onReveal: () => void) {
  let visible = false, timer: ReturnType<typeof setTimeout> | null = null;
  const reset = (): void => {
    if (timer !== null) { clearTimeout(timer); timer = null; }
    visible = false;
  };
  return {
    get visible(): boolean { return visible; },
    sync(needed: boolean): boolean {
      if (!needed) { reset(); return false; }
      if (visible) return true;
      if (delayMs <= 0) { visible = true; return true; }
      if (timer === null) {
        timer = setTimeout(() => { timer = null; visible = true; onReveal(); }, delayMs);
        unrefTimer(timer);
      }
      return false;
    },
    reset,
  };
}

export function resolveDiffViewCssUrl(doc: Document, explicit?: string, fallbackBase = ''): string {
  if (explicit !== undefined) return explicit;
  const bundleHref = doc.querySelector('link[data-imp-ui-bundle]')?.getAttribute('href')?.trim() ?? '';
  const m = /^(.*)\/assets\/[0-9a-f]{16}\//.exec(bundleHref);
  const base = (m ? (m[1] ?? '') : fallbackBase).replace(/\/+$/, '');
  const hash = doc.querySelector('meta[name="imp-asset-manifest"]')?.getAttribute('content')?.trim() ?? '';
  return HEX16_RE.test(hash) ? `${base}/assets/${hash}/ui/components/diff_view.css` : '';
}

export function ensureDiffViewCss(doc: Document, url: string): void {
  if (!url) return;
  for (const lnk of doc.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')) {
    const h = lnk.getAttribute('href') ?? '';
    if (h === url || h.endsWith('/diff_view.css') || h.endsWith('/ui/all.css')) return;
  }
  const link = doc.createElement('link');
  link.rel = 'stylesheet';
  link.href = url;
  link.dataset['impLazyCss'] = 'diff_view';
  doc.head.appendChild(link);
}

export async function loadDiffViewComponent(
  doc: Document, explicitCss: string | undefined, baseUrl: string, ready: boolean,
  onReady: () => void, onError: (e: unknown) => void,
): Promise<void> {
  ensureDiffViewCss(doc, resolveDiffViewCssUrl(doc, explicitCss, baseUrl));
  if (ready) return;
  try {
    const mod = await import('@imp/components/diff_view.js');
    mod.defineDiffView();
    onReady();
  } catch (e) { onError(e); }
}

export function createDraftStore(host: DiffWidgetHost | undefined, fallback: Signal<Record<string, string>>) {
  const lastKeys = new Map<string, string[]>();
  const read = (k: string): string => host?.getDraft ? host.getDraft(k) : (fallback.peek()[k] ?? '');
  const write = (k: string, v: string): void => {
    if (host?.setDraft) host.setDraft(k, v);
    else fallback.value = { ...fallback.peek(), [k]: v };
  };
  const del = (k: string): void => {
    if (host?.clearDraft) host.clearDraft(k);
    else { const c = { ...fallback.peek() }; delete c[k]; fallback.value = c; }
  };
  return {
    load: (changeKey: string): DiffDraft[] => parseDraftChunks(changeKey, read),
    save(changeKey: string, drafts: readonly DiffDraft[]): void {
      const prior = new Set(lastKeys.get(changeKey) ?? []);
      const prevRaw = read(`diff:${changeKey}`);
      if (prevRaw) {
        try {
          const p = JSON.parse(prevRaw) as { split?: unknown };
          if (Array.isArray(p?.split)) for (const id of p.split) if (typeof id === 'string') prior.add(`diff:${changeKey}:${id}`);
        } catch { /* ignore corrupt */ }
      }
      for (const k of prior) del(k);
      if (!drafts.length) { lastKeys.delete(changeKey); del(`diff:${changeKey}`); return; }
      const { root, extra } = serializeDraftChunks(changeKey, drafts);
      write(`diff:${changeKey}`, root);
      const next: string[] = [];
      for (const [k, v] of extra) { write(k, v); next.push(k); }
      lastKeys.set(changeKey, next);
    },
  };
}

export function createDiffHostEnv(
  root: HTMLElement, page: HTMLElement, ctx: WidgetContext, host: DiffWidgetHost | undefined,
  isAuthRequired: () => boolean, onPurge: (r: DiffPurgeReason) => void, onCancelPrefetch: () => void,
) {
  const doc = root.ownerDocument, win = doc.defaultView;
  const inWorkbenchShell = Boolean(root.closest('[data-widget="workbench.shell"], .imp-wb-views'));
  const delayMs = typeof host?.loadingDelayMs === 'number' && Number.isFinite(host.loadingDelayMs) && host.loadingDelayMs >= 0
    ? Math.round(host.loadingDelayMs) : DIFF_LOADING_DELAY_MS;
  const getNav = (): DiffNavigatorLike | null => (win?.navigator ?? globalThis.navigator ?? null) as DiffNavigatorLike | null;
  const isOffline = (): boolean => ctx.state.sync?.peek().phase === 'offline' || getNav()?.onLine === false;
  const defaultTabPref = (): DiffDefaultTab => {
    const v = host?.getSetting?.('plugins.diff.default_tab');
    return v === 'tour' || v === 'files' ? v : 'auto';
  };
  const isViewActive = (): boolean => {
    const v = ctx.params.peek()['view'];
    return (typeof v !== 'string' || v === 'diff') && !page.closest('[hidden], [data-pane-inactive="true"]');
  };
  const navigate = (patch: Record<string, unknown>, replace = false): void => {
    const next = { view: 'diff', ...patch };
    if (host?.navigate) host.navigate(next, { replace });
    else void ctx.dispatch('workbench.navigate', { ...next, ...(replace ? { replace: true } : {}) });
  };
  let nativeExpensive = (): boolean => false;
  const canPrefetch = (): boolean => canDiffPrefetch({
    offline: isOffline(),
    disabled: ctx.signal.aborted || Boolean(host?.signal?.aborted) || isAuthRequired() || host?.getSetting?.('plugins.diff.enabled') === false,
    expensive: nativeExpensive() || Boolean(host?.isExpensiveLink?.()),
    doc, nav: getNav(), el: page, isActive: isViewActive,
  });
  nativeExpensive = watchPrefetchHealth(doc, win, ctx.signal, () => { if (!canPrefetch()) onCancelPrefetch(); });
  const apiOpts: DiffApiOptions = {
    ...(host?.offlineCache !== undefined ? { offlineCache: host.offlineCache } : {}),
    ...(host?.prefetch ? { prefetch: host.prefetch } : {}),
    ...(host?.signal ? { hostSignal: host.signal } : {}),
    signal: ctx.signal,
    getSyncStoreId: () => ctx.state.sync?.peek().storeId ?? '',
    getViewer: () => {
      const s = ctx.params.peek()['selfId'];
      return (typeof s === 'string' && s.trim()) || host?.getViewerUserName?.() || '';
    },
    getSeq: () => 0,
    canPrefetch,
    onPurge,
  };
  return { doc, win, inWorkbenchShell, delayMs, getNav, isOffline, defaultTabPref, isViewActive, navigate, apiOpts };
}

export function bindDiffPrefetch(
  page: HTMLElement,
  signal: AbortSignal,
  pf: {
    dwellPrefetch(ch: DiffDwellChannel, get: () => readonly DiffPrefetchTarget[]): void;
    promotePrefetch(targets: readonly DiffPrefetchTarget[]): void;
    cancelDwell(ch?: DiffDwellChannel): void;
  },
  get: () => {
    snapshot: ChangeSnapshot | null; tour: ChangeTour | null; routeChange: string; canonicalRef: string;
    tab: DiffTab; defaultTab: DiffDefaultTab; activeSliceId: string; ignoreWs: boolean; tIdx: TourIndex;
    providers: readonly ProviderDescribe<unknown>[]; reviewProviders: readonly ProviderDescribe<unknown>[];
  },
): () => void {
  const toFiles = (s: ReturnType<typeof get>, paths: readonly string[]): DiffPrefetchTarget[] =>
    s.snapshot ? paths.slice(0, DIFF_PREFETCH_MAX_SLICE_FILES).map((path) => ({
      kind: 'file', changeRef: s.canonicalRef, snapHash: s.snapshot!.rev.snapshot_hash, path, ignoreWs: s.ignoreWs,
    })) : [];
  const forIntent = (t: DiffIntentTarget): DiffPrefetchTarget[] => {
    const s = get();
    if (t.kind === 'change') {
      const ref = hasChangeScheme(t.id) ? t.id : resolveCanonicalChangeRef(t.id, s.providers, s.reviewProviders);
      return [{ kind: 'snapshot', changeRef: ref, withTour: (sn) => resolveActiveTab('', sn, s.defaultTab) === 'tour' }];
    }
    return toFiles(s, t.kind === 'slice' ? sliceFilePaths(s.tIdx.sliceById.get(t.id), s.tIdx) : [t.id]);
  };
  bindDiffIntent(page, signal, {
    onDwell: (ch, t) => pf.dwellPrefetch(ch, () => forIntent(t)),
    onLeave: (ch) => pf.cancelDwell(ch),
    onPromote: (t) => pf.promotePrefetch(forIntent(t)),
  });
  return () => {
    const s = get();
    if (!s.snapshot || !s.tour || !s.routeChange || s.tab !== 'tour') { pf.cancelDwell('next'); return; }
    const sid = s.activeSliceId || s.tour.slices[0]?.slice_id || '', sh = s.snapshot.rev.snapshot_hash;
    pf.dwellPrefetch('next', () => {
      const c = get();
      return c.snapshot && c.tour && c.routeChange && c.snapshot.rev.snapshot_hash === sh && c.tab === 'tour'
        ? toFiles(c, nextSliceFilePaths(c.tour, sid, indexTour(c.snapshot, c.tour))) : [];
    });
  };
}

export function bindSplitPref(splitEl: ImpSplit | null, pref: Signal<number>, signal: AbortSignal): void {
  if (!splitEl) return;
  const saved = pref.peek();
  if (saved >= 0.15 && saved <= 0.5) splitEl.sizes = [saved, 1 - saved];
  splitEl.addEventListener('imp-change', () => {
    const px = splitEl.paneSizesPx, sum = (px[0] ?? 0) + (px[1] ?? 0);
    if (sum > 0 && px[0]! > 0) pref.value = Math.round((px[0]! / sum) * 100) / 100;
  }, { signal });
}

export function bindViewport(doc: Document, win: Window | null, signal: AbortSignal, onChange: (w: number, kb: boolean) => void): () => void {
  const sync = (): void => {
    const w = win?.innerWidth || 1280;
    const kb = Boolean(doc.querySelector?.('imp-shell[data-kb-open]'))
      || Number.parseFloat(win?.getComputedStyle(doc.documentElement).getPropertyValue('--imp-inset-kb').trim() ?? '0') > 0;
    onChange(w, kb);
  };
  win?.addEventListener('resize', sync, { passive: true, signal });
  doc.addEventListener('imp-safe-rect-change', sync, { signal });
  return sync;
}

const DIFF_ID_PREFIXES = ['dcmt-', 'drev:', 'dtour:', 'dprog:'] as const;
const DIFF_WATCH_TAGS = new Set(['diff_review', 'diff_comment', 'diff_tour', 'diff_progress']);
const stripNode = (id: string): string => (id.startsWith('node:') ? id.slice(5) : id);
const isDiffNodeId = (raw: string, linked: ReadonlySet<string>): boolean => {
  const id = stripNode(raw);
  return DIFF_ID_PREFIXES.some((p) => id.startsWith(p)) || linked.has(id);
};

/** Returns true iff a Store sync delta can affect Diff Mode review, comment, progress, tour, or linked-task state. */
export function isDiffRelevantDelta(ev: DiffStoreDeltaEvent | import('@imp/core/widgets').ScopedDeltaEvent, linkedTaskIds: ReadonlySet<string>): boolean {
  if (ev.kind === 'resync') return true;
  for (const op of ev.ops) {
    switch (op.kind) {
      case 'put_node':
        if (isDiffNodeId(op.node.id, linkedTaskIds) || op.node.tags.some((t) => DIFF_WATCH_TAGS.has(t))) return true;
        break;
      case 'set_tags':
        if (isDiffNodeId(op.id, linkedTaskIds) || op.tags.some((t) => DIFF_WATCH_TAGS.has(t)) || op.delta?.some((t) => DIFF_WATCH_TAGS.has(t))) return true;
        break;
      case 'patch_node':
        if (isDiffNodeId(op.id, linkedTaskIds)) return true;
        break;
      case 'delete_node':
        if (isDiffNodeId(op.id, linkedTaskIds) || op.tags?.some((t) => DIFF_WATCH_TAGS.has(t))) return true;
        break;
      case 'put_edge':
        if (isDiffNodeId(op.edge.src, linkedTaskIds) || isDiffNodeId(op.edge.dst, linkedTaskIds)) return true;
        break;
      case 'delete_edge':
        if (isDiffNodeId(op.src, linkedTaskIds) || isDiffNodeId(op.dst, linkedTaskIds)) return true;
        break;
      case 'emit_event':
        if (op.eventKind.startsWith('diff.') || isDiffNodeId(op.target, linkedTaskIds)) return true;
        break;
      default:
        break;
    }
  }
  return false;
}

/** Compact fingerprint of a `DiffReviewResp` so unchanged SSE/SWR refreshes skip re-rendering. */
export function reviewRespSig(r: DiffReviewResp): string {
  const rv = r.review, pr = r.progress, cs = r.comments ?? [];
  const head = `${rv ? `${rv.id}:${rv.version}:${rv.status}:${rv.synced_at_ms}:${rv.sync_error ?? ''}:${rv.review.latest_rev}:${rv.review.state}:${rv.review.participants.length}:${rv.review.requirements.length}:${rv.review.checks.length}` : ''}|${r.unresolved_count ?? ''}|${pr ? `${pr.id}:${pr.version}:${pr.last_seen_rev ?? ''}:${pr.reviewed_hashes.join(',')}` : ''}`;
  if (!cs.length) return head;
  return `${head}|${cs.map((c) => {
    const ra = c.resolved_anchor;
    return `${c.id}:${c.version}:${c.status}:${c.publish_state}:${c.updated_at_ms}:${ra?.status ?? ''}:${ra?.hunk_id ?? ''}:${ra?.start_line ?? ''}:${c.remote_resolved_badge ? 1 : 0}:${c.resolution_ref?.to_rev ?? ''}:${(c.linked_task_ids ?? []).join(',')}`;
  }).join(';')}`;
}

export function bindDiffLifecycle(
  ctx: WidgetContext, doc: Document, debounceMs: number,
  h: {
    getNav: () => DiffNavigatorLike | null;
    isActive: () => boolean;
    hasSnapshot: () => boolean;
    getRoute: () => DiffRouteState;
    setRoute: (r: DiffRouteState) => void;
    syncScope: () => boolean;
    needsReload: () => boolean;
    isAuthRequired: () => boolean;
    setAuthRequired: (v: boolean) => void;
    onAuthWipe: () => void;
    onReload: () => void;
    onMarkReload: () => void;
    onLeaveView: () => void;
    onPicker: (prevChange: string, reload: boolean) => void;
    onSnapshot: () => void;
    onSameSnapshot: (prev: DiffRouteState, next: DiffRouteState) => void;
    onOfflineChange: (off: boolean) => void;
    onSse: () => void;
    subscribeStoreDelta?: DiffSubscribeStoreDelta;
    getLinkedTaskIds?: () => ReadonlySet<string>;
  },
) {
  let sseTimer: ReturnType<typeof setTimeout> | null = null;
  let hiddenDirty = false;
  const cancelSse = (): void => { if (sseTimer !== null) { clearTimeout(sseTimer); sseTimer = null; } };
  const queueSse = (): void => {
    if (h.isAuthRequired() || !h.hasSnapshot()) return;
    if (!h.isActive() || doc.visibilityState === 'hidden') { hiddenDirty = true; return; }
    hiddenDirty = false;
    cancelSse();
    sseTimer = setTimeout(() => { sseTimer = null; if (!ctx.signal.aborted && h.hasSnapshot()) h.onSse(); }, debounceMs);
    unrefTimer(sseTimer);
  };
  const emptyIds: ReadonlySet<string> = new Set();
  const stopDelta = h.subscribeStoreDelta
    ? h.subscribeStoreDelta((ev) => {
        if (!ctx.signal.aborted && isDiffRelevantDelta(ev, h.getLinkedTaskIds?.() ?? emptyIds)) queueSse();
      }, ctx.signal)
    : ctx.subscribeScopedDelta?.(
        {
          prefixes: [...DIFF_ID_PREFIXES, 'diff:', 'diff_', 'task:', 'task-'],
          excludePrefixes: ['agent:', 'blob:', 'lock-', 'state:'],
          tags: [...DIFF_WATCH_TAGS, 'diff_snapshot', 'diff_reviewed', 'diff:', 'task'],
          eventKinds: ['diff.'],
        },
        (ev) => {
          if (!ctx.signal.aborted && isDiffRelevantDelta(ev, h.getLinkedTaskIds?.() ?? emptyIds)) queueSse();
        },
        ctx.signal,
      ) ?? null;
  if (stopDelta) {
    doc.addEventListener('visibilitychange', () => { if (hiddenDirty && doc.visibilityState !== 'hidden') queueSse(); }, { signal: ctx.signal });
  }
  const unsubParams = ctx.params.subscribe((p) => {
    const scopeChanged = h.syncScope();
    if (typeof p['view'] === 'string' && p['view'] !== 'diff') { h.onLeaveView(); return; }
    const prev = h.getRoute(), next = parseDiffRoute(p);
    h.setRoute(next);
    if (scopeChanged || h.needsReload()) { hiddenDirty = false; if (!h.isAuthRequired()) h.onReload(); return; }
    if (!next.change) { h.onPicker(prev.change, Boolean(prev.change || prev.scope !== next.scope)); return; }
    if (prev.change !== next.change || prev.rev !== next.rev || prev.base !== next.base || prev.scope !== next.scope) {
      hiddenDirty = false; h.onSnapshot(); return;
    }
    if (hiddenDirty) queueSse();
    h.onSameSnapshot(prev, next);
  });
  let seenEpoch = ctx.state.sync?.peek().storeEpoch ?? 0;
  let seenOff = ctx.state.sync?.peek().phase === 'offline' || h.getNav()?.onLine === false;
  const stopSync = effect(() => {
    const sync = ctx.state.sync?.value;
    const ep = sync?.storeEpoch ?? 0;
    const off = sync?.phase === 'offline' || h.getNav()?.onLine === false;
    const ar = Boolean(sync?.authRequired);
    if (ar !== h.isAuthRequired()) {
      h.setAuthRequired(ar); seenOff = off; seenEpoch = ep; hiddenDirty = false;
      if (ar) { h.onAuthWipe(); return; }
      h.syncScope();
      if (h.isActive()) h.onReload(); else h.onMarkReload();
      return;
    }
    if (h.syncScope() || ep !== seenEpoch) {
      seenOff = off; seenEpoch = ep; hiddenDirty = false;
      if (!ar && h.isActive()) h.onReload();
      return;
    }
    if (off !== seenOff) {
      const wasOff = seenOff;
      seenOff = off;
      h.onOfflineChange(off);
      if (wasOff && !off) queueSse();
    }
  });
  return { cancelSse, stop: (): void => { cancelSse(); stopDelta?.(); unsubParams(); stopSync(); } };
}

export function blameRange(fd: FileDiff | undefined): readonly [number, number] | null {
  if (!fd?.hunks.length) return null;
  const start = Math.max(1, fd.hunks[0]!.new_start || 1);
  const last = fd.hunks[fd.hunks.length - 1]!;
  return [start, Math.min(start + 499, Math.max(start, last.new_start + Math.max(1, last.new_count) - 1))];
}

export function makeComposerState(anchor: CommentAnchor, existing?: DiffDraft): DiffComposerState {
  return {
    key: existing?.id ?? makeClientOpId('cmp'), anchor,
    body: existing?.body ?? '', kind: existing?.kind ?? 'action',
    publish_state: existing?.publish_state ?? 'local_only',
    ...(existing ? { editingDraftId: existing.id } : {}), label: formatAnchorLabel(anchor),
  };
}

export function toggleMultiHunkSpan(spans: readonly AnchorSpan[], path: string, hunkId: string, fd: FileDiff | undefined): AnchorSpan[] {
  const idx = spans.findIndex((s) => s.hunk_id === hunkId);
  if (idx >= 0) return spans.filter((_, i) => i !== idx);
  if (spans.length >= 16) return [...spans];
  const h = fd?.hunks.find((x) => x.hunk_id === hunkId);
  const start = Math.max(1, h?.new_start || h?.old_start || 1);
  return [...spans, { path, side: 'new', start_line: start, end_line: start, hunk_id: hunkId }];
}

export function openActiveComment(
  snap: ChangeSnapshot, tab: DiffTab, tIdx: TourIndex, path: string, hunkId: string, sliceId: string,
  spans: readonly AnchorSpan[], activeSel: { path: string; sel: DiffViewSelection } | null,
  dv: ImpDiffView | null, cb: DiffCallbacks, onMulti: (a: CommentAnchor) => void,
): void {
  if (spans.length >= 2) { onMulti(buildMultiHunkAnchor(snap, spans, sliceId || undefined)); return; }
  if (dv && hunkId) {
    const sel = activeSel?.path === path ? activeSel.sel : null;
    if (dv.openComment(sel
      ? { kind: sel.end_line > sel.start_line ? 'range' : 'line', hunk_id: sel.hunk_id, side: sel.side, start_line: sel.start_line, end_line: sel.end_line }
      : { kind: 'hunk', hunk_id: hunkId })) return;
  }
  if (tab === 'tour' && sliceId && tIdx.sliceById.has(sliceId)) cb.onOpenSliceComment(sliceId);
  else if (path && tIdx.fileByPath.has(path)) cb.onOpenFileComment(path);
  else cb.onOpenChangeComment();
}

export function computeCommentStep(thIdx: ThreadIndex, tIdx: TourIndex, activeId: string, delta: -1 | 1, unresolvedOnly: boolean) {
  const list = unresolvedOnly ? thIdx.unresolved : thIdx.all;
  if (!list.length) return null;
  const cur = list.findIndex((t) => t.root.id === activeId);
  const next = list[cur < 0 ? (delta > 0 ? 0 : list.length - 1) : (cur + delta + list.length) % list.length]!;
  const pl = thIdx.placement.get(next.root.id);
  const path = pl?.path && tIdx.fileByPath.has(pl.path) ? pl.path : '';
  const hunkId = pl?.hunkId && tIdx.hunkToFile.has(pl.hunkId) ? pl.hunkId : '';
  const sliceId = (pl?.sliceId && tIdx.sliceById.has(pl.sliceId) ? pl.sliceId : '')
    || (hunkId ? (tIdx.hunkToSlice.get(hunkId)?.slice_id ?? '') : '');
  return { id: next.root.id, path, hunkId, sliceId, label: `${unresolvedOnly ? 'Unresolved thread' : 'Comment'} by ${next.root.author.display_name}` };
}

export function scrollToSliceCard(page: HTMLElement, sid: string): void {
  page.querySelector<HTMLElement>(`.df-slice-card[data-slice-id="${cssEsc(sid)}"]`)?.scrollIntoView({ block: 'start' });
}

export function attachDiffDrivable(
  page: HTMLElement,
  signal: AbortSignal,
  cb: DiffCallbacks,
  get: () => {
    label: string; change: string; tab: DiffTab; mode: DiffViewMode; wrap: boolean; showBlame: boolean;
    activePath: string; activeHunkId: string; activeSliceId: string;
    draftCount: number; selectedCount: number; unresolvedCount: number; coverageVerified: boolean;
  },
): DrivableHandle {
  return attachDrivable(page, {
    kind: 'diff-page',
    label: () => get().label,
    state: () => { const { label: _l, ...rest } = get(); return rest; },
    commands: [
      { id: 'diff.pivot', title: 'Pivot Tour/Files', description: 'Switch between Tour and Files on the active hunk.', door: 'two-way', capabilities: ['ui.navigate'], run: () => { cb.onPivot(); return { value: get().tab }; } },
      { id: 'diff.next_hunk', title: 'Next hunk', description: 'Focus the next diff hunk.', door: 'read', capabilities: ['ui.navigate'], run: () => { cb.onStepHunk(1); return { value: get().activeHunkId }; } },
      { id: 'diff.open_review', title: 'Open review drawer', description: 'Open the Review (N) drawer.', door: 'two-way', capabilities: ['ui.navigate'], run: () => { cb.onSetReviewDrawerOpen(true); return { value: true }; } },
    ],
  }, { signal });
}

export interface DiffReviewProjection {
  readonly comments: readonly DiffCommentView[];
  readonly unresolvedCount: number;
  readonly progress: DiffProgressView | null;
  readonly reviewedHashes: Set<string>;
}

/** Non-destructive, generation-fenced optimistic overlay for Diff review comments and progress. */
export function createDiffReviewOverlay() {
  let baseComments: readonly DiffCommentView[] = [], baseUnresolved: number | null = null;
  let progress: DiffProgressView | null = null, baseReviewed = new Set<string>();
  let mutGen = 0, progGen = 0, seq = 0, progTail: Promise<void> = Promise.resolve();
  const statusOv = new Map<string, { status: CommentStatus; version?: number; pending: boolean; gen: number; token: number }>();
  const replyOv = new Map<number, { reply: DiffCommentView; pending: boolean; gen: number }>();
  const revOv = new Map<string, { reviewed: boolean; token: number }>();

  const project = (): DiffReviewProjection => {
    let delta = 0;
    const mapped = statusOv.size
      ? baseComments.map((c) => {
          const o = statusOv.get(c.id);
          if (!o) return c;
          if (!c.is_reply) delta += Number(o.status !== 'resolved') - Number(c.status !== 'resolved');
          return { ...c, status: o.status, ...(o.version !== undefined ? { version: o.version } : {}) };
        })
      : baseComments;
    let comments = mapped;
    if (replyOv.size) {
      const ids = new Set(mapped.map((c) => c.id));
      const extra = [...replyOv.values()].map((e) => e.reply).filter((r) => !ids.has(r.id));
      if (extra.length) comments = [...mapped, ...extra];
    }
    const unresolvedCount = baseUnresolved !== null
      ? Math.max(0, baseUnresolved + delta)
      : comments.filter((c) => !c.is_reply && c.status !== 'resolved').length;
    const reviewedHashes = new Set(baseReviewed);
    for (const [h, o] of revOv) if (o.reviewed) reviewedHashes.add(h); else reviewedHashes.delete(h);
    return { comments, unresolvedCount, progress, reviewedHashes };
  };

  const dropRev = (hashes: readonly string[], token: number): void => {
    for (const h of hashes) if (revOv.get(h)?.token === token) revOv.delete(h);
  };

  return {
    stamp: (): readonly [number, number] => [mutGen, progGen],
    active: (): boolean => statusOv.size > 0 || replyOv.size > 0 || revOv.size > 0,
    base: () => ({ baseComments, baseUnresolved, baseProgress: progress, baseReviewed }),
    applyProgress(up: DiffProgressView): DiffReviewProjection {
      progGen++; progress = up; baseReviewed = new Set(up.reviewed_hashes);
      return project();
    },
    upsertComment(next: DiffCommentView): DiffReviewProjection {
      mutGen++;
      const idx = baseComments.findIndex((c) => c.id === next.id);
      if (idx >= 0) {
        const prev = baseComments[idx]!;
        const copy = baseComments.slice();
        copy[idx] = next;
        baseComments = copy;
        if (!next.is_reply && baseUnresolved !== null) {
          baseUnresolved = Math.max(0, baseUnresolved + Number(next.status !== 'resolved') - Number(prev.status !== 'resolved'));
        }
      } else {
        baseComments = [...baseComments, next];
        if (!next.is_reply && baseUnresolved !== null && next.status !== 'resolved') baseUnresolved++;
      }
      return project();
    },
    project,
    clear(): DiffReviewProjection {
      baseComments = []; baseUnresolved = null; progress = null; baseReviewed = new Set();
      statusOv.clear(); replyOv.clear(); revOv.clear();
      mutGen++; progGen++; progTail = Promise.resolve();
      return project();
    },
    apply(r: DiffReviewResp, fromNet: boolean, started?: readonly [number, number]): DiffReviewProjection {
      if (fromNet && started) {
        for (const [id, o] of [...statusOv]) if (!o.pending && o.gen <= started[0]) statusOv.delete(id);
        for (const [tk, o] of [...replyOv]) if (!o.pending && o.gen <= started[0]) replyOv.delete(tk);
      }
      baseComments = r.comments ?? [];
      baseUnresolved = r.unresolved_count ?? null;
      if (r.progress && (!fromNet ? !progress : (!started || started[1] >= progGen || !progress || r.progress.version >= progress.version))) {
        progress = r.progress;
        baseReviewed = new Set(r.progress.reviewed_hashes);
      }
      return project();
    },
    beginReviewed(initial: readonly string[], reviewed: boolean) {
      const token = ++seq;
      let cur = [...initial];
      for (const h of cur) revOv.set(h, { reviewed, token });
      return {
        replace(next: readonly string[], nextRev: boolean): void {
          dropRev(cur, token); cur = [...next];
          for (const h of cur) revOv.set(h, { reviewed: nextRev, token });
        },
        commit(up: DiffProgressView): void {
          progGen++; progress = up; baseReviewed = new Set(up.reviewed_hashes);
          dropRev(cur, token);
        },
        rollback: (): void => dropRev(cur, token),
      };
    },
    enqueueProgress(fn: () => Promise<void>): Promise<void> {
      const run = progTail.then(fn, fn);
      progTail = run.catch(() => {});
      return run;
    },
    beginResolve(cid: string, status: CommentStatus) {
      const token = ++seq;
      statusOv.set(cid, { status, pending: true, gen: ++mutGen, token });
      return {
        commit(res?: unknown): void {
          if (statusOv.get(cid)?.token !== token) return;
          const v = (res as { comment?: { version?: unknown } } | null)?.comment?.version;
          const version = typeof v === 'number' && Number.isFinite(v) ? v : undefined;
          statusOv.set(cid, { status, ...(version !== undefined ? { version } : {}), pending: false, gen: ++mutGen, token });
        },
        rollback(): void { if (statusOv.get(cid)?.token === token) statusOv.delete(cid); },
      };
    },
    beginReply(root: DiffCommentView, body: string, publishState: ComposerPublishState, id: string) {
      const token = ++seq, now = Date.now();
      const reply: DiffCommentView = {
        id, version: 0, change_ref: root.change_ref, change_key: root.change_key,
        kind: 'note', status: 'open', publish_state: publishState, is_reply: true, parent_id: root.id,
        anchor: root.anchor, body, author: { id: 'self', display_name: 'You', kind: 'human' },
        created_at_ms: now, updated_at_ms: now,
      };
      replyOv.set(token, { reply, pending: true, gen: ++mutGen });
      return {
        commit(res?: unknown): void {
          const e = replyOv.get(token);
          if (!e) return;
          const rid = (res as { reply?: { id?: unknown } } | null)?.reply?.id;
          const next = typeof rid === 'string' && rid ? { ...e.reply, id: rid } : e.reply;
          replyOv.set(token, { reply: next, pending: false, gen: ++mutGen });
        },
        rollback(): void { replyOv.delete(token); },
      };
    },
  };
}
