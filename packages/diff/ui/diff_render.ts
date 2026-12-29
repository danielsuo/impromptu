// packages/diff/ui/diff_render.ts — Pure synchronous `<imp-diff-page>` shell renderer (*_render.ts).
// Coordinates header, switchers, banners, review bar, desktop <imp-split>, mobile/tablet sheets &
// drawers, and sticky thumb stepper with keyed DOM preservation across live SSE ticks.

import type { ImpBadge } from '@imp/components/badge';
import type { ImpDiffView } from '@imp/components/diff_view';
import type { ImpDrawer } from '@imp/components/drawer';
import { moveChild } from '@imp/components/element';
import type { ImpPopover } from '@imp/components/popover';
import { type StickySectionsHandle, attachStickySections } from '@imp/components/section';
import type { ImpSelect } from '@imp/components/select';
import type { ImpSheet } from '@imp/components/sheet';
import type { ImpSplit } from '@imp/components/split';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import { formatBytes } from '@imp/core/format';
import { withHydrating } from '@imp/core/motion';
import {
  el, ensureDiffComponents, isSafeExternalUrl, mkBadge, mkButton, mkDelta, mkIcon, mkSelect, setAttr, setBoolAttr, setButtonLabel, setHidden, setText, syncChildren, syncDelayedSkeleton, syncDelta, syncSelect,
} from './diff_dom.js';
import {
  INTERDIFF_META,
  type ThreadIndex,
  type TourIndex,
  filterFiles,
  formatCoverageLabel,
  hasActiveFileFilter,
  isCoverageVerified,
  normalizeWorktreeScope,
  shortChangeRef,
} from './diff_model.js';
import { DiffPanesDom } from './diff_panes_render.js';
import { DiffPickerDom, DiffReviewDom, mkCallout, mkStateCard, renderVisualChecks, syncReviewBar, syncRosterDetail } from './diff_review_render.js';
import {
  type DiffCallbacks,
  type DiffTab,
  type DiffUiState,
  type DiffWorktreeScope,
  IMP_DIFF_PAGE_TAG,
} from './diff_types.js';

const SCOPE_OPTS = [
  { value: 'worktree', label: 'Worktree' },
  { value: 'staged', label: 'Staged' },
  { value: 'unstaged', label: 'Unstaged' },
] as const;

let hdrSeq = 0;

function mkChev(doc: Document): SVGSVGElement {
  const ic = mkIcon(doc, 'chevron-right', 'sm');
  ic.classList.add('df-chev');
  return ic;
}

const BaseEl = (typeof HTMLElement !== 'undefined' ? HTMLElement : class {}) as typeof HTMLElement;

export class ImpDiffPage extends BaseEl {
  private _a = false;
  private cb: DiffCallbacks | null = null;
  readonly picker = new DiffPickerDom();
  readonly panes = new DiffPanesDom();
  readonly reviewDom = new DiffReviewDom();

  private _b!: HTMLElement;
  private _c!: HTMLElement;
  private _d!: HTMLElement;
  private bar!: HTMLElement;
  private _e!: HTMLElement;
  private _f!: HTMLElement;
  private _g!: HTMLElement;
  private _h!: ImpPopover;
  private _i!: HTMLElement;
  private _j!: HTMLElement;
  private _k!: HTMLElement;
  private _l!: HTMLElement;
  private _m!: HTMLElement;
  private _n!: HTMLElement;
  private _o!: HTMLButtonElement;
  private _p!: HTMLElement;
  private _q!: HTMLElement;
  private _r!: HTMLElement;
  private _s!: ImpBadge;
  private _t!: HTMLElement;
  private _u!: HTMLElement;
  private _v!: HTMLAnchorElement;
  private _w!: ImpBadge;
  private _x!: ImpTabs;
  private _y!: ImpSelect;
  private _z!: ImpSelect;
  private _A!: ImpSelect;
  private _B!: ImpSelect;
  private _C!: HTMLElement;
  private _D!: HTMLElement;
  private _E!: HTMLElement;
  private _F!: HTMLElement;
  private _G!: HTMLElement;
  private _H!: HTMLElement;
  private _I!: HTMLElement;
  private _J!: HTMLElement;
  private _K!: ImpSplit;
  private _L!: HTMLElement;
  private _M!: HTMLElement;
  private _N!: HTMLElement;
  private _O!: HTMLElement;
  private _P!: HTMLElement;
  private _Q!: HTMLElement;
  private _R!: HTMLElement;
  private _S!: HTMLElement;
  private _T: HTMLDetailsElement | null = null;
  private _U!: HTMLElement;
  private _V!: HTMLElement;
  private _W!: HTMLElement;
  private _X!: HTMLElement;
  private _Y!: HTMLElement;
  private _Z!: HTMLElement;
  private _0!: HTMLElement;
  private _1!: HTMLElement;
  private _2!: HTMLElement;
  private _3!: HTMLElement;
  private _4!: HTMLElement;
  private _5!: HTMLElement;
  private _6!: HTMLElement;
  private _7!: ImpSheet;
  private _8!: ImpDrawer;
  private _9!: ImpSheet;
  private _aa!: HTMLElement;
  private _ab!: ImpDrawer;
  private _ac!: ImpSheet;
  private _ad!: HTMLElement;
  private _ae = '';
  private _af = '';
  private _ag = '';
  private _ah = false;
  private _ai = false;
  private _aj = '';
  private _stMain: StickySectionsHandle | null = null;
  private _stRoster: StickySectionsHandle | null = null;

