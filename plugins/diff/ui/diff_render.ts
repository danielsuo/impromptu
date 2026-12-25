// plugins/diff/ui/diff_render.ts — Pure synchronous `<imp-diff-page>` shell renderer (*_render.ts).
// Coordinates header, switchers, banners, review bar, desktop <imp-split>, mobile/tablet sheets &
// drawers, and sticky thumb stepper with keyed DOM preservation across live SSE ticks.

import type { ImpBadge } from '@imp/components/badge';
import type { ImpDiffView } from '@imp/components/diff_view';
import type { ImpDrawer } from '@imp/components/drawer';
import { moveChild } from '@imp/components/element';
import type { ImpPopover } from '@imp/components/popover';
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
import { DiffPickerDom, mkCallout, mkStateCard, renderVisualChecks } from './diff_media_render.js';
import { DiffPanesDom } from './diff_panes_render.js';
import { DiffReviewDom, syncReviewBar, syncRosterDetail } from './diff_review_render.js';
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
  private built = false;
  private cb: DiffCallbacks | null = null;
  readonly picker = new DiffPickerDom();
  readonly panes = new DiffPanesDom();
  readonly reviewDom = new DiffReviewDom();

  private pickerHost!: HTMLElement;
  private changeHost!: HTMLElement;
  private stateHost!: HTMLElement;
  private bar!: HTMLElement;
  private barSelects!: HTMLElement;
  private barActions!: HTMLElement;
  private moreBtn!: HTMLElement;
  private morePop!: ImpPopover;
  private moreSelects!: HTMLElement;
  private moreActions!: HTMLElement;
  private moreSyncBtn!: HTMLElement;
  private header!: HTMLElement;
  private titleRow!: HTMLElement;
  private titleHeading!: HTMLElement;
  private titleToggle!: HTMLButtonElement;
  private titleEl!: HTMLElement;
  private headerDetails!: HTMLElement;
  private metaRow!: HTMLElement;
  private stateBadge!: ImpBadge;
  private refEl!: HTMLElement;
  private deltaEl!: HTMLElement;
  private extLink!: HTMLAnchorElement;
  private interdiffBadge!: ImpBadge;
  private tabsEl!: ImpTabs;
  private stackSel!: ImpSelect;
  private baseSel!: ImpSelect;
  private revSel!: ImpSelect;
  private scopeSel!: ImpSelect;
  private outlineBtn!: HTMLElement;
  private modeBtn!: HTMLElement;
  private wrapBtn!: HTMLElement;
  private wsBtn!: HTMLElement;
  private blameBtn!: HTMLElement;
  private commentBtn!: HTMLElement;
  private reviewBtn!: HTMLElement;
  private reviewBar!: HTMLElement;
  private split!: ImpSplit;
  private outlineDock!: HTMLElement;
  private outlineContent!: HTMLElement;
  private mainScroll!: HTMLElement;
  private mainInner!: HTMLElement;
  private banners!: HTMLElement;
  private descBox!: HTMLElement;
  private descText!: HTMLElement;
  private tourIntro!: HTMLElement;
  private tourOverviewDet: HTMLDetailsElement | null = null;
  private changeThreads!: HTMLElement;
  private stream!: HTMLElement;
  private tailThreads!: HTMLElement;
  private outdatedSec!: HTMLElement;
  private outdatedTitle!: HTMLElement;
  private detachedSec!: HTMLElement;
  private detachedTitle!: HTMLElement;
  private mediaSlot!: HTMLElement;
  private stepper!: HTMLElement;
  private stepLabel!: HTMLElement;
  private stepPrev!: HTMLElement;
  private stepNext!: HTMLElement;
  private stepReview!: HTMLElement;
  private outlineSheet!: ImpSheet;
  private outlineDrawer!: ImpDrawer;
  private rosterSheet!: ImpSheet;
  private rosterBody!: HTMLElement;
  private reviewDrawer!: ImpDrawer;
  private reviewSheet!: ImpSheet;
  private reviewContent!: HTMLElement;
  private bannerSig = '';
  private introSig = '';
  private mediaSig = '';
  private headerOpen = false;
  private overviewOpen = false;
  private lastChangeKey = '';

  bind(cb: DiffCallbacks): void {
    this.cb = cb;
    if (!this.built) this.build();
  }

  getMainScroll(): HTMLElement | null { return this.built ? this.mainScroll : null; }
  getStepper(): HTMLElement | null { return this.built ? this.stepper : null; }
  getTreeScroll(): HTMLElement | null { return this.panes.getTreeScroll(); }
  getFilterInput(): HTMLElement | null { return this.panes.getFilterInput(); }
  getComposerInput(): HTMLElement | null { return this.reviewDom.getComposerInput(); }
  getSplit(): ImpSplit | null { return this.built ? this.split : null; }
  findDiffView(tab: DiffTab, path: string, hunkId: string, sliceId?: string): ImpDiffView | null {
    return this.panes.findDiffViewForHunk(tab, path, hunkId, sliceId);
  }

  private setHeaderOpen(open: boolean): void {
    this.headerOpen = open;
    setAttr(this.header, 'data-expanded', open ? 'true' : 'false');
    setAttr(this.titleToggle, 'aria-expanded', open ? 'true' : 'false');
    setHidden(this.headerDetails, !open);
  }

  closeMorePop(): void {
    if (!this.built || !this.morePop.open) return;
    for (const s of [this.stackSel, this.baseSel, this.revSel, this.scopeSel]) {
      if (s.open) s.open = false;
    }
    this.morePop.open = false;
  }

  private build(): void {
    ensureDiffComponents();
    this.built = true;
    const doc = this.ownerDocument;
    const cb = this.cb!;

    this.pickerHost = el(doc, 'div', 'df-picker-scroll');
    this.pickerHost.dataset['part'] = 'picker';
    this.pickerHost.hidden = true;

    this.stateHost = el(doc, 'div', 'df-state-host');
    this.stateHost.hidden = true;

    this.changeHost = el(doc, 'div', 'df-change');
    this.changeHost.hidden = true;

    this.header = el(doc, 'header', 'df-header');
    this.header.dataset['expanded'] = 'false';
    this.titleRow = el(doc, 'div', 'df-title-row');
    this.titleHeading = el(doc, 'h1', 'df-title-heading');
    this.titleToggle = el(doc, 'button', 'df-title-toggle');
    this.titleToggle.type = 'button';
    this.titleToggle.dataset['action'] = 'toggle-header';
    this.titleToggle.setAttribute('aria-expanded', 'false');
    const detId = `df-hdr-det-${++hdrSeq}`;
    this.titleToggle.setAttribute('aria-controls', detId);
    this.titleToggle.addEventListener('click', () => this.setHeaderOpen(!this.headerOpen));
    this.titleEl = el(doc, 'span', 'df-title');
    this.titleToggle.append(mkChev(doc), this.titleEl);
    this.titleHeading.appendChild(this.titleToggle);
    this.stateBadge = mkBadge(doc, '', 'neutral', 'outline');
    this.refEl = el(doc, 'code', 'df-ref df-mono');
    this.deltaEl = mkDelta(doc, 0, 0);
    this.interdiffBadge = mkBadge(doc, '', 'info');
    this.interdiffBadge.dataset['part'] = 'interdiff-badge';
    this.interdiffBadge.hidden = true;
    this.extLink = el(doc, 'a', 'df-ext-link', 'External');
    this.extLink.target = '_blank';
    this.extLink.rel = 'noopener noreferrer';
    this.extLink.appendChild(mkIcon(doc, 'external-link', 'sm'));
    this.extLink.hidden = true;
    this.titleRow.append(this.titleHeading, this.stateBadge, this.deltaEl, this.interdiffBadge, this.extLink);

    this.headerDetails = el(doc, 'div', 'df-header-details');
    this.headerDetails.id = detId;
    this.headerDetails.dataset['part'] = 'header-details';
    this.headerDetails.hidden = true;
    this.metaRow = el(doc, 'div', 'df-meta-row');
    this.metaRow.appendChild(this.refEl);
    this.descBox = el(doc, 'div', 'df-desc');
    this.descText = el(doc, 'pre', 'df-desc-text');
    this.descBox.appendChild(this.descText);
    this.headerDetails.append(this.metaRow, this.descBox);
    this.header.append(this.titleRow, this.headerDetails);

    this.bar = el(doc, 'div', 'df-bar');
    this.bar.dataset['part'] = 'toolbar';
    this.outlineBtn = mkButton(doc, 'Outline', {
      variant: 'ghost', icon: 'folder', action: 'toggle-outline', onAction: () => cb.onToggleOutline(),
    });
    this.tabsEl = doc.createElement('imp-tabs') as ImpTabs;
    this.tabsEl.dataset['part'] = 'lens-tabs';
    this.tabsEl.setAttribute('variant', 'pill');
    this.tabsEl.setAttribute('aria-label', 'Diff lens');
    this.tabsEl.tabs = [{ id: 'tour', label: 'Tour' }, { id: 'files', label: 'Files' }];
    this.tabsEl.addEventListener('imp-change', (ev) => {
      const v = (ev as CustomEvent<TabsChangeDetail>).detail?.value;
      if (v === 'tour' || v === 'files') cb.onSelectTab(v);
    });
    this.stackSel = mkSelect(doc, 'Change stack', 'stack-select', (v) => { if (v) cb.onSelectStack(v); });
    this.baseSel = mkSelect(doc, 'Compare base revision', 'base-select', (v) => cb.onSelectBase(v));
    this.revSel = mkSelect(doc, 'Target revision', 'rev-select', (v) => cb.onSelectRev(v));
    this.scopeSel = mkSelect(doc, 'Checkout scope', 'scope-select', (v) => {
      if (v === 'worktree' || v === 'staged' || v === 'unstaged') cb.onSelectScope(v as DiffWorktreeScope);
    });
    this.barSelects = el(doc, 'div', 'df-bar-selects');
    this.barSelects.append(this.stackSel, this.baseSel, this.revSel, this.scopeSel);

    this.barActions = el(doc, 'div', 'df-ctrl-group');
    this.modeBtn = mkButton(doc, 'Split', { variant: 'ghost', action: 'toggle-mode', onAction: () => cb.onToggleMode() });
    this.wrapBtn = mkButton(doc, 'Wrap', { variant: 'ghost', action: 'toggle-wrap', onAction: () => cb.onToggleWrap() });
    this.wsBtn = mkButton(doc, 'Ignore WS', { variant: 'ghost', action: 'toggle-ws', onAction: () => cb.onToggleIgnoreWs() });
    this.blameBtn = mkButton(doc, 'Blame', { variant: 'ghost', action: 'toggle-blame', onAction: () => cb.onToggleBlame() });
    this.commentBtn = mkButton(doc, 'Comment', {
      variant: 'ghost', icon: 'message-circle', action: 'comment-change',
      ariaLabel: 'Comment on change',
      onAction: () => { this.closeMorePop(); cb.onOpenChangeComment(); },
    });
    this.moreSyncBtn = mkButton(doc, 'Sync', {
      variant: 'ghost', icon: 'refresh-cw', action: 'sync-review',
      ariaLabel: 'Sync review', onAction: () => cb.onSyncReview(),
    });
    this.moreBtn = mkButton(doc, '', {
      variant: 'ghost', icon: 'more-horizontal', iconOnly: true, action: 'toggle-more',
      part: 'more-btn', ariaLabel: 'More diff controls', onAction: () => {},
    });
    this.moreBtn.hidden = true;
    this.morePop = doc.createElement('imp-popover') as ImpPopover;
    this.morePop.className = 'df-more-pop';
    this.morePop.dataset['part'] = 'more-popover';
    this.morePop.setAttribute('placement', 'bottom-end');
    this.morePop.setAttribute('aria-label', 'Diff controls');
    this.morePop.anchor = this.moreBtn;
    this.moreSelects = el(doc, 'div', 'df-more-selects');
    this.moreActions = el(doc, 'div', 'df-more-actions');
    this.morePop.append(this.moreSelects, this.moreActions);
    this.reviewBtn = mkButton(doc, 'Review (0)', {
      variant: 'primary', action: 'open-review', part: 'review-btn',
      onAction: () => cb.onSetReviewDrawerOpen(true),
    });
    this.barActions.append(this.modeBtn, this.wrapBtn, this.wsBtn, this.blameBtn, this.commentBtn, this.moreBtn, this.reviewBtn);
    this.bar.append(this.outlineBtn, this.tabsEl, this.barSelects, this.barActions, this.morePop);

    this.reviewBar = el(doc, 'div', 'df-review-bar');
    this.reviewBar.dataset['part'] = 'review-bar';
    this.reviewBar.hidden = true;

    this.split = doc.createElement('imp-split') as ImpSplit;
    this.split.className = 'df-split';
    this.split.setAttribute('orientation', 'horizontal');
    this.split.sizes = [0.24, 0.76];
    this.split.minPx = [240, 560];
    this.split.collapsible = [true, false];

    this.outlineDock = el(doc, 'aside', 'df-outline-dock');
    this.outlineDock.setAttribute('aria-label', 'Diff outline');
    this.outlineDock.setAttribute('label', 'outline');
    this.outlineContent = el(doc, 'div', 'df-outline');
    this.outlineDock.appendChild(this.outlineContent);

    // Direct children of <imp-split> must omit `data-part` (split.ts treats `[data-part]` as internal chrome).
    const mainPane = el(doc, 'div', 'df-main-pane');
    mainPane.setAttribute('label', 'diff');
    this.mainScroll = el(doc, 'div', 'df-scroll');
    this.mainScroll.dataset['part'] = 'scroll';
    this.mainScroll.tabIndex = -1;
    this.mainInner = el(doc, 'div', 'df-main');
    this.banners = el(doc, 'div', 'df-banners');
    this.tourIntro = el(doc, 'div', 'df-tour-intro');
    this.changeThreads = el(doc, 'div', 'df-thread-stack');
    this.changeThreads.dataset['part'] = 'change-threads';
    this.stream = el(doc, 'div', 'df-stream');
    this.tailThreads = el(doc, 'div', 'df-tail-threads');
    this.outdatedSec = el(doc, 'section', 'df-tail-sec');
    this.outdatedSec.dataset['part'] = 'outdated-threads';
    this.outdatedTitle = el(doc, 'h2', 'df-sec-title');
    this.detachedSec = el(doc, 'section', 'df-tail-sec');
    this.detachedSec.dataset['part'] = 'detached-threads';
    this.detachedTitle = el(doc, 'h2', 'df-sec-title');
    this.mediaSlot = el(doc, 'div', 'df-media-slot');
    this.mainInner.append(this.banners, this.tourIntro, this.changeThreads, this.stream, this.tailThreads, this.mediaSlot);
    this.mainScroll.append(this.header, this.reviewBar, this.mainInner);
    mainPane.appendChild(this.mainScroll);

    this.split.append(this.outlineDock, mainPane);

    this.stepper = el(doc, 'nav', 'df-stepper');
    this.stepper.dataset['part'] = 'mobile-stepper';
    this.stepper.setAttribute('aria-label', 'Hunk navigation');
    const stepOutline = mkButton(doc, '', {
      variant: 'ghost', icon: 'folder', iconOnly: true, action: 'stepper-outline',
      ariaLabel: 'Open outline', onAction: () => cb.onSetOutlineOpen(true),
    });
    this.stepPrev = mkButton(doc, 'Prev', {
      variant: 'ghost', action: 'step-prev', ariaLabel: 'Previous hunk', onAction: () => cb.onStepHunk(-1),
    });
    this.stepLabel = el(doc, 'span', 'df-step-label', 'Hunk 0/0');
    this.stepNext = mkButton(doc, 'Next', {
      variant: 'ghost', action: 'step-next', ariaLabel: 'Next hunk', onAction: () => cb.onStepHunk(1),
    });
    this.stepReview = mkButton(doc, 'Review (0)', {
      variant: 'outline', action: 'stepper-review', onAction: () => cb.onSetReviewDrawerOpen(true),
    });
    this.stepper.append(stepOutline, this.stepPrev, this.stepLabel, this.stepNext, this.stepReview);

    this.changeHost.append(this.bar, this.split, this.stepper);

    this.outlineSheet = doc.createElement('imp-sheet') as ImpSheet;
    this.outlineSheet.dataset['part'] = 'outline-sheet';
    this.outlineSheet.title = 'Outline';
    this.outlineSheet.addEventListener('imp-close', (ev) => { if (ev.target === this.outlineSheet) cb.onSetOutlineOpen(false); });

    this.outlineDrawer = doc.createElement('imp-drawer') as ImpDrawer;
    this.outlineDrawer.dataset['part'] = 'outline-drawer';
    this.outlineDrawer.setAttribute('side', 'start');
    this.outlineDrawer.title = 'Outline';
    this.outlineDrawer.addEventListener('imp-close', (ev) => { if (ev.target === this.outlineDrawer) cb.onSetOutlineOpen(false); });

    this.rosterSheet = doc.createElement('imp-sheet') as ImpSheet;
    this.rosterSheet.dataset['part'] = 'roster-sheet';
    this.rosterSheet.title = 'Reviewers & checks';
    this.rosterBody = el(doc, 'div', 'df-sheet-body');
    this.rosterSheet.appendChild(this.rosterBody);
    this.rosterSheet.addEventListener('imp-close', (ev) => { if (ev.target === this.rosterSheet) cb.onSetRosterOpen(false); });

    this.reviewContent = el(doc, 'div', 'df-drawer-body');
    this.reviewDrawer = doc.createElement('imp-drawer') as ImpDrawer;
    this.reviewDrawer.dataset['part'] = 'review-drawer';
    this.reviewDrawer.setAttribute('side', 'end');
    this.reviewDrawer.setAttribute('size', 'lg');
    this.reviewDrawer.title = 'Review';
    this.reviewDrawer.appendChild(this.reviewContent);
    this.reviewDrawer.addEventListener('imp-close', (ev) => { if (ev.target === this.reviewDrawer) cb.onSetReviewDrawerOpen(false); });

    this.reviewSheet = doc.createElement('imp-sheet') as ImpSheet;
    this.reviewSheet.dataset['part'] = 'review-sheet';
    this.reviewSheet.title = 'Review';
    this.reviewSheet.addEventListener('imp-close', (ev) => { if (ev.target === this.reviewSheet) cb.onSetReviewDrawerOpen(false); });

    this.append(
      this.pickerHost, this.stateHost, this.changeHost,
      this.outlineSheet, this.outlineDrawer, this.rosterSheet, this.reviewDrawer, this.reviewSheet,
    );
  }

  private clearChangeDom(): void {
    if (!this.titleEl.textContent && !this.stream.firstChild && !this.reviewBar.firstChild && !this.banners.firstChild) return;
    setText(this.titleEl, '');
    setText(this.refEl, '');
    setText(this.descText, '');
    for (const h of [this.stream, this.changeThreads, this.tailThreads, this.banners, this.tourIntro, this.mediaSlot, this.reviewBar, this.rosterBody]) {
      if (h.firstChild) syncChildren(h, []);
    }
    this.tourOverviewDet = null;
    this.reviewBar.hidden = true;
    delete this.reviewBar.dataset['sig'];
    this.bannerSig = '';
    this.introSig = '';
    this.mediaSig = '';
    this.panes.clearOutline();
    this.panes.prune(new Set(), new Set());
    this.reviewDom.prune(new Set(), new Set());
  }

  render(state: DiffUiState, tIdx: TourIndex, thIdx: ThreadIndex): void {
    if (!this.built || !this.cb) return;
    const doc = this.ownerDocument;
    const cb = this.cb;
    const mobile = state.viewportWidth < 600;
    const wide = state.viewportWidth >= 1120;
    const inlineControls = state.viewportWidth >= 1280;
    const canSplit = state.viewportWidth >= 1024;
    setAttr(this, 'data-tier', mobile ? 'mobile' : wide ? 'wide' : 'tablet');
    setAttr(this, 'data-tab', state.activeTab);
    if (this.morePop.open && this.closest('[hidden], [data-pane-inactive="true"]')) this.closeMorePop();

    if (!state.route.change || !state.snapshot) {
      this.closeMorePop();
      for (const ov of [this.outlineSheet, this.outlineDrawer, this.rosterSheet, this.reviewDrawer, this.reviewSheet]) {
        if (ov.open) ov.open = false;
      }
      this.setHeaderOpen(false);
      this.overviewOpen = false;
      this.lastChangeKey = '';
      if (this.titleToggle.title) this.titleToggle.title = '';
    }

    if (!state.snapshot) this.clearChangeDom();

    if (!state.route.change) {
      setAttr(this, 'data-load-state', state.picker ? 'ready' : state.pickerError ? 'error' : state.pickerLoadingVisible ? 'skeleton' : 'quiet');
      setHidden(this.pickerHost, false);
      setHidden(this.stateHost, true);
      if (this.stateHost.firstChild) syncChildren(this.stateHost, []);
      setHidden(this.changeHost, true);
      this.panes.syncHiddenFilter(state.route.q, state.route.filter);
      this.picker.sync(this.pickerHost, state, cb);
      return;
    }
    setHidden(this.pickerHost, true);
    if (!state.picker && this.pickerHost.firstChild) this.picker.sync(this.pickerHost, state, cb);

    const snap = state.snapshot;
    if (!snap) {
      setAttr(this, 'data-load-state', state.error ? 'error' : state.loadingVisible ? 'skeleton' : 'quiet');
      setHidden(this.changeHost, true);
      setHidden(this.stateHost, false);
      if (state.error) {
        const actions = el(doc, 'div', 'df-link-row');
        actions.append(
          mkButton(doc, 'Retry', { variant: 'primary', onAction: () => cb.onRetry() }),
          mkButton(doc, 'All changes', { variant: 'ghost', onAction: () => cb.onOpenChange('') }),
        );
        syncChildren(this.stateHost, [mkStateCard(doc, state.offline ? 'offline' : 'error', 'Could not open diff', state.error, actions)]);
      } else {
        syncDelayedSkeleton(this.stateHost, 6, state.loadingVisible);
      }
      return;
    }
    setAttr(this, 'data-load-state', 'ready');
    const wasHidden = this.changeHost.hidden;
    setHidden(this.stateHost, true);
    if (this.stateHost.firstChild) syncChildren(this.stateHost, []);
    setHidden(this.changeHost, false);

    if (snap.change_key !== this.lastChangeKey) {
      this.lastChangeKey = snap.change_key;
      this.setHeaderOpen(false);
      this.overviewOpen = false;
      this.closeMorePop();
    }

    const titleText = snap.title || shortChangeRef(snap.change_ref);
    setText(this.titleEl, titleText);
    setAttr(this.titleToggle, 'title', titleText);
    setText(this.stateBadge, snap.state);
    setAttr(this.stateBadge, 'tone', snap.state === 'landed' ? 'ok' : snap.state === 'pending' ? 'info' : 'neutral');
    setText(this.refEl, shortChangeRef(snap.change_ref));
    syncDelta(this.deltaEl, snap.stats.added, snap.stats.deleted);
    if (mobile) {
      syncChildren(this.metaRow, [this.stateBadge, this.refEl, this.extLink]);
      syncChildren(this.titleRow, [this.titleHeading, this.deltaEl, this.interdiffBadge]);
    } else {
      syncChildren(this.titleRow, [this.titleHeading, this.stateBadge, this.deltaEl, this.interdiffBadge, this.extLink]);
      syncChildren(this.metaRow, [this.refEl]);
    }

    if (snap.interdiff) {
      const im = INTERDIFF_META[snap.interdiff.kind];
      setHidden(this.interdiffBadge, false);
      setText(this.interdiffBadge, `${im.label} (${snap.interdiff.from_rev} \u2192 ${snap.interdiff.to_rev})`);
      setAttr(this.interdiffBadge, 'tone', im.tone);
      setAttr(this.interdiffBadge, 'data-kind', snap.interdiff.kind);
      setAttr(this.interdiffBadge, 'title', snap.interdiff.note || im.detail);
    } else {
      setHidden(this.interdiffBadge, true);
    }

    const ext = snap.external_url || state.review?.review.external_url;
    if (isSafeExternalUrl(ext)) {
      setHidden(this.extLink, false);
      setAttr(this.extLink, 'href', ext);
    } else {
      setHidden(this.extLink, true);
    }

    // Workbench topbar suppresses viewTabs at breadcrumb depth > 1 (active change), so keep lens tabs visible here.
    setHidden(this.tabsEl, false);
    if (this.tabsEl.value !== state.activeTab) this.tabsEl.value = state.activeTab;

    const stack = snap.stack;
    if (stack && stack.entries.length > 1) {
      setHidden(this.stackSel, false);
      const opts = stack.entries.map((e, i) => ({
        value: e.change_ref,
        label: `${i + 1}/${stack.entries.length}: ${e.label || e.title}`,
      }));
      if (stack.cumulative_ref) opts.push({ value: stack.cumulative_ref, label: `All ${stack.entries.length} (cumulative)` });
      const activeRef = stack.cumulative && stack.cumulative_ref
        ? stack.cumulative_ref
        : (stack.entries[stack.active_idx]?.change_ref ?? snap.change_ref);
      syncSelect(this.stackSel, opts, activeRef);
    } else {
      setHidden(this.stackSel, true);
    }

    const revs = snap.revisions.length ? snap.revisions : [snap.rev];
    const revOpts = revs.map((r) => ({ value: r.rev_id, label: r.label || `rev ${r.rev_id}` }));
    setHidden(this.revSel, revs.length <= 1);
    if (!this.revSel.hidden) syncSelect(this.revSel, revOpts, state.route.rev || snap.rev.rev_id);

    const lastSeen = state.progress?.last_seen_rev ?? '';
    const hasPriorSeen = Boolean(lastSeen && lastSeen !== snap.rev.rev_id);
    const bOpts = [{ value: '', label: 'Base: parent' }];
    if (hasPriorSeen) bOpts.push({ value: 'last_seen', label: `Since last seen (rev ${lastSeen})` });
    for (const r of revs) if (r.rev_id !== snap.rev.rev_id) bOpts.push({ value: r.rev_id, label: `Base: ${r.label || `rev ${r.rev_id}`}` });
    if (state.route.base && !bOpts.some((o) => o.value === state.route.base)) {
      bOpts.push({ value: state.route.base, label: `Base: rev ${state.route.base}` });
    }
    const showBase = Boolean(snap.caps.interdiff && bOpts.length > 1);
    setHidden(this.baseSel, !showBase);
    if (showBase) syncSelect(this.baseSel, bOpts, state.route.base);

    setHidden(this.scopeSel, !snap.caps.staged_index);
    if (snap.caps.staged_index) syncSelect(this.scopeSel, SCOPE_OPTS, normalizeWorktreeScope(state.route.scope));

    setHidden(this.modeBtn, !canSplit);
    setButtonLabel(this.modeBtn, state.mode === 'split' ? 'Unified' : 'Split');
    setAttr(this.modeBtn, 'aria-pressed', state.mode === 'split' ? 'true' : 'false');
    setAttr(this.wrapBtn, 'aria-pressed', state.wrap ? 'true' : 'false');
    setHidden(this.wsBtn, false);
    setAttr(this.wsBtn, 'aria-pressed', state.ignoreWhitespace ? 'true' : 'false');
    setHidden(this.blameBtn, !snap.caps.blame || mobile);
    setAttr(this.blameBtn, 'aria-pressed', state.showBlame ? 'true' : 'false');
    setHidden(this.outlineBtn, mobile);
    setAttr(this.outlineBtn, 'aria-expanded', (wide ? !state.outlineCollapsed : state.outlineOpen) ? 'true' : 'false');

    const reviewCount = state.drafts.length + state.selectedComments.size;
    const reviewLbl = `Review (${reviewCount})`;
    setButtonLabel(this.reviewBtn, reviewLbl);
    setButtonLabel(this.stepReview, reviewLbl);
    setHidden(this.reviewBtn, mobile);

    const sels = [this.stackSel, this.baseSel, this.revSel, this.scopeSel];
    const hasAnySel = sels.some((s) => !s.hidden);
    if (inlineControls) {
      this.closeMorePop();
      syncChildren(this.barSelects, sels);
      setHidden(this.barSelects, !hasAnySel);
      setHidden(this.moreSelects, true);
      syncChildren(this.barActions, [this.modeBtn, this.wrapBtn, this.wsBtn, this.blameBtn, this.commentBtn, this.moreBtn, this.reviewBtn]);
      if (this.moreSyncBtn.parentNode) this.moreSyncBtn.remove();
      setHidden(this.moreBtn, true);
    } else {
      syncChildren(this.moreSelects, sels);
      setHidden(this.moreSelects, !hasAnySel);
      setHidden(this.barSelects, true);
      const popActs: HTMLElement[] = [this.wsBtn, this.blameBtn, this.commentBtn];
      if (mobile && state.canSyncReview) {
        setButtonLabel(this.moreSyncBtn, state.syncingReview ? 'Syncing\u2026' : 'Sync');
        setBoolAttr(this.moreSyncBtn, 'disabled', state.syncingReview || state.offline);
        setBoolAttr(this.moreSyncBtn, 'loading', state.syncingReview);
        popActs.push(this.moreSyncBtn);
      }
      syncChildren(this.moreActions, popActs);
      syncChildren(this.barActions, [this.modeBtn, this.wrapBtn, this.moreBtn, this.reviewBtn]);
      setHidden(this.moreBtn, false);
      const hasActiveMore = Boolean(
        state.ignoreWhitespace || (!this.blameBtn.hidden && state.showBlame) || state.route.base ||
        (snap.caps.staged_index && normalizeWorktreeScope(state.route.scope) !== 'worktree'),
      );
      setAttr(this.moreBtn, 'data-has-active', hasActiveMore ? 'true' : null);
    }

    syncReviewBar(this.reviewBar, state, cb);
    if (mobile) {
      if (this.reviewBar.parentElement !== this.bar) moveChild(this.bar, this.reviewBar, this.barSelects);
    } else if (this.reviewBar.parentElement !== this.mainScroll) {
      moveChild(this.mainScroll, this.reviewBar, this.mainInner);
    }

    // Place single shared outline node in desktop dock, tablet drawer, or mobile sheet.
    const outlineTarget = wide ? this.outlineDock : mobile ? this.outlineSheet : this.outlineDrawer;
    const tierMoved = this.outlineContent.parentElement !== outlineTarget;
    if (tierMoved) moveChild(outlineTarget, this.outlineContent, null);
    const hideDock = !wide || state.outlineCollapsed;
    const nextHide = hideDock ? 'true' : 'false';
    // Keep `outlineDock.hidden = false` so <imp-split> retains 2 tracks and preserves saved `sizes`.
    const prevHide = this.split.getAttribute('data-outline-hidden');
    const instantDock = wasHidden || prevHide === null || tierMoved;
    const applyDock = (): void => { this.split.collapsed = hideDock ? [0] : []; };
    if (hideDock) {
      if (wasHidden || prevHide !== nextHide) { if (instantDock) withHydrating(applyDock); else applyDock(); }
      setAttr(this.split, 'data-outline-hidden', nextHide);
    } else {
      setAttr(this.split, 'data-outline-hidden', nextHide);
      if (wasHidden || prevHide !== nextHide) { if (instantDock) withHydrating(applyDock); else applyDock(); }
    }
    const syncOutlineOv = (): void => {
      if (this.outlineSheet.open !== (mobile && state.outlineOpen)) this.outlineSheet.open = mobile && state.outlineOpen;
      if (this.outlineDrawer.open !== (!mobile && !wide && state.outlineOpen)) this.outlineDrawer.open = !mobile && !wide && state.outlineOpen;
    };
    if (wasHidden || tierMoved) withHydrating(syncOutlineOv); else syncOutlineOv();

    const filtered = filterFiles(snap.files, {
      filter: state.route.filter, q: state.route.q, reviewed: state.reviewedHashes,
      fileDiffs: state.fileDiffs, fileCounts: thIdx.fileCounts, hasPriorSeen,
    });
    this.panes.syncOutline(this.outlineContent, state, filtered, tIdx, thIdx, cb);

    // Banners (truncated, orphan_dist_only, since-last-seen, pending guided tour, notice, multi-hunk).
    const bSig = JSON.stringify([
      snap.truncated?.reason ?? '', Boolean(snap.stats.orphan_dist_only),
      hasPriorSeen && !state.route.base && Boolean(snap.caps.interdiff) ? lastSeen : '',
      state.pendingTour?.tour_id ?? '', state.notice ?? '', state.multiHunkSpans.length,
    ]);
    if (this.bannerSig !== bSig) {
      this.bannerSig = bSig;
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
      this.banners.hidden = bs.length === 0;
      syncChildren(this.banners, bs);
    }

    setHidden(this.descBox, !snap.description.trim());
    setText(this.descText, snap.description);

    // Tour overview strip (collapsed by default; badges synthesized prose as generated guidance).
    if (state.activeTab === 'tour' && state.tour) {
      setHidden(this.tourIntro, false);
      const cov = state.tour.coverage;
      const covLbl = formatCoverageLabel(cov);
      const covOk = isCoverageVerified(cov);
      const overview = state.tour.overview.trim();
      const iSig = `${state.tour.tour_id}:${state.tour.source}:${state.tour.ordering}:${overview}:${wide}:${covLbl}:${covOk}`;
      if (this.introSig !== iSig) {
        this.introSig = iSig;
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
          det.open = this.overviewOpen;
          det.addEventListener('toggle', () => { if (this.tourOverviewDet === det) this.overviewOpen = det.open; });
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
          this.tourOverviewDet = det;
          syncChildren(this.tourIntro, [det]);
        } else {
          this.tourOverviewDet = null;
          const row = el(doc, 'div', 'df-tour-intro-head');
          row.appendChild(srcBadge);
          if (cbBadge) row.appendChild(cbBadge);
          row.appendChild(orderEl);
          syncChildren(this.tourIntro, [row]);
        }
      } else if (this.tourOverviewDet && this.tourOverviewDet.open !== this.overviewOpen) {
        this.tourOverviewDet.open = this.overviewOpen;
      }
    } else {
      setHidden(this.tourIntro, true);
    }

    // Change-level threads, drafts, and composer.
    const ct: HTMLElement[] = [];
    for (const th of thIdx.changeLevel) ct.push(this.reviewDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb));
    for (const d of state.drafts) {
      if (state.composer?.editingDraftId === d.id) continue;
      if (d.anchor.kind === 'change') ct.push(this.reviewDom.syncDraftCard(doc, d, cb));
    }
    if (state.composer?.anchor.kind === 'change') ct.push(this.reviewDom.syncComposer(doc, state.composer, state.submitting, cb));
    setHidden(this.changeThreads, ct.length === 0);
    syncChildren(this.changeThreads, ct);

    // Main stream: Files or Tour.
    if (state.activeTab === 'files') {
      if (!filtered.length) {
        const isFiltered = hasActiveFileFilter(state.route.filter, state.route.q);
        syncChildren(this.stream, [mkStateCard(
          doc, 'empty', isFiltered ? 'No matching files' : 'Empty diff',
          isFiltered ? 'Clear the active filter or query to view all changed files.' : 'This snapshot contains no changed files.',
          isFiltered ? mkButton(doc, 'Clear filters', { variant: 'outline', action: 'clear-filter', onAction: () => { cb.onAuthorFilter(''); cb.onFilterChange('all'); cb.onQueryChange(''); } }) : undefined,
        )]);
      } else {
        syncChildren(this.stream, filtered.map((f) => this.panes.syncFileCard(doc, f, state, tIdx, thIdx, this.reviewDom, cb)));
      }
    } else if (state.tour) {
      syncChildren(this.stream, state.tour.slices.map((s, i) => this.panes.syncSliceCard(doc, s, i, state, tIdx, thIdx, this.reviewDom, cb)));
    } else if (state.tourError) {
      syncChildren(this.stream, [mkStateCard(doc, 'error', 'Could not load tour', state.tourError,
        mkButton(doc, 'Switch to Files', { variant: 'primary', onAction: () => cb.onSelectTab('files') }))]);
    } else {
      syncDelayedSkeleton(this.stream, 5, state.loadingVisible);
    }

    // Outdated (missing file) & detached (Prior tour) thread groups (reused to preserve mounted DOM).
    const tail: HTMLElement[] = [];
    if (thIdx.outdatedChange.length) {
      setText(this.outdatedTitle, `Outdated comments (${thIdx.outdatedChange.length})`);
      syncChildren(this.outdatedSec, [
        this.outdatedTitle,
        ...thIdx.outdatedChange.map((th) => this.reviewDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb)),
      ]);
      tail.push(this.outdatedSec);
    }
    if (thIdx.detached.length) {
      setText(this.detachedTitle, `Prior tour comments (${thIdx.detached.length})`);
      syncChildren(this.detachedSec, [
        this.detachedTitle,
        ...thIdx.detached.map((th) => this.reviewDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb)),
      ]);
      tail.push(this.detachedSec);
    }
    setHidden(this.tailThreads, tail.length === 0);
    syncChildren(this.tailThreads, tail);

    const mSig = `${snap.rev.snapshot_hash}:${snap.media?.length ?? 0}:${state.mediaUrls.size}`;
    if (this.mediaSig !== mSig) {
      this.mediaSig = mSig;
      const vc = renderVisualChecks(doc, snap, state, cb);
      setHidden(this.mediaSlot, !vc);
      syncChildren(this.mediaSlot, vc ? [vc] : []);
    }

    // Mobile sticky stepper (hidden + inert when virtual keyboard is open).
    const order = state.activeTab === 'tour' ? tIdx.tourOrderHunks : tIdx.filesOrderHunks;
    const curIdx = state.activeHunkId ? order.indexOf(state.activeHunkId) : -1;
    const hideStepper = !mobile || state.keyboardOpen;
    setHidden(this.stepper, hideStepper);
    if (this.stepper.inert !== hideStepper) this.stepper.inert = hideStepper;
    setText(this.stepLabel, order.length ? `Hunk ${Math.max(1, curIdx + 1)}/${order.length}` : 'Hunk 0/0');
    setBoolAttr(this.stepPrev, 'disabled', order.length === 0 || curIdx <= 0);
    setBoolAttr(this.stepNext, 'disabled', order.length === 0 || curIdx >= order.length - 1);

    // Roster sheet & Review (N) drawer/sheet.
    if (state.rosterOpen) syncRosterDetail(this.rosterBody, state, cb);
    if (this.rosterSheet.open !== state.rosterOpen) this.rosterSheet.open = state.rosterOpen;

    const revTarget = mobile ? this.reviewSheet : this.reviewDrawer;
    const revMoved = this.reviewContent.parentElement !== revTarget;
    if (revMoved) moveChild(revTarget, this.reviewContent, null);
    if (this.reviewDrawer.title !== reviewLbl) this.reviewDrawer.title = reviewLbl;
    if (this.reviewSheet.title !== reviewLbl) this.reviewSheet.title = reviewLbl;
    if (state.reviewDrawerOpen) this.reviewDom.syncReviewDrawer(this.reviewContent, state, thIdx, cb);
    const syncRevOv = (): void => {
      if (this.reviewDrawer.open !== (!mobile && state.reviewDrawerOpen)) this.reviewDrawer.open = !mobile && state.reviewDrawerOpen;
      if (this.reviewSheet.open !== (mobile && state.reviewDrawerOpen)) this.reviewSheet.open = mobile && state.reviewDrawerOpen;
    };
    if (wasHidden || revMoved) withHydrating(syncRevOv); else syncRevOv();

    this.panes.prune(new Set(snap.files.map((f) => f.path)), new Set(state.tour?.slices.map((s) => s.slice_id) ?? []));
    this.reviewDom.prune(new Set(thIdx.byId.keys()), new Set(state.drafts.map((d) => d.id)));
  }
}

export function defineDiffPage(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_DIFF_PAGE_TAG)) {
    customElements.define(IMP_DIFF_PAGE_TAG, ImpDiffPage);
  }
}