  bind(cb: DiffCallbacks, signal?: AbortSignal): void {
    this.cb = cb;
    if (!this._a) this._al();
    if (!this._stMain) {
      this._stMain = attachStickySections(this._N, signal ? { signal, maxMobileLevels: 1 } : { maxMobileLevels: 1 });
      this._stRoster = attachStickySections(this._aa, signal ? { signal, maxMobileLevels: 1 } : { maxMobileLevels: 1 });
      signal?.addEventListener('abort', () => { this._stMain = null; this._stRoster = null; }, { once: true });
    }
  }

  disconnectedCallback(): void {
    this._stMain?.destroy();
    this._stMain = null;
    this._stRoster?.destroy();
    this._stRoster = null;
  }

  getMainScroll(): HTMLElement | null { return this._a ? this._N : null; }
  getStepper(): HTMLElement | null { return this._a ? this._2 : null; }
  getTreeScroll(): HTMLElement | null { return this.panes.getTreeScroll(); }
  getFilterInput(): HTMLElement | null { return this.panes.getFilterInput(); }
  getComposerInput(): HTMLElement | null { return this.reviewDom.getComposerInput(); }
  getSplit(): ImpSplit | null { return this._a ? this._K : null; }
  findDiffView(tab: DiffTab, path: string, hunkId: string, sliceId?: string): ImpDiffView | null {
    return this.panes.findDiffViewForHunk(tab, path, hunkId, sliceId);
  }

  private _ak(open: boolean): void {
    this._ah = open;
    setAttr(this._l, 'data-expanded', open ? 'true' : 'false');
    setAttr(this._o, 'aria-expanded', open ? 'true' : 'false');
    setHidden(this._q, !open);
  }

  closeMorePop(): void {
    if (!this._a || !this._h.open) return;
    for (const s of [this._y, this._z, this._A, this._B]) {
      if (s.open) s.open = false;
    }
    this._h.open = false;
  }

  private _al(): void {
    ensureDiffComponents();
    this._a = true;
    const doc = this.ownerDocument;
    const cb = this.cb!;

    this._b = el(doc, 'div', 'df-picker-scroll');
    this._b.dataset['part'] = 'picker';
    this._b.hidden = true;

    this._d = el(doc, 'div', 'df-state-host');
    this._d.hidden = true;

    this._c = el(doc, 'div', 'df-change');
    this._c.hidden = true;

    this._l = el(doc, 'header', 'df-header');
    this._l.dataset['expanded'] = 'false';
    this._m = el(doc, 'div', 'df-title-row');
    this._n = el(doc, 'h1', 'df-title-heading');
    this._o = el(doc, 'button', 'df-title-toggle');
    this._o.type = 'button';
    this._o.dataset['action'] = 'toggle-header';
    this._o.setAttribute('aria-expanded', 'false');
    const detId = `df-hdr-det-${++hdrSeq}`;
    this._o.setAttribute('aria-controls', detId);
    this._o.addEventListener('click', () => this._ak(!this._ah));
    this._p = el(doc, 'span', 'df-title');
    this._o.append(mkChev(doc), this._p);
    this._n.appendChild(this._o);
    this._s = mkBadge(doc, '', 'neutral', 'outline');
    this._t = el(doc, 'code', 'df-ref df-mono');
    this._u = mkDelta(doc, 0, 0);
    this._w = mkBadge(doc, '', 'info');
    this._w.dataset['part'] = 'interdiff-badge';
    this._w.hidden = true;
    this._v = el(doc, 'a', 'df-ext-link', 'External');
    this._v.target = '_blank';
    this._v.rel = 'noopener noreferrer';
    this._v.appendChild(mkIcon(doc, 'external-link', 'sm'));
    this._v.hidden = true;
    this._m.append(this._n, this._s, this._u, this._w, this._v);

    this._q = el(doc, 'div', 'df-header-details');
    this._q.id = detId;
    this._q.dataset['part'] = 'header-details';
    this._q.hidden = true;
    this._r = el(doc, 'div', 'df-meta-row');
    this._r.appendChild(this._t);
    this._Q = el(doc, 'div', 'df-desc');
    this._R = el(doc, 'pre', 'df-desc-text');
    this._Q.appendChild(this._R);
    this._q.append(this._r, this._Q);
    this._l.append(this._m, this._q);

    this.bar = el(doc, 'div', 'df-bar');
    this.bar.dataset['part'] = 'toolbar';
    this._C = mkButton(doc, 'Outline', {
      variant: 'ghost', icon: 'folder', action: 'toggle-outline', onAction: () => cb.onToggleOutline(),
    });
    this._x = doc.createElement('imp-tabs') as ImpTabs;
    this._x.dataset['part'] = 'lens-tabs';
    this._x.setAttribute('variant', 'pill');
    this._x.setAttribute('aria-label', 'Diff lens');
    this._x.tabs = [{ id: 'tour', label: 'Tour' }, { id: 'files', label: 'Files' }];
    this._x.addEventListener('imp-change', (ev) => {
      const v = (ev as CustomEvent<TabsChangeDetail>).detail?.value;
      if (v === 'tour' || v === 'files') cb.onSelectTab(v);
    });
    this._y = mkSelect(doc, 'Change stack', 'stack-select', (v) => { if (v) cb.onSelectStack(v); });
    this._z = mkSelect(doc, 'Compare base revision', 'base-select', (v) => cb.onSelectBase(v));
    this._A = mkSelect(doc, 'Target revision', 'rev-select', (v) => cb.onSelectRev(v));
    this._B = mkSelect(doc, 'Checkout scope', 'scope-select', (v) => {
      if (v === 'worktree' || v === 'staged' || v === 'unstaged') cb.onSelectScope(v as DiffWorktreeScope);
    });
    this._e = el(doc, 'div', 'df-bar-selects');
    this._e.append(this._y, this._z, this._A, this._B);

    this._f = el(doc, 'div', 'df-ctrl-group');
    this._D = mkButton(doc, 'Split', { variant: 'ghost', action: 'toggle-mode', onAction: () => cb.onToggleMode() });
    this._E = mkButton(doc, 'Wrap', { variant: 'ghost', action: 'toggle-wrap', onAction: () => cb.onToggleWrap() });
    this._F = mkButton(doc, 'Ignore WS', { variant: 'ghost', action: 'toggle-ws', onAction: () => cb.onToggleIgnoreWs() });
    this._G = mkButton(doc, 'Blame', { variant: 'ghost', action: 'toggle-blame', onAction: () => cb.onToggleBlame() });
    this._H = mkButton(doc, 'Comment', {
      variant: 'ghost', icon: 'message-circle', action: 'comment-change',
      ariaLabel: 'Comment on change',
      onAction: () => { this.closeMorePop(); cb.onOpenChangeComment(); },
    });
    this._k = mkButton(doc, 'Sync', {
      variant: 'ghost', icon: 'refresh-cw', action: 'sync-review',
      ariaLabel: 'Sync review', onAction: () => cb.onSyncReview(),
    });
    this._g = mkButton(doc, '', {
      variant: 'ghost', icon: 'more-horizontal', iconOnly: true, action: 'toggle-more',
      part: 'more-btn', ariaLabel: 'More diff controls', onAction: () => {},
    });
    this._g.hidden = true;
    this._h = doc.createElement('imp-popover') as ImpPopover;
    this._h.className = 'df-more-pop';
    this._h.dataset['part'] = 'more-popover';
    this._h.setAttribute('placement', 'bottom-end');
    this._h.setAttribute('aria-label', 'Diff controls');
    this._h.anchor = this._g;
    this._i = el(doc, 'div', 'df-more-selects');
    this._j = el(doc, 'div', 'df-more-actions');
    this._h.append(this._i, this._j);
    this._I = mkButton(doc, 'Review (0)', {
      variant: 'primary', action: 'open-review', part: 'review-btn',
      onAction: () => cb.onSetReviewDrawerOpen(true),
    });
    this._f.append(this._D, this._E, this._F, this._G, this._H, this._g, this._I);
    this.bar.append(this._C, this._x, this._e, this._f, this._h);

    this._J = el(doc, 'div', 'df-review-bar');
    this._J.dataset['part'] = 'review-bar';
    this._J.hidden = true;

    this._K = doc.createElement('imp-split') as ImpSplit;
    this._K.className = 'df-split';
    this._K.setAttribute('orientation', 'horizontal');
    this._K.sizes = [0.24, 0.76];
    this._K.minPx = [240, 560];
    this._K.collapsible = [true, false];

    this._L = el(doc, 'aside', 'df-outline-dock');
    this._L.setAttribute('aria-label', 'Diff outline');
    this._L.setAttribute('label', 'outline');
    this._M = el(doc, 'div', 'df-outline');
    this._L.appendChild(this._M);

    // Direct children of <imp-split> must omit `data-part` (split.ts treats `[data-part]` as internal chrome).
    const mainPane = el(doc, 'div', 'df-main-pane');
    mainPane.setAttribute('label', 'diff');
    this._N = el(doc, 'div', 'df-scroll');
    this._N.dataset['part'] = 'scroll';
    this._N.tabIndex = -1;
    this._O = el(doc, 'div', 'df-main');
    this._P = el(doc, 'div', 'df-banners');
    this._S = el(doc, 'div', 'df-tour-intro');
    this._U = el(doc, 'div', 'df-thread-stack');
    this._U.dataset['part'] = 'change-threads';
    this._V = el(doc, 'div', 'df-stream');
    this._W = el(doc, 'div', 'df-tail-threads');
    this._X = el(doc, 'section', 'df-tail-sec');
    this._X.dataset['part'] = 'outdated-threads';
    this._X.dataset['impStickySection'] = '1';
    this._Y = el(doc, 'h2', 'df-sec-title imp-section-sticky-head');
    this._Y.dataset['impStickyHead'] = '1';
    this._Y.dataset['impStickyCollapsed'] = 'false';
    this._Z = el(doc, 'section', 'df-tail-sec');
    this._Z.dataset['part'] = 'detached-threads';
    this._Z.dataset['impStickySection'] = '1';
    this._0 = el(doc, 'h2', 'df-sec-title imp-section-sticky-head');
    this._0.dataset['impStickyHead'] = '1';
    this._0.dataset['impStickyCollapsed'] = 'false';
    this._1 = el(doc, 'div', 'df-media-slot');
    this._O.append(this._P, this._S, this._U, this._V, this._W, this._1);
    this._N.append(this._l, this._J, this._O);
    mainPane.appendChild(this._N);

    this._K.append(this._L, mainPane);

    this._2 = el(doc, 'nav', 'df-stepper');
    this._2.dataset['part'] = 'mobile-stepper';
    this._2.setAttribute('aria-label', 'Hunk navigation');
    const stepOutline = mkButton(doc, '', {
      variant: 'ghost', icon: 'folder', iconOnly: true, action: 'stepper-outline',
      ariaLabel: 'Open outline', onAction: () => cb.onSetOutlineOpen(true),
    });
    this._4 = mkButton(doc, 'Prev', {
      variant: 'ghost', action: 'step-prev', ariaLabel: 'Previous hunk', onAction: () => cb.onStepHunk(-1),
    });
    this._3 = el(doc, 'span', 'df-step-label', 'Hunk 0/0');
    this._5 = mkButton(doc, 'Next', {
      variant: 'ghost', action: 'step-next', ariaLabel: 'Next hunk', onAction: () => cb.onStepHunk(1),
    });
    this._6 = mkButton(doc, 'Review (0)', {
      variant: 'outline', action: 'stepper-review', onAction: () => cb.onSetReviewDrawerOpen(true),
    });
    this._2.append(stepOutline, this._4, this._3, this._5, this._6);

    this._c.append(this.bar, this._K, this._2);

    this._7 = doc.createElement('imp-sheet') as ImpSheet;
    this._7.dataset['part'] = 'outline-sheet';
    this._7.title = 'Outline';
    this._7.addEventListener('imp-close', (ev) => { if (ev.target === this._7) cb.onSetOutlineOpen(false); });

    this._8 = doc.createElement('imp-drawer') as ImpDrawer;
    this._8.dataset['part'] = 'outline-drawer';
    this._8.setAttribute('side', 'start');
    this._8.title = 'Outline';
    this._8.addEventListener('imp-close', (ev) => { if (ev.target === this._8) cb.onSetOutlineOpen(false); });

    this._9 = doc.createElement('imp-sheet') as ImpSheet;
    this._9.dataset['part'] = 'roster-sheet';
    this._9.title = 'Reviewers & checks';
    this._aa = el(doc, 'div', 'df-sheet-body');
    this._9.appendChild(this._aa);
    this._9.addEventListener('imp-close', (ev) => { if (ev.target === this._9) cb.onSetRosterOpen(false); });

    this._ad = el(doc, 'div', 'df-drawer-body');
    this._ab = doc.createElement('imp-drawer') as ImpDrawer;
    this._ab.dataset['part'] = 'review-drawer';
    this._ab.setAttribute('side', 'end');
    this._ab.setAttribute('size', 'lg');
    this._ab.title = 'Review';
    this._ab.appendChild(this._ad);
    this._ab.addEventListener('imp-close', (ev) => { if (ev.target === this._ab) cb.onSetReviewDrawerOpen(false); });

    this._ac = doc.createElement('imp-sheet') as ImpSheet;
    this._ac.dataset['part'] = 'review-sheet';
    this._ac.title = 'Review';
    this._ac.addEventListener('imp-close', (ev) => { if (ev.target === this._ac) cb.onSetReviewDrawerOpen(false); });

    this.append(
      this._b, this._d, this._c,
      this._7, this._8, this._9, this._ab, this._ac,
    );
  }

  private _am(): void {
    if (!this._p.textContent && !this._V.firstChild && !this._J.firstChild && !this._P.firstChild) return;
    setText(this._p, '');
    setText(this._t, '');
    setText(this._R, '');
    for (const h of [this._V, this._U, this._W, this._P, this._S, this._1, this._J, this._aa]) {
      if (h.firstChild) syncChildren(h, []);
    }
    this._T = null;
    this._J.hidden = true;
    delete this._J.dataset['sig'];
    this._ae = '';
    this._af = '';
    this._ag = '';
    this.panes.clearOutline();
    this.panes.prune(new Set(), new Set());
    this.reviewDom.prune(new Set(), new Set());
  }

  render(state: DiffUiState, tIdx: TourIndex, thIdx: ThreadIndex): void {
    if (!this._a || !this.cb) return;
    const doc = this.ownerDocument;
    const cb = this.cb;
    const mobile = state.viewportWidth < 600;
    const wide = state.viewportWidth >= 1120;
    const inlineControls = state.viewportWidth >= 1280;
    const canSplit = state.viewportWidth >= 1024;
    setAttr(this, 'data-tier', mobile ? 'mobile' : wide ? 'wide' : 'tablet');
    setAttr(this, 'data-tab', state.activeTab);
    if (this._h.open && this.closest('[hidden], [data-pane-inactive="true"]')) this.closeMorePop();

    if (!state.route.change || !state.snapshot) {
      this.closeMorePop();
      for (const ov of [this._7, this._8, this._9, this._ab, this._ac]) {
        if (ov.open) ov.open = false;
      }
      this._ak(false);
      this._ai = false;
      this._aj = '';
      if (this._o.title) this._o.title = '';
    }

    if (!state.snapshot) this._am();

    if (!state.route.change) {
      setAttr(this, 'data-load-state', state.picker ? 'ready' : state.pickerError ? 'error' : state.pickerLoadingVisible ? 'skeleton' : 'quiet');
      setHidden(this._b, false);
      setHidden(this._d, true);
      if (this._d.firstChild) syncChildren(this._d, []);
      setHidden(this._c, true);
      this.panes.syncHiddenFilter(state.route.q, state.route.filter);
      this.picker.sync(this._b, state, cb);
      return;
    }
    setHidden(this._b, true);
    if (!state.picker && this._b.firstChild) this.picker.sync(this._b, state, cb);

    const snap = state.snapshot;
    if (!snap) {
      setAttr(this, 'data-load-state', state.error ? 'error' : state.loadingVisible ? 'skeleton' : 'quiet');
      setHidden(this._c, true);
      setHidden(this._d, false);
      if (state.error) {
        const actions = el(doc, 'div', 'df-link-row');
        actions.append(
          mkButton(doc, 'Retry', { variant: 'primary', onAction: () => cb.onRetry() }),
          mkButton(doc, 'All changes', { variant: 'ghost', onAction: () => cb.onOpenChange('') }),
        );
        syncChildren(this._d, [mkStateCard(doc, state.offline ? 'offline' : 'error', 'Could not open diff', state.error, actions)]);
      } else {
        syncDelayedSkeleton(this._d, 6, state.loadingVisible);
      }
      return;
    }
    setAttr(this, 'data-load-state', 'ready');
    const wasHidden = this._c.hidden;
    setHidden(this._d, true);
    if (this._d.firstChild) syncChildren(this._d, []);
    setHidden(this._c, false);

    if (snap.change_key !== this._aj) {
      this._aj = snap.change_key;
      this._ak(false);
      this._ai = false;
      this.closeMorePop();
    }

    const titleText = snap.title || shortChangeRef(snap.change_ref);
    setText(this._p, titleText);
    setAttr(this._o, 'title', titleText);
    setText(this._s, snap.state);
    setAttr(this._s, 'tone', snap.state === 'landed' ? 'ok' : snap.state === 'pending' ? 'info' : 'neutral');
    setText(this._t, shortChangeRef(snap.change_ref));
    syncDelta(this._u, snap.stats.added, snap.stats.deleted);
    if (mobile) {
      syncChildren(this._r, [this._s, this._t, this._v]);
      syncChildren(this._m, [this._n, this._u, this._w]);
    } else {
      syncChildren(this._m, [this._n, this._s, this._u, this._w, this._v]);
      syncChildren(this._r, [this._t]);
    }

    if (snap.interdiff) {
      const im = INTERDIFF_META[snap.interdiff.kind];
      setHidden(this._w, false);
      setText(this._w, `${im.label} (${snap.interdiff.from_rev} \u2192 ${snap.interdiff.to_rev})`);
      setAttr(this._w, 'tone', im.tone);
      setAttr(this._w, 'data-kind', snap.interdiff.kind);
      setAttr(this._w, 'title', snap.interdiff.note || im.detail);
    } else {
      setHidden(this._w, true);
    }

    const ext = snap.external_url || state.review?.review.external_url;
    if (isSafeExternalUrl(ext)) {
      setHidden(this._v, false);
      setAttr(this._v, 'href', ext);
    } else {
      setHidden(this._v, true);
    }

    // Workbench topbar suppresses viewTabs at breadcrumb depth > 1 (active change), so keep lens tabs visible here.
    setHidden(this._x, false);
    if (this._x.value !== state.activeTab) this._x.value = state.activeTab;

    const stack = snap.stack;
    if (stack && stack.entries.length > 1) {
      setHidden(this._y, false);
      const opts = stack.entries.map((e, i) => ({
        value: e.change_ref,
        label: `${i + 1}/${stack.entries.length}: ${e.label || e.title}`,
      }));
      if (stack.cumulative_ref) opts.push({ value: stack.cumulative_ref, label: `All ${stack.entries.length} (cumulative)` });
      const activeRef = stack.cumulative && stack.cumulative_ref
        ? stack.cumulative_ref
        : (stack.entries[stack.active_idx]?.change_ref ?? snap.change_ref);
      syncSelect(this._y, opts, activeRef);
    } else {
      setHidden(this._y, true);
    }

    const revs = snap.revisions.length ? snap.revisions : [snap.rev];
    const revOpts = revs.map((r) => ({ value: r.rev_id, label: r.label || `rev ${r.rev_id}` }));
    setHidden(this._A, revs.length <= 1);
    if (!this._A.hidden) syncSelect(this._A, revOpts, state.route.rev || snap.rev.rev_id);

    const lastSeen = state.progress?.last_seen_rev ?? '';
    const hasPriorSeen = Boolean(lastSeen && lastSeen !== snap.rev.rev_id);
    const bOpts = [{ value: '', label: 'Base: parent' }];
    if (hasPriorSeen) bOpts.push({ value: 'last_seen', label: `Since last seen (rev ${lastSeen})` });
    for (const r of revs) if (r.rev_id !== snap.rev.rev_id) bOpts.push({ value: r.rev_id, label: `Base: ${r.label || `rev ${r.rev_id}`}` });
    if (state.route.base && !bOpts.some((o) => o.value === state.route.base)) {
      bOpts.push({ value: state.route.base, label: `Base: rev ${state.route.base}` });
    }
    const showBase = Boolean(snap.caps.interdiff && bOpts.length > 1);
    setHidden(this._z, !showBase);
    if (showBase) syncSelect(this._z, bOpts, state.route.base);

    setHidden(this._B, !snap.caps.staged_index);
    if (snap.caps.staged_index) syncSelect(this._B, SCOPE_OPTS, normalizeWorktreeScope(state.route.scope));

    setHidden(this._D, !canSplit);
    setButtonLabel(this._D, state.mode === 'split' ? 'Unified' : 'Split');
    setAttr(this._D, 'aria-pressed', state.mode === 'split' ? 'true' : 'false');
    setAttr(this._E, 'aria-pressed', state.wrap ? 'true' : 'false');
    setHidden(this._F, false);
    setAttr(this._F, 'aria-pressed', state.ignoreWhitespace ? 'true' : 'false');
    setHidden(this._G, !snap.caps.blame || mobile);
    setAttr(this._G, 'aria-pressed', state.showBlame ? 'true' : 'false');
    setHidden(this._C, mobile);
    setAttr(this._C, 'aria-expanded', (wide ? !state.outlineCollapsed : state.outlineOpen) ? 'true' : 'false');

    const reviewCount = state.drafts.length + state.selectedComments.size;
    const reviewLbl = `Review (${reviewCount})`;
    setButtonLabel(this._I, reviewLbl);
    setButtonLabel(this._6, reviewLbl);
    setHidden(this._I, mobile);

    const sels = [this._y, this._z, this._A, this._B];
    const hasAnySel = sels.some((s) => !s.hidden);
    if (inlineControls) {
      this.closeMorePop();
      syncChildren(this._e, sels);
      setHidden(this._e, !hasAnySel);
      setHidden(this._i, true);
      syncChildren(this._f, [this._D, this._E, this._F, this._G, this._H, this._g, this._I]);
      if (this._k.parentNode) this._k.remove();
      setHidden(this._g, true);
    } else {
      syncChildren(this._i, sels);
      setHidden(this._i, !hasAnySel);
      setHidden(this._e, true);
      const popActs: HTMLElement[] = [this._F, this._G, this._H];
      if (mobile && state.canSyncReview) {
        setButtonLabel(this._k, state.syncingReview ? 'Syncing\u2026' : 'Sync');
        setBoolAttr(this._k, 'disabled', state.syncingReview || state.offline);
        setBoolAttr(this._k, 'loading', state.syncingReview);
        popActs.push(this._k);
      }
      syncChildren(this._j, popActs);
      syncChildren(this._f, [this._D, this._E, this._g, this._I]);
      setHidden(this._g, false);
      const hasActiveMore = Boolean(
        state.ignoreWhitespace || (!this._G.hidden && state.showBlame) || state.route.base ||
        (snap.caps.staged_index && normalizeWorktreeScope(state.route.scope) !== 'worktree'),
      );
      setAttr(this._g, 'data-has-active', hasActiveMore ? 'true' : null);
    }

    syncReviewBar(this._J, state, cb);
    if (mobile) {
      if (this._J.parentElement !== this.bar) moveChild(this.bar, this._J, this._e);
    } else if (this._J.parentElement !== this._N) {
      moveChild(this._N, this._J, this._O);
    }

    // Place single shared outline node in desktop dock, tablet drawer, or mobile sheet.
    const outlineTarget = wide ? this._L : mobile ? this._7 : this._8;
    const tierMoved = this._M.parentElement !== outlineTarget;
    if (tierMoved) moveChild(outlineTarget, this._M, null);
    const hideDock = !wide || state.outlineCollapsed;
    const nextHide = hideDock ? 'true' : 'false';
    // Keep `outlineDock.hidden = false` so <imp-split> retains 2 tracks and preserves saved `sizes`.
    const prevHide = this._K.getAttribute('data-outline-hidden');
    const instantDock = wasHidden || prevHide === null || tierMoved;
    const applyDock = (): void => { this._K.collapsed = hideDock ? [0] : []; };
    if (hideDock) {
      if (wasHidden || prevHide !== nextHide) { if (instantDock) withHydrating(applyDock); else applyDock(); }
      setAttr(this._K, 'data-outline-hidden', nextHide);
    } else {
      setAttr(this._K, 'data-outline-hidden', nextHide);
      if (wasHidden || prevHide !== nextHide) { if (instantDock) withHydrating(applyDock); else applyDock(); }
    }
    const syncOutlineOv = (): void => {
      if (this._7.open !== (mobile && state.outlineOpen)) this._7.open = mobile && state.outlineOpen;
      if (this._8.open !== (!mobile && !wide && state.outlineOpen)) this._8.open = !mobile && !wide && state.outlineOpen;
    };
    if (wasHidden || tierMoved) withHydrating(syncOutlineOv); else syncOutlineOv();

    const filtered = filterFiles(snap.files, {
      filter: state.route.filter, q: state.route.q, reviewed: state.reviewedHashes,
      fileDiffs: state.fileDiffs, fileCounts: thIdx.fileCounts, hasPriorSeen,
    });
    this.panes.syncOutline(this._M, state, filtered, tIdx, thIdx, cb);

    // Banners (truncated, orphan_dist_only, since-last-seen, pending guided tour, notice, multi-hunk).
    const bSig = JSON.stringify([
      snap.truncated?.reason ?? '', Boolean(snap.stats.orphan_dist_only),
      hasPriorSeen && !state.route.base && Boolean(snap.caps.interdiff) ? lastSeen : '',
      state.pendingTour?.tour_id ?? '', state.notice ?? '', state.multiHunkSpans.length,
    ]);
    if (this._ae !== bSig) {
      this._ae = bSig;
      const bs: HTMLElement[] = [];
      if (snap.truncated) {
        const t = snap.truncated;
        const c = mkCallout(doc, 'warning', 'Diff manifest truncated',
          `${t.reason} (indexed ${t.indexed_files} files, ${formatBytes(t.indexed_bytes)}).`);
        c.dataset['part'] = 'truncated-callout';
        bs.push(c);
      }
      if (snap.stats.orphan_dist_only) {
        const c = mkCallout(doc, 'warning', 'Generated-only change',
          'Only generated output files changed without matching source edits. Files stay expanded for inspection.');
        c.dataset['part'] = 'orphan-callout';
        bs.push(c);
      }
      if (hasPriorSeen && !state.route.base && snap.caps.interdiff) {
        bs.push(mkCallout(doc, 'info', `Updated since rev ${lastSeen}`, 'Compare only edits made since your last visit.',
          mkButton(doc, `View delta since rev ${lastSeen}`, { variant: 'outline', action: 'view-last-seen', onAction: () => cb.onSelectBase('last_seen') })));
      }
      if (state.pendingTour) {
        bs.push(mkCallout(doc, 'info', 'Guided tour ready', 'A newly synthesized tour is available for this snapshot.',
          mkButton(doc, 'Guided tour ready \u2014 switch', { variant: 'primary', action: 'accept-tour', onAction: () => cb.onAcceptPendingTour() })));
      }
      if (state.multiHunkSpans.length > 0) {
        bs.push(mkCallout(doc, 'info', `${state.multiHunkSpans.length} hunk(s) queued`, 'Press c to open a multi-hunk comment or Escape to clear.'));
      }
      if (state.notice) {
        bs.push(mkCallout(doc, 'success', state.notice, '',
          mkButton(doc, 'Dismiss', { variant: 'ghost', onAction: () => cb.onDismissNotice() })));
      }
      this._P.hidden = bs.length === 0;
      syncChildren(this._P, bs);
    }

    setHidden(this._Q, !snap.description.trim());
    setText(this._R, snap.description);

    // Tour overview strip (collapsed by default; badges synthesized prose as generated guidance).
    if (state.activeTab === 'tour' && state.tour) {
      setHidden(this._S, false);
      const cov = state.tour.coverage;
      const covLbl = formatCoverageLabel(cov);
      const covOk = isCoverageVerified(cov);
      const overview = state.tour.overview.trim();
      const iSig = `${state.tour.tour_id}:${state.tour.source}:${state.tour.ordering}:${overview}:${wide}:${covLbl}:${covOk}`;
      if (this._af !== iSig) {
        this._af = iSig;
        const srcLbl = state.tour.source === 'synthesized'
          ? 'Generated guidance'
          : state.tour.source === 'hybrid' ? 'Hybrid guidance' : 'Deterministic tour';
        const srcBadge = mkBadge(doc, srcLbl, state.tour.source === 'deterministic' ? 'neutral' : 'info', 'outline');
        const orderEl = el(doc, 'span', 'df-muted df-tour-order', `Ordering: ${state.tour.ordering}`);
        let cbBadge: ImpBadge | null = null;
        if (!wide) {
          cbBadge = mkBadge(doc, covLbl, covOk ? 'ok' : 'warn', 'outline');
          cbBadge.dataset['part'] = 'coverage-badge';
          cbBadge.title = covLbl;
        }
        if (overview) {
          const det = el(doc, 'details', 'df-tour-details');
          det.dataset['part'] = 'tour-overview';
          det.open = this._ai;
          det.addEventListener('toggle', () => { if (this._T === det) this._ai = det.open; });
          const sum = el(doc, 'summary', 'df-tour-sum');
          sum.append(mkChev(doc), srcBadge);
          if (cbBadge) sum.appendChild(cbBadge);
          else sum.appendChild(orderEl);
          sum.appendChild(el(doc, 'span', 'df-tour-hint', 'Overview'));
          const body = el(doc, 'div', 'df-tour-body');
          if (!wide) {
            body.append(orderEl, el(doc, 'span', 'df-muted df-mono', covLbl));
          }
          body.appendChild(el(doc, 'p', 'df-rationale', overview));
          det.append(sum, body);
          this._T = det;
          syncChildren(this._S, [det]);
        } else {
          this._T = null;
          const row = el(doc, 'div', 'df-tour-intro-head');
          row.appendChild(srcBadge);
          if (cbBadge) row.appendChild(cbBadge);
          row.appendChild(orderEl);
          syncChildren(this._S, [row]);
        }
      } else if (this._T && this._T.open !== this._ai) {
        this._T.open = this._ai;
      }
    } else {
      setHidden(this._S, true);
    }

    // Change-level threads, drafts, and composer.
    const ct: HTMLElement[] = [];
    for (const th of thIdx.changeLevel) ct.push(this.reviewDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb));
    for (const d of state.drafts) {
      if (state.composer?.editingDraftId === d.id) continue;
      if (d.anchor.kind === 'change') ct.push(this.reviewDom.syncDraftCard(doc, d, cb));
    }
    if (state.composer?.anchor.kind === 'change') ct.push(this.reviewDom.syncComposer(doc, state.composer, state.submitting, cb));
    setHidden(this._U, ct.length === 0);
    syncChildren(this._U, ct);

    // Main stream: Files or Tour.
    if (state.activeTab === 'files') {
      if (!filtered.length) {
        const isFiltered = hasActiveFileFilter(state.route.filter, state.route.q);
        syncChildren(this._V, [mkStateCard(
          doc, 'empty', isFiltered ? 'No matching files' : 'Empty diff',
          isFiltered ? 'Clear the active filter or query to view all changed files.' : 'This snapshot contains no changed files.',
          isFiltered ? mkButton(doc, 'Clear filters', { variant: 'outline', action: 'clear-filter', onAction: () => { cb.onAuthorFilter(''); cb.onFilterChange('all'); cb.onQueryChange(''); } }) : undefined,
        )]);
      } else {
        syncChildren(this._V, filtered.map((f) => this.panes.syncFileCard(doc, f, state, tIdx, thIdx, this.reviewDom, cb)));
      }
    } else if (state.tour) {
      syncChildren(this._V, state.tour.slices.map((s, i) => this.panes.syncSliceCard(doc, s, i, state, tIdx, thIdx, this.reviewDom, cb)));
    } else if (state.tourError) {
      syncChildren(this._V, [mkStateCard(doc, 'error', 'Could not load tour', state.tourError,
        mkButton(doc, 'Switch to Files', { variant: 'primary', onAction: () => cb.onSelectTab('files') }))]);
    } else {
      syncDelayedSkeleton(this._V, 5, state.loadingVisible);
    }

    // Outdated (missing file) & detached (Prior tour) thread groups (reused to preserve mounted DOM).
    const tail: HTMLElement[] = [];
    if (thIdx.outdatedChange.length) {
      setText(this._Y, `Outdated comments (${thIdx.outdatedChange.length})`);
      syncChildren(this._X, [
        this._Y,
        ...thIdx.outdatedChange.map((th) => this.reviewDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb)),
      ]);
      tail.push(this._X);
    }
    if (thIdx.detached.length) {
      setText(this._0, `Prior tour comments (${thIdx.detached.length})`);
      syncChildren(this._Z, [
        this._0,
        ...thIdx.detached.map((th) => this.reviewDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb)),
      ]);
      tail.push(this._Z);
    }
    setHidden(this._W, tail.length === 0);
    syncChildren(this._W, tail);

    const mSig = `${snap.rev.snapshot_hash}:${snap.media?.length ?? 0}:${state.mediaUrls.size}`;
    if (this._ag !== mSig) {
      this._ag = mSig;
      const vc = renderVisualChecks(doc, snap, state, cb);
      setHidden(this._1, !vc);
      syncChildren(this._1, vc ? [vc] : []);
    }

    // Mobile sticky stepper (hidden + inert when virtual keyboard is open).
    const order = state.activeTab === 'tour' ? tIdx.tourOrderHunks : tIdx.filesOrderHunks;
    const curIdx = state.activeHunkId ? order.indexOf(state.activeHunkId) : -1;
    const hideStepper = !mobile || state.keyboardOpen;
    setHidden(this._2, hideStepper);
    if (this._2.inert !== hideStepper) this._2.inert = hideStepper;
    setText(this._3, order.length ? `Hunk ${Math.max(1, curIdx + 1)}/${order.length}` : 'Hunk 0/0');
    setBoolAttr(this._4, 'disabled', order.length === 0 || curIdx <= 0);
    setBoolAttr(this._5, 'disabled', order.length === 0 || curIdx >= order.length - 1);

    // Roster sheet & Review (N) drawer/sheet.
    if (state.rosterOpen) syncRosterDetail(this._aa, state, cb);
    if (this._9.open !== state.rosterOpen) this._9.open = state.rosterOpen;

    const revTarget = mobile ? this._ac : this._ab;
    const revMoved = this._ad.parentElement !== revTarget;
    if (revMoved) moveChild(revTarget, this._ad, null);
    if (this._ab.title !== reviewLbl) this._ab.title = reviewLbl;
    if (this._ac.title !== reviewLbl) this._ac.title = reviewLbl;
    if (state.reviewDrawerOpen) this.reviewDom.syncReviewDrawer(this._ad, state, thIdx, cb);
    const syncRevOv = (): void => {
      if (this._ab.open !== (!mobile && state.reviewDrawerOpen)) this._ab.open = !mobile && state.reviewDrawerOpen;
      if (this._ac.open !== (mobile && state.reviewDrawerOpen)) this._ac.open = mobile && state.reviewDrawerOpen;
    };
    if (wasHidden || revMoved) withHydrating(syncRevOv); else syncRevOv();

    this.panes.prune(new Set(snap.files.map((f) => f.path)), new Set(state.tour?.slices.map((s) => s.slice_id) ?? []));
    this.reviewDom.prune(new Set(thIdx.byId.keys()), new Set(state.drafts.map((d) => d.id)));
    this._stMain?.measure();
    if (state.rosterOpen) this._stRoster?.measure();
  }
}

export function defineDiffPage(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_DIFF_PAGE_TAG)) {
    customElements.define(IMP_DIFF_PAGE_TAG, ImpDiffPage);
  }
}
