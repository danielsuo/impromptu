// packages/diff/ui/diff_panes_render.ts — Pure synchronous keyed DOM renderers for the file tree,
// tour outline, file diff cards, and conceptual tour slices (*_render.ts).

import type { ImpBadge } from '@imp/components/badge';
import type { ImpCheckbox } from '@imp/components/checkbox';
import type {
  DiffViewAnnotation,
  DiffViewCommentOpenDetail,
  DiffViewContextExpandDetail,
  DiffViewHunkFocusDetail,
  DiffViewLineSelectDetail,
  ImpDiffView,
} from '@imp/components/diff_view';
import { moveChild } from '@imp/components/element';
import type { FilterBoxQueryDetail, FilterBoxToggleDetail, ImpFilterBox } from '@imp/components/filter_box';
import type { ImpMeter } from '@imp/components/meter';
import type { ImpPopover } from '@imp/components/popover';
import { anchorCollapsedStickyHeader } from '@imp/components/section';
import type { ImpSelect } from '@imp/components/select';
import {
  el, handleListNavKey, mkBadge, mkButton, mkDelta, mkIcon, mkSelect, mkSkeleton, pickProgressBadge, setAttr, setButtonLabel, setHidden, setText, syncChildren, syncCommitBadgeEl, syncDelayedSkeleton, syncDelta, syncSelect,
} from './diff_dom.js';
import { type DiffReviewDom, mkCallout, renderBinaryOrImage, renderCommitRecoveryRow, syncCoverageMeter } from './diff_review_render.js';
import {
  CALLOUT_META,
  FILTER_FACETS,
  type FileTreeRow,
  ROLE_LABEL,
  STATUS_META,
  type ThreadIndex,
  type TourIndex,
  anchorHunkId,
  anchorPath,
  autoCollapseReason,
  buildFileTreeRows,
  computeReviewedState,
  fileReviewedHashes,
  hasActiveFileFilter,
  isFileExpanded,
  isGeneratedCategory,
  isSliceExpanded,
  isSvgPath,
  sliceReviewedHashes,
} from './diff_model.js';
import {
  type DiffCallbacks,
  type DiffHunk,
  type DiffUiState,
  type FileDiff,
  type FileDiffMeta,
  TREE_VIRTUALIZE_THRESHOLD,
  type TourSlice,
} from './diff_types.js';

const TREE_ROW_PX = 36;
const TREE_WINDOW_ROWS = 48;
const EMPTY_BLAME = Object.freeze([]);

interface DiffViewSlot {
  dv: ImpDiffView;
  hunksRef: readonly DiffHunk[] | null;
  hunksSig: string;
  annSig: string;
  blameRef: unknown;
  sliceId: string | undefined;
}

function mediaBodySig(file: FileDiffMeta, fd: FileDiff | undefined, state: DiffUiState): string {
  const bp = state.fileBlobs.get(file.path);
  return `${file.file_hash}:${file.status}:${file.size_bytes ?? ''}:${file.old_mode ?? ''}:${file.new_mode ?? ''}:${fd?.snapshot_hash ?? ''}:${fd?.binary?.mime_type ?? ''}:${bp?.loading ? 1 : 0}:${bp?.oldUrl ?? ''}:${bp?.newUrl ?? ''}:${bp?.error ?? ''}:${state.imageModes.get(file.path) ?? ''}:${state.imageSteps.get(file.path) ?? ''}:${state.imageShowBefore.has(file.path) ? 1 : 0}`;
}

function fileRevState(file: FileDiffMeta, fd: FileDiff | undefined, reviewed: ReadonlySet<string>) {
  return reviewed.size === 0 ? 'none' : computeReviewedState(fileReviewedHashes(file, fd), reviewed);
}

interface FileCardRefs {
  root: HTMLElement;
  toggleBtn: HTMLButtonElement;
  statusEl: HTMLElement;
  pathEl: HTMLElement;
  metaEl: HTMLElement;
  deltaEl: HTMLElement;
  sliceBtn: HTMLElement;
  symBtn: HTMLElement;
  symPop: ImpPopover;
  symList: HTMLElement;
  commentBtn: HTMLElement;
  moreBtn: HTMLElement;
  revBadge: ImpBadge;
  revCb: ImpCheckbox;
  headerThreads: HTMLElement;
  body: HTMLElement;
  pathSig: string;
  metaSig: string;
  bodySig: string;
  symSig: string;
}

interface SliceCardRefs {
  root: HTMLElement;
  toggleBtn: HTMLButtonElement;
  titleEl: HTMLElement;
  badgesEl: HTMLElement;
  revBadge: ImpBadge;
  revCb: ImpCheckbox;
  body: HTMLElement;
  rationale: HTMLElement;
  callouts: HTMLElement;
  links: HTMLElement;
  threads: HTMLElement;
  hunks: HTMLElement;
  metaSig: string;
}

export class DiffPanesDom {
  private _a = false;
  private _b: HTMLElement | null = null;
  private _c: ImpMeter | null = null;
  private _d: HTMLElement | null = null;
  private _e: ImpFilterBox | null = null;
  private _f: ImpSelect | null = null;
  private _g: HTMLElement | null = null;
  private _h: HTMLElement | null = null;
  private _i: HTMLElement | null = null;
  private _j: HTMLElement | null = null;
  private readonly _k = new Map<string, HTMLElement>();
  private readonly _l = new Map<string, HTMLElement>();
  private _m = '';

  private readonly _n = new Map<string, DiffViewSlot>();
  private readonly _o = new Map<string, FileCardRefs>();
  private readonly _p = new Map<string, SliceCardRefs>();
  private readonly _q = new Map<string, { root: HTMLElement; head: HTMLElement; body: HTMLElement; bodySig: string }>();

  getFilterInput(): HTMLElement | null {
    return this._e?.inputElement ?? this._e;
  }

  getTreeScroll(): HTMLElement | null {
    return this._h;
  }

  getDiffView(key: string): ImpDiffView | null {
    return this._n.get(key)?.dv ?? null;
  }

  findDiffViewForHunk(tab: 'files' | 'tour', path: string, hunkId: string, sliceId?: string): ImpDiffView | null {
    if (tab === 'files') return this._n.get(`file:${path}`)?.dv ?? null;
    if (sliceId) {
      const exact = this._n.get(`tour:${sliceId}:${path}`)?.dv;
      if (exact) return exact;
    }
    for (const [k, slot] of this._n) {
      if (k.startsWith('tour:') && slot.dv.hunks.some((h) => h.hunk_id === hunkId)) return slot.dv;
    }
    return null;
  }

  syncOutline(
    host: HTMLElement,
    state: DiffUiState,
    filteredFiles: readonly FileDiffMeta[],
    tIdx: TourIndex,
    thIdx: ThreadIndex,
    cb: DiffCallbacks,
  ): void {
    const doc = host.ownerDocument;
    if (!this._a) {
      this._a = true;
      this._b = el(doc, 'div', 'df-cov-box');
      this._c = doc.createElement('imp-meter') as ImpMeter;
      this._c.dataset['part'] = 'coverage-meter';
      this._d = el(doc, 'div', 'df-cov-sub');
      this._b.append(this._c, this._d);

      const fb = doc.createElement('imp-filter-box') as ImpFilterBox;
      fb.dataset['part'] = 'outline-filter';
      fb.setAttribute('placeholder', 'Filter paths or symbols\u2026');
      fb.setAttribute('aria-label', 'Filter files and symbols');
      fb.open = true;
      fb.addEventListener('imp-input', (ev) => cb.onQueryChange((ev as CustomEvent<FilterBoxQueryDetail>).detail?.value ?? fb.value));
      fb.addEventListener('imp-toggle', (ev) => {
        const d = (ev as CustomEvent<FilterBoxToggleDetail>).detail;
        if (!d) return;
        const found = FILTER_FACETS.find((f) => f.id === d.id);
        if (found) cb.onFilterChange(d.active ? found.id : 'all');
      });
      fb.addEventListener('imp-clear', () => { cb.onAuthorFilter(''); cb.onQueryChange(''); cb.onFilterChange('all'); });
      fb.addEventListener('imp-close', (ev) => { if (this._f?.value) ev.preventDefault(); });
      this._e = fb;

      const tools = el(doc, 'div', 'df-outline-tools');
      this._f = mkSelect(doc, 'Filter by comment author', 'author-filter', (v) => cb.onAuthorFilter(v));
      this._g = mkButton(doc, 'Flat', {
        variant: 'ghost', action: 'toggle-flat-tree', onAction: () => cb.onToggleFlatTree(),
      });
      tools.append(this._f, this._g);

      this._h = el(doc, 'div', 'df-outline-scroll');
      this._i = el(doc, 'div', 'df-tree');
      this._i.setAttribute('role', 'tree');
      this._i.setAttribute('aria-label', 'Changed files');
      this._i.addEventListener('keydown', (ev) => this._r(ev, cb));
      this._j = el(doc, 'nav', 'df-tour-outline');
      this._j.setAttribute('aria-label', 'Tour slices');
      this._j.addEventListener('keydown', (ev) => { handleListNavKey(ev, this._j!, '.df-slice-nav-btn'); });
      this._h.append(this._i, this._j);
      host.append(this._b, fb, tools, this._h);
    }

    const isTour = state.activeTab === 'tour';
    const allFiles = state.snapshot?.files ?? [];
    setHidden(this._b!, !state.tour);
    syncCoverageMeter(this._c!, this._d!, state);
    setHidden(this._e!, isTour);
    if (isTour) {
      this.syncHiddenFilter(state.route.q, state.route.filter);
    } else {
      if (!this._e!.open) this._e!.open = true;
      if (this._e!.value !== state.route.q) this._e!.value = state.route.q;
      const lastSeen = state.progress?.last_seen_rev;
      const hasPrior = Boolean(lastSeen && lastSeen !== state.snapshot?.rev.rev_id);
      let hasRev = false, hasUnrev = false, hasUnr = false, hasCmt = false, hasAna = false, hasChg = false, hasGen = false;
      for (const f of allFiles) {
        const cnt = thIdx.fileCounts.get(f.path);
        const rs = fileRevState(f, state.fileDiffs.get(f.path), state.reviewedHashes);
        if (rs === 'all') hasRev = true; else hasUnrev = true;
        if (rs === 'partial' || (hasPrior && rs !== 'all')) hasChg = true;
        if (cnt) {
          if (cnt.unresolved > 0) hasUnr = true;
          if (cnt.total > 0) hasCmt = true;
          if (cnt.analyzer > 0) hasAna = true;
        }
        if (isGeneratedCategory(f.category)) hasGen = true;
      }
      const avail = (id: string): boolean => id === state.route.filter
        || (id === 'unreviewed' ? hasRev && hasUnrev
          : id === 'unresolved' ? hasUnr
          : id === 'commented' ? hasCmt
          : id === 'analyzer' ? hasAna
          : id === 'changed' ? hasChg
          : id === 'generated' ? hasGen : false);
      // Omit default `all` (no spurious omnibox filter pill) and inactive zero-effect facets.
      const facets = FILTER_FACETS.filter((f) => f.id !== 'all' && avail(f.id));
      const fSig = `${state.route.filter}:${facets.map((f) => f.id).join(',')}`;
      if (this._e!.dataset['filterSig'] !== fSig) {
        this._e!.dataset['filterSig'] = fSig;
        this._e!.shortcuts = facets.map((f) => ({ id: f.id, label: f.label, active: state.route.filter === f.id }));
      }
    }

    const showAuthor = thIdx.authors.length > 1 || Boolean(state.authorFilter);
    setHidden(this._f!, !showAuthor);
    if (showAuthor) {
      const aOpts = [{ value: '', label: 'All authors' }, ...thIdx.authors.map((a) => ({ value: a.id, label: a.label }))];
      if (state.authorFilter && !aOpts.some((o) => o.value === state.authorFilter)) {
        aOpts.push({ value: state.authorFilter, label: state.authorFilter });
      }
      syncSelect(this._f!, aOpts, state.authorFilter);
    }
    const showFlat = !isTour && (state.flatTree || (allFiles.length > 1 && allFiles.some((f) => f.path.includes('/'))));
    setHidden(this._g!, !showFlat);
    if (this._f!.parentElement) setHidden(this._f!.parentElement, !showAuthor && !showFlat);
    setButtonLabel(this._g!, state.flatTree ? 'Tree' : 'Flat');
    setAttr(this._g!, 'aria-pressed', state.flatTree ? 'true' : 'false');

    setHidden(this._i!, isTour);
    setHidden(this._j!, !isTour);
    if (isTour) {
      setAttr(this._h!, 'data-virtual', null);
      this._u(doc, state, tIdx, thIdx, cb);
    } else {
      this._s(doc, state, filteredFiles, thIdx, cb);
    }
  }

  private _r(ev: KeyboardEvent, cb: DiffCallbacks): void {
    const items = Array.from(this._i!.querySelectorAll<HTMLElement>('[role="treeitem"]'));
    if (!items.length) return;
    const idx = items.indexOf(ev.target as HTMLElement);
    if (idx < 0) return;
    const cur = items[idx]!;
    const move = (next: number): void => {
      const target = items[Math.max(0, Math.min(items.length - 1, next))];
      if (!target) return;
      ev.preventDefault();
      for (const it of items) it.tabIndex = it === target ? 0 : -1;
      this._m = target.dataset['treeKey'] ?? '';
      target.focus();
    };
    if (ev.key === 'ArrowDown') move(idx + 1);
    else if (ev.key === 'ArrowUp') move(idx - 1);
    else if (ev.key === 'Home') move(0);
    else if (ev.key === 'End') move(items.length - 1);
    else if ((ev.key === 'ArrowLeft' || ev.key === 'ArrowRight') && cur.dataset['dirKey']) {
      const exp = cur.getAttribute('aria-expanded') === 'true';
      if ((ev.key === 'ArrowLeft' && exp) || (ev.key === 'ArrowRight' && !exp)) {
        ev.preventDefault();
        cb.onToggleDir(cur.dataset['dirKey']!);
      }
    }
  }

  private _s(doc: Document, state: DiffUiState, files: readonly FileDiffMeta[], thIdx: ThreadIndex, cb: DiffCallbacks): void {
    const rows = buildFileTreeRows(files, state.collapsedDirs, state.flatTree, Boolean(state.route.q.trim()));
    if (!rows.length) {
      setAttr(this._h!, 'data-virtual', null);
      const msg = hasActiveFileFilter(state.route.filter, state.route.q) ? 'No files match the current filter.' : 'No changed files.';
      const cur = this._i!.firstElementChild;
      if (cur?.tagName === 'P' && this._i!.childNodes.length === 1) setText(cur, msg);
      else syncChildren(this._i!, [el(doc, 'p', 'df-muted df-pad', msg)]);
      return;
    }
    const virtual = rows.length > TREE_VIRTUALIZE_THRESHOLD;
    setAttr(this._h!, 'data-virtual', virtual ? 'true' : null);
    const start = virtual ? Math.max(0, Math.floor(state.treeScrollTop / TREE_ROW_PX) - 8) : 0;
    const end = virtual ? Math.min(rows.length, start + TREE_WINDOW_ROWS) : rows.length;
    const focusKey = rows.some((r) => r.key === this._m)
      ? this._m
      : (rows.find((r) => r.file?.path === state.activePath)?.key ?? rows[0]!.key);

    const nodes: HTMLElement[] = [];
    if (virtual && start > 0) {
      const pad = el(doc, 'div', 'df-tree-spacer');
      pad.style.blockSize = `${start * TREE_ROW_PX}px`;
      nodes.push(pad);
    }
    const keep = new Set<string>();
    for (let i = start; i < end; i++) {
      const r = rows[i]!;
      keep.add(r.key);
      nodes.push(this._t(doc, r, r.key === focusKey, state, thIdx, cb));
    }
    if (virtual && end < rows.length) {
      const pad = el(doc, 'div', 'df-tree-spacer');
      pad.style.blockSize = `${(rows.length - end) * TREE_ROW_PX}px`;
      nodes.push(pad);
    }
    for (const k of this._k.keys()) if (!keep.has(k)) this._k.delete(k);
    syncChildren(this._i!, nodes);
  }

  private _t(doc: Document, r: FileTreeRow, tabbable: boolean, state: DiffUiState, thIdx: ThreadIndex, cb: DiffCallbacks): HTMLElement {
    const depth = String(Math.min(8, r.depth));
    if (r.kind === 'dir') {
      let btn = this._k.get(r.key) as HTMLButtonElement | undefined;
      if (!btn) {
        btn = el(doc, 'button', 'df-tree-dir');
        btn.type = 'button';
        btn.setAttribute('role', 'treeitem');
        btn.dataset['treeKey'] = r.key;
        btn.dataset['dirKey'] = r.key;
        btn.addEventListener('click', () => cb.onToggleDir(r.key));
        this._k.set(r.key, btn);
      }
      setAttr(btn, 'data-depth', depth);
      setAttr(btn, 'aria-level', String(r.depth + 1));
      setAttr(btn, 'aria-expanded', r.expanded ? 'true' : 'false');
      const ti = tabbable ? 0 : -1;
      if (btn.tabIndex !== ti) btn.tabIndex = ti;
      const sig = `${r.expanded}:${r.label}:${r.fileCount}`;
      if (btn.dataset['sig'] !== sig) {
        btn.dataset['sig'] = sig;
        syncChildren(btn, [
          mkIcon(doc, r.expanded ? 'chevron-down' : 'chevron-right', 'sm'),
          mkIcon(doc, 'folder', 'sm'),
          el(doc, 'span', 'df-tree-name', r.label),
          el(doc, 'span', 'df-muted', String(r.fileCount ?? 0)),
        ]);
      }
      return btn;
    }

    const f = r.file!;
    let wrap = this._k.get(r.key);
    if (!wrap) {
      wrap = el(doc, 'div', 'df-tree-file');
      wrap.setAttribute('role', 'none');
      const chk = doc.createElement('imp-checkbox') as ImpCheckbox;
      chk.dataset['action'] = 'tree-reviewed';
      chk.setAttribute('aria-label', `Mark ${f.path} reviewed`);
      chk.addEventListener('imp-change', () => cb.onToggleFileReviewed(f.path));
      const btn = el(doc, 'button', 'df-tree-file-btn');
      btn.type = 'button';
      btn.setAttribute('role', 'treeitem');
      btn.dataset['treeKey'] = r.key;
      btn.dataset['path'] = f.path;
      btn.addEventListener('click', () => { this._m = r.key; cb.onSelectFile(f.path); });
      wrap.append(chk, btn);
      this._k.set(r.key, wrap);
    }
    setAttr(wrap, 'data-depth', depth);
    const rs = fileRevState(f, state.fileDiffs.get(f.path), state.reviewedHashes);
    const chk = wrap.firstElementChild as ImpCheckbox;
    if (chk.checked !== (rs === 'all')) chk.checked = rs === 'all';
    if (chk.indeterminate !== (rs === 'partial')) chk.indeterminate = rs === 'partial';
    const btn = wrap.lastElementChild as HTMLButtonElement;
    const active = state.activePath === f.path;
    setAttr(btn, 'aria-level', String(r.depth + 1));
    setAttr(btn, 'aria-selected', active ? 'true' : 'false');
    setAttr(wrap, 'data-active', active ? 'true' : null);
    setAttr(wrap, 'data-reviewed', rs);
    const treeProg = pickProgressBadge(fileReviewedHashes(f, state.fileDiffs.get(f.path)), state.progressBadges);
    setAttr(wrap, 'data-commit-state', treeProg?.badge.state ?? null);
    const ti = tabbable ? 0 : -1;
    if (btn.tabIndex !== ti) btn.tabIndex = ti;
    if (btn.title !== f.path) btn.title = f.path;
    const cnt = thIdx.fileCounts.get(f.path);
    const sig = `${r.label}:${f.status}:${f.added}:${f.deleted}:${cnt?.unresolved ?? 0}:${cnt?.total ?? 0}`;
    if (btn.dataset['sig'] !== sig) {
      btn.dataset['sig'] = sig;
      const sm = STATUS_META[f.status];
      const glyph = el(doc, 'span', 'df-status', sm.glyph);
      glyph.dataset['tone'] = sm.tone;
      glyph.setAttribute('aria-label', sm.label);
      const kids: HTMLElement[] = [glyph, el(doc, 'span', 'df-tree-name', r.label)];
      if (cnt && cnt.total > 0) {
        const b = mkBadge(doc, String(cnt.unresolved || cnt.total), cnt.unresolved > 0 ? 'warn' : 'neutral');
        b.dataset['part'] = 'tree-comment-count';
        kids.push(b);
      }
      kids.push(mkDelta(doc, f.added, f.deleted));
      syncChildren(btn, kids);
    }
    return wrap;
  }

  private _u(doc: Document, state: DiffUiState, tIdx: TourIndex, thIdx: ThreadIndex, cb: DiffCallbacks): void {
    const slices = state.tour?.slices ?? [];
    if (!slices.length) {
      const msg = state.tourError || (state.tour ? 'No tour slices.' : state.loadingVisible ? 'Building tour\u2026' : '');
      syncChildren(this._j!, msg ? [el(doc, 'p', 'df-muted df-pad', msg)] : []);
      return;
    }
    const keep = new Set<string>();
    const nodes = slices.map((s, idx) => {
      keep.add(s.slice_id);
      let wrap = this._l.get(s.slice_id);
      if (!wrap) {
        wrap = el(doc, 'div', 'df-slice-nav');
        const chk = doc.createElement('imp-checkbox') as ImpCheckbox;
        chk.dataset['action'] = 'slice-outline-reviewed';
        chk.setAttribute('aria-label', `Mark slice ${s.title} reviewed`);
        chk.addEventListener('imp-change', () => cb.onToggleSliceReviewed(s.slice_id));
        const btn = el(doc, 'button', 'df-slice-nav-btn');
        btn.type = 'button';
        btn.dataset['sliceId'] = s.slice_id;
        btn.addEventListener('click', () => cb.onSelectSlice(s.slice_id));
        wrap.append(chk, btn);
        this._l.set(s.slice_id, wrap);
      }
      const rs = computeReviewedState(sliceReviewedHashes(s, tIdx, state.fileDiffs), state.reviewedHashes);
      const chk = wrap.firstElementChild as ImpCheckbox;
      if (chk.checked !== (rs === 'all')) chk.checked = rs === 'all';
      if (chk.indeterminate !== (rs === 'partial')) chk.indeterminate = rs === 'partial';
      const active = state.activeSliceId === s.slice_id;
      setAttr(wrap, 'data-active', active ? 'true' : null);
      const btn = wrap.lastElementChild as HTMLButtonElement;
      setAttr(btn, 'aria-current', active ? 'true' : null);
      const cnt = thIdx.sliceCounts.get(s.slice_id);
      const nItems = s.hunk_refs.length + s.file_only_refs.length;
      const sig = `${idx}:${s.title}:${s.role}:${nItems}:${cnt?.unresolved ?? 0}:${s.freshness ?? ''}`;
      if (btn.dataset['sig'] !== sig) {
        btn.dataset['sig'] = sig;
        const top = el(doc, 'span', 'df-slice-nav-title', `${idx + 1}. ${s.title}`);
        const sub = el(doc, 'span', 'df-slice-nav-sub');
        sub.append(el(doc, 'span', 'df-muted', `${ROLE_LABEL[s.role]} \u00b7 ${nItems}`));
        if (cnt?.unresolved) sub.appendChild(mkBadge(doc, `${cnt.unresolved}`, 'warn'));
        syncChildren(btn, [top, sub]);
      }
      return wrap;
    });
    for (const k of this._l.keys()) if (!keep.has(k)) this._l.delete(k);
    syncChildren(this._j!, nodes);
  }

  private _v(
    doc: Document,
    path: string,
    hunks: readonly DiffHunk[],
    hunkSet: ReadonlySet<string> | null,
    state: DiffUiState,
    thIdx: ThreadIndex,
    revDom: DiffReviewDom,
    cb: DiffCallbacks,
  ): { anns: DiffViewAnnotation[]; sig: string } {
    const anns: DiffViewAnnotation[] = [];
    const sigParts: string[] = [];
    const inSlice = (hid: string | null, side: string | null | undefined, line: number | null | undefined): boolean => {
      if (!hunkSet) return true;
      if (hid) return hunkSet.has(hid);
      if (!line) return false;
      return hunks.some((h) => h.lines.some((l) => (side === 'old' ? l.old_line : l.new_line) === line));
    };
    for (const th of thIdx.inlineByFile.get(path) ?? []) {
      const pl = thIdx.placement.get(th.root.id)!;
      if (!inSlice(pl.hunkId, pl.side, pl.line)) continue;
      const node = revDom.syncThread(doc, th, pl, state, cb);
      anns.push({
        id: `th:${th.root.id}`,
        hunk_id: pl.hunkId,
        ...(pl.side ? { side: pl.side } : {}),
        line: pl.line,
        start_line: pl.startLine,
        end_line: pl.endLine,
        label: `Comment by ${th.root.author.display_name}`,
        node,
      });
      sigParts.push(`th:${th.root.id}:${pl.hunkId ?? ''}:${pl.side ?? ''}:${pl.line ?? ''}`);
    }
    for (const d of state.drafts) {
      if (state.composer?.editingDraftId === d.id) continue;
      if (anchorPath(d.anchor) !== path || d.anchor.kind === 'file') continue;
      const hid = anchorHunkId(d.anchor);
      if (hunkSet && (!hid || !hunkSet.has(hid))) continue;
      const a = d.anchor;
      const side = a.kind === 'line' || a.kind === 'range' ? a.side : a.kind === 'multi_hunk' ? a.spans[0]?.side : undefined;
      const line = a.kind === 'line' ? a.line : a.kind === 'range' ? a.end_line : a.kind === 'multi_hunk' ? a.spans[0]?.end_line : null;
      anns.push({ id: `dr:${d.id}`, hunk_id: hid, ...(side ? { side } : {}), line: line ?? null, label: 'Draft comment', node: revDom.syncDraftCard(doc, d, cb) });
      sigParts.push(`dr:${d.id}:${hid ?? ''}:${line ?? ''}`);
    }
    const comp = state.composer;
    if (comp && anchorPath(comp.anchor) === path && comp.anchor.kind !== 'file') {
      const hid = anchorHunkId(comp.anchor);
      if (!hunkSet || (hid && hunkSet.has(hid))) {
        const a = comp.anchor;
        const side = a.kind === 'line' || a.kind === 'range' ? a.side : a.kind === 'multi_hunk' ? a.spans[0]?.side : undefined;
        const line = a.kind === 'line' ? a.line : a.kind === 'range' ? a.end_line : a.kind === 'multi_hunk' ? a.spans[0]?.end_line : null;
        anns.push({ id: `cmp:${comp.key}`, hunk_id: hid, ...(side ? { side } : {}), line: line ?? null, label: 'Comment composer', node: revDom.syncComposer(doc, comp, state.submitting, cb) });
        sigParts.push(`cmp:${comp.key}`);
      }
    }
    return { anns, sig: sigParts.join('|') };
  }

  private _w(
    doc: Document,
    key: string,
    file: FileDiffMeta,
    fd: FileDiff,
    hunks: readonly DiffHunk[],
    hunkSet: ReadonlySet<string> | null,
    sliceId: string | undefined,
    state: DiffUiState,
    thIdx: ThreadIndex,
    revDom: DiffReviewDom,
    cb: DiffCallbacks,
  ): HTMLElement | null {
    if (!state.diffViewReady) {
      return state.loadingVisible ? mkSkeleton(doc, 5) : null;
    }
    let slot = this._n.get(key);
    if (!slot) {
      const dv = doc.createElement('imp-diff-view') as ImpDiffView;
      dv.dataset['path'] = file.path;
      dv.dataset['dvKey'] = key;
      dv.setAttribute('aria-label', `Diff for ${file.path}`);
      const created: DiffViewSlot = { dv, hunksRef: null, hunksSig: '', annSig: '', blameRef: null, sliceId };
      dv.addEventListener('imp-hunk-focus', (ev) => {
        const d = (ev as CustomEvent<DiffViewHunkFocusDetail>).detail;
        if (d?.hunk_id) cb.onHunkFocus(file.path, d.hunk_id);
      });
      dv.addEventListener('imp-line-select', (ev) => {
        cb.onLineSelect(file.path, (ev as CustomEvent<DiffViewLineSelectDetail>).detail?.selection ?? null);
      });
      dv.addEventListener('imp-context-expand', (ev) => {
        const d = (ev as CustomEvent<DiffViewContextExpandDetail>).detail;
        if (d) cb.onContextExpand(file.path, d);
      });
      dv.addEventListener('imp-comment-open', (ev) => {
        const d = (ev as CustomEvent<DiffViewCommentOpenDetail>).detail;
        if (d) cb.onOpenInlineComment(file.path, d, created.sliceId);
      });
      slot = created;
      this._n.set(key, slot);
    }
    slot.sliceId = sliceId;
    const dv = slot.dv;
    if (dv.mode !== state.mode) dv.mode = state.mode;
    const wantWrap = state.wrap || (state.viewportWidth < 600 && /\.md$/i.test(file.path));
    if (dv.wrap !== wantWrap) dv.wrap = wantWrap;
    if (dv.ignoreWhitespace !== state.ignoreWhitespace) dv.ignoreWhitespace = state.ignoreWhitespace;
    const wantBlame = Boolean(state.showBlame && state.snapshot?.caps.blame);
    if (dv.showBlame !== wantBlame) dv.showBlame = wantBlame;
    const lang = fd.language ?? '';
    if (dv.language !== lang) dv.language = lang;
    const hasCtx = Boolean(state.snapshot?.caps.context);
    const canCtx = hasCtx && !hunkSet;
    if (dv.contextAvailable !== canCtx) dv.contextAvailable = canCtx;
    if (!canCtx) {
      const reason = hasCtx ? 'Open in file to expand context' : 'Context unavailable for this provider';
      if (dv.contextUnavailableReason !== reason) dv.contextUnavailableReason = reason;
    }
    if (fd.total_old_lines && dv.totalOldLines !== fd.total_old_lines) dv.totalOldLines = fd.total_old_lines;
    if (fd.total_new_lines && dv.totalNewLines !== fd.total_new_lines) dv.totalNewLines = fd.total_new_lines;

    const hSig = `${state.snapshot?.rev.snapshot_hash ?? ''}:${fd.snapshot_hash}:${hunks.map((h) => `${h.hunk_id}:${h.content_hash}:${h.lines.length}`).join(',')}`;
    if (slot.hunksSig !== hSig) {
      slot.hunksSig = hSig;
      slot.hunksRef = hunks;
      dv.hunks = hunks;
    }
    const blame = state.fileBlame.get(file.path) ?? EMPTY_BLAME;
    if (slot.blameRef !== blame) { slot.blameRef = blame; dv.blame = blame; }
    const { anns, sig } = this._v(doc, file.path, hunks, hunkSet, state, thIdx, revDom, cb);
    const needsReattach = anns.some((a) => a.node && !dv.contains(a.node));
    if (slot.annSig !== sig || needsReattach) {
      slot.annSig = sig;
      dv.annotations = anns;
      // Re-home shared thread/composer DOM nodes moved to the sibling lens during Tour <-> Files pivot.
      for (const a of anns) {
        if (a.node && !dv.contains(a.node)) {
          const body = dv.getAnnotationSlot(a.id);
          if (body && a.node.parentElement !== body) moveChild(body, a.node, null);
        }
      }
    }
    if (state.activeSelection?.path === file.path) {
      const s = state.activeSelection.sel;
      if (!hunkSet || hunkSet.has(s.hunk_id)) {
        const cur = dv.selection;
        if (!cur || cur.hunk_id !== s.hunk_id || cur.side !== s.side || cur.start_line !== s.start_line || cur.end_line !== s.end_line) {
          dv.selection = s;
        }
      }
    } else if (dv.selection !== null) {
      dv.selection = null;
    }
    return dv;
  }

  syncFileCard(
    doc: Document,
    file: FileDiffMeta,
    state: DiffUiState,
    tIdx: TourIndex,
    thIdx: ThreadIndex,
    revDom: DiffReviewDom,
    cb: DiffCallbacks,
  ): HTMLElement {
    let ref = this._o.get(file.path);
    if (!ref) {
      const root = el(doc, 'section', 'df-file-card');
      root.dataset['filePath'] = file.path;
      root.dataset['impStickySection'] = '1';
      const head = el(doc, 'header', 'df-file-head imp-section-sticky-head');
      head.dataset['impStickyHead'] = '1';
      head.dataset['impStickyCollapsed'] = 'false';
      const toggleBtn = el(doc, 'button', 'df-file-toggle');
      toggleBtn.type = 'button';
      toggleBtn.dataset['action'] = 'toggle-file';
      const statusEl = el(doc, 'span', 'df-status');
      const pathEl = el(doc, 'span', 'df-file-path df-mono');
      toggleBtn.append(statusEl, pathEl);
      toggleBtn.addEventListener('click', () => {
        const nextOpen = toggleBtn.getAttribute('aria-expanded') !== 'true';
        if (!nextOpen) {
          const anchored = anchorCollapsedStickyHeader(head);
          if (doc.activeElement === toggleBtn) toggleBtn.focus({ preventScroll: anchored });
        }
        cb.onToggleFileExpand(file.path, nextOpen);
      });
      const metaEl = el(doc, 'span', 'df-file-meta');
      const deltaEl = mkDelta(doc, 0, 0);
      const actions = el(doc, 'div', 'df-file-actions');
      const sliceBtn = mkButton(doc, 'Slice', {
        variant: 'ghost', action: 'pivot-to-tour',
        onAction: () => cb.onPivot({ path: file.path, ...(root.dataset['pivotHunk'] ? { hunkId: root.dataset['pivotHunk']! } : {}) }),
      });
      const symBtn = mkButton(doc, 'Symbols', { variant: 'ghost', action: 'jump-symbol', onAction: () => {} });
      const symPop = doc.createElement('imp-popover') as ImpPopover;
      symPop.setAttribute('placement', 'bottom-end');
      symPop.anchor = symBtn;
      const symList = el(doc, 'div', 'df-sym-list');
      symPop.appendChild(symList);
      const commentBtn = mkButton(doc, '', {
        variant: 'ghost', icon: 'message-circle', iconOnly: true, action: 'comment-file',
        ariaLabel: `Comment on ${file.path}`, onAction: () => cb.onOpenFileComment(file.path),
      });
      const moreBtn = mkButton(doc, '', {
        variant: 'ghost', icon: 'more-horizontal', iconOnly: true, action: 'toggle-file-actions',
        ariaLabel: `File actions for ${file.path}`,
        onAction: () => {
          const open = head.dataset['actionsOpen'] !== 'true';
          if (!open && symPop.open) symPop.open = false;
          setAttr(head, 'data-actions-open', open ? 'true' : null);
          setAttr(moreBtn, 'aria-expanded', open ? 'true' : 'false');
        },
      });
      moreBtn.classList.add('df-file-more');
      setAttr(moreBtn, 'aria-expanded', 'false');
      const revBadge = mkBadge(doc, '', 'neutral');
      revBadge.dataset['part'] = 'commit-badge';
      revBadge.hidden = true;
      const revCb = doc.createElement('imp-checkbox') as ImpCheckbox;
      revCb.dataset['action'] = 'file-reviewed';
      revCb.setAttribute('aria-label', `Reviewed ${file.path}`);
      revCb.appendChild(el(doc, 'span', 'df-rev-lbl', 'Reviewed'));
      revCb.addEventListener('imp-change', () => cb.onToggleFileReviewed(file.path));
      actions.append(sliceBtn, symBtn, symPop, commentBtn);
      head.append(toggleBtn, metaEl, deltaEl, actions, moreBtn, revBadge, revCb);
      const headerThreads = el(doc, 'div', 'df-thread-stack');
      const body = el(doc, 'div', 'df-file-body');
      root.append(head, headerThreads, body);
      ref = { root, toggleBtn, statusEl, pathEl, metaEl, deltaEl, sliceBtn, symBtn, symPop, symList, commentBtn, moreBtn, revBadge, revCb, headerThreads, body, pathSig: '', metaSig: '', bodySig: '', symSig: '' };
      this._o.set(file.path, ref);
    }

    const orphan = Boolean(state.snapshot?.stats.orphan_dist_only);
    const cnt = thIdx.fileCounts.get(file.path);
    const hasUnr = Boolean(cnt && cnt.unresolved > 0);
    const expanded = isFileExpanded(file, state.expandedFiles, orphan, hasUnr);
    const reason = autoCollapseReason(file, orphan, hasUnr);
    const fd = state.fileDiffs.get(file.path);
    const sm = STATUS_META[file.status];
    setText(ref.statusEl, sm.glyph);
    setAttr(ref.statusEl, 'data-tone', sm.tone);
    setAttr(ref.statusEl, 'aria-label', sm.label);
    const fullPath = file.old_path && file.old_path !== file.path ? `${file.old_path} \u2192 ${file.path}` : file.path;
    if (ref.pathSig !== fullPath) {
      ref.pathSig = fullPath;
      ref.pathEl.title = fullPath;
      const slash = fullPath.lastIndexOf('/');
      ref.pathEl.classList.toggle('df-file-path-split', slash >= 0);
      if (slash >= 0) {
        syncChildren(ref.pathEl, [
          el(doc, 'span', 'df-path-dir', fullPath.slice(0, slash + 1)),
          el(doc, 'span', 'df-path-base', fullPath.slice(slash + 1)),
        ]);
      } else {
        setText(ref.pathEl, fullPath);
      }
    }
    setHidden(ref.moreBtn, state.viewportWidth >= 600);
    setAttr(ref.toggleBtn, 'aria-expanded', expanded ? 'true' : 'false');
    const fileHead = ref.toggleBtn.parentElement;
    if (fileHead) setAttr(fileHead, 'data-imp-sticky-collapsed', expanded ? 'false' : 'true');
    setAttr(ref.root, 'data-expanded', expanded ? 'true' : 'false');
    setAttr(ref.root, 'data-active', state.activePath === file.path ? 'true' : null);
    syncDelta(ref.deltaEl, file.added, file.deleted);

    const fileHashes = fileReviewedHashes(file, fd);
    const rs = state.reviewedHashes.size === 0 ? 'none' : computeReviewedState(fileHashes, state.reviewedHashes);
    if (ref.revCb.checked !== (rs === 'all')) ref.revCb.checked = rs === 'all';
    if (ref.revCb.indeterminate !== (rs === 'partial')) ref.revCb.indeterminate = rs === 'partial';
    const progBadge = pickProgressBadge(fileHashes, state.progressBadges);
    syncCommitBadgeEl(ref.revBadge, progBadge);
    setAttr(ref.root, 'data-commit-state', progBadge?.badge.state ?? null);

    const activeH = fd?.hunks.find((h) => h.hunk_id === state.activeHunkId) ?? fd?.hunks[0];
    const activeSym = activeH?.header_symbol ?? '';
    const lastSeen = state.progress?.last_seen_rev;
    const changedSince = Boolean(rs === 'partial' && lastSeen && lastSeen !== state.snapshot?.rev.rev_id);
    const metaSig = `${activeSym}\0${changedSince ? 1 : 0}`;
    if (ref.metaSig !== metaSig) {
      ref.metaSig = metaSig;
      const metaNodes: HTMLElement[] = [];
      if (activeSym) metaNodes.push(el(doc, 'span', 'df-muted df-mono df-sym', activeSym));
      if (changedSince) metaNodes.push(mkBadge(doc, 'Changed since reviewed', 'warn', 'outline'));
      setHidden(ref.metaEl, metaNodes.length === 0);
      syncChildren(ref.metaEl, metaNodes);
    }

    const pivotHunk = file.hunk_ids.includes(state.activeHunkId) ? state.activeHunkId : (file.hunk_ids[0] ?? '');
    setAttr(ref.root, 'data-pivot-hunk', pivotHunk || null);
    const owning = (pivotHunk ? tIdx.hunkToSlice.get(pivotHunk) : undefined) ?? tIdx.fileOnlyToSlice.get(file.path);
    const showSlice = Boolean(owning && (state.tour?.slices.length ?? 0) > 1);
    setHidden(ref.sliceBtn, !showSlice);
    if (showSlice) setButtonLabel(ref.sliceBtn, `Slice: ${owning!.title.slice(0, 22)}`);

    const syms = (fd?.hunks ?? []).filter((h) => Boolean(h.header_symbol?.trim()));
    const showSyms = syms.length >= 2;
    setHidden(ref.symBtn, !showSyms);
    if (!showSyms && ref.symPop.open) ref.symPop.open = false;
    const symSig = showSyms ? syms.map((h) => `${h.hunk_id}:${h.header_symbol}`).join('|') : '';
    if (ref.symSig !== symSig) {
      ref.symSig = symSig;
      syncChildren(ref.symList, showSyms ? syms.map((h) => {
        const b = el(doc, 'button', 'df-sym-item', h.header_symbol!);
        b.type = 'button';
        b.addEventListener('click', () => { ref!.symPop.open = false; cb.onJumpHunk(h.hunk_id); });
        return b;
      }) : []);
    }

    const ht: HTMLElement[] = [];
    const progRec = progBadge ? renderCommitRecoveryRow(doc, progBadge, cb) : null;
    if (progRec) ht.push(progRec);
    for (const th of thIdx.headerByFile.get(file.path) ?? []) {
      ht.push(revDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb));
    }
    for (const d of state.drafts) {
      if (state.composer?.editingDraftId === d.id) continue;
      if (d.anchor.kind === 'file' && d.anchor.path === file.path) ht.push(revDom.syncDraftCard(doc, d, cb));
    }
    if (state.composer?.anchor.kind === 'file' && state.composer.anchor.path === file.path) {
      ht.push(revDom.syncComposer(doc, state.composer, state.submitting, cb));
    }
    setHidden(ref.headerThreads, ht.length === 0);
    syncChildren(ref.headerThreads, ht);

    if (!expanded) {
      if (fd && ref.bodySig.startsWith(`dv:${fd.snapshot_hash}:`)) {
        setHidden(ref.body, true);
        return ref.root;
      }
      setHidden(ref.body, false);
      const bSig = `col:${reason ?? ''}`;
      if (ref.bodySig !== bSig) {
        ref.bodySig = bSig;
        const bar = el(doc, 'div', 'df-collapsed-bar');
        bar.append(
          el(doc, 'span', 'df-muted', reason ? `${reason} (collapsed)` : 'Collapsed'),
          mkButton(doc, 'Load diff', { variant: 'outline', action: 'load-diff', onAction: () => cb.onToggleFileExpand(file.path, true) }),
        );
        syncChildren(ref.body, [bar]);
      }
      return ref.root;
    }
    setHidden(ref.body, false);

    const err = state.fileErrors.get(file.path);
    if (err) {
      const bSig = `err:${err}`;
      if (ref.bodySig !== bSig) {
        ref.bodySig = bSig;
        syncChildren(ref.body, [mkCallout(doc, 'danger', 'Could not load file diff', err,
          mkButton(doc, 'Retry', { variant: 'outline', onAction: () => cb.onToggleFileExpand(file.path, true) }))]);
      }
      return ref.root;
    }
    if (!fd && state.fileLoading.has(file.path)) {
      ref.bodySig = 'load';
      syncDelayedSkeleton(ref.body, 4, state.loadingVisible);
      return ref.root;
    }

    const svg = isSvgPath(file.path, fd?.binary?.mime_type);
    if (fd && fd.hunks.length > 0) {
      const dv = this._w(doc, `file:${file.path}`, file, fd, fd.hunks, null, owning?.slice_id, state, thIdx, revDom, cb);
      const bSig = `dv:${fd.snapshot_hash}:${fd.has_more ? 1 : 0}:${state.diffViewReady ? 1 : (state.loadingVisible ? 2 : 0)}:${svg ? mediaBodySig(file, fd, state) : ''}`;
      if (ref.bodySig !== bSig) {
        ref.bodySig = bSig;
        const bNodes: HTMLElement[] = [];
        if (svg) bNodes.push(renderBinaryOrImage(doc, file, fd, state, cb));
        if (dv) bNodes.push(dv);
        if (fd.has_more) {
          bNodes.push(mkButton(doc, 'Load more hunks', { variant: 'outline', action: 'load-more-hunks', onAction: () => cb.onLoadMoreFile(file.path) }));
        }
        syncChildren(ref.body, bNodes);
      }
    } else if (!svg && (file.is_file_only || fd?.binary || fd)) {
      const bSig = `bin:${mediaBodySig(file, fd, state)}`;
      if (ref.bodySig !== bSig) {
        ref.bodySig = bSig;
        syncChildren(ref.body, [renderBinaryOrImage(doc, file, fd, state, cb)]);
      }
    } else {
      const bSig = `unloaded:${fd ? 1 : 0}:${svg ? mediaBodySig(file, fd, state) : ''}`;
      if (ref.bodySig !== bSig) {
        ref.bodySig = bSig;
        const bNodes: HTMLElement[] = svg ? [renderBinaryOrImage(doc, file, fd, state, cb)] : [];
        if (!fd) bNodes.push(mkButton(doc, 'Load diff', { variant: 'outline', action: 'load-diff', onAction: () => cb.onToggleFileExpand(file.path, true) }));
        syncChildren(ref.body, bNodes);
      }
    }
    return ref.root;
  }

  syncSliceCard(
    doc: Document,
    slice: TourSlice,
    index: number,
    state: DiffUiState,
    tIdx: TourIndex,
    thIdx: ThreadIndex,
    revDom: DiffReviewDom,
    cb: DiffCallbacks,
  ): HTMLElement {
    let ref = this._p.get(slice.slice_id);
    if (!ref) {
      const root = el(doc, 'section', 'df-slice-card');
      root.dataset['sliceId'] = slice.slice_id;
      root.dataset['impStickySection'] = '1';
      const head = el(doc, 'header', 'df-slice-head imp-section-sticky-head');
      head.dataset['impStickyHead'] = '1';
      head.dataset['impStickyCollapsed'] = 'false';
      const heading = el(doc, 'h2', 'df-slice-title df-grow');
      heading.dataset['part'] = 'heading';
      const toggleBtn = el(doc, 'button', 'df-slice-toggle');
      toggleBtn.type = 'button';
      toggleBtn.dataset['part'] = 'trigger';
      toggleBtn.dataset['action'] = 'toggle-slice';
      const titleEl = el(doc, 'span');
      toggleBtn.appendChild(titleEl);
      toggleBtn.addEventListener('click', () => {
        const nextOpen = toggleBtn.getAttribute('aria-expanded') !== 'true';
        if (!nextOpen) {
          const anchored = anchorCollapsedStickyHeader(head);
          if (doc.activeElement === toggleBtn) toggleBtn.focus({ preventScroll: anchored });
        }
        cb.onToggleSliceExpand(slice.slice_id, nextOpen);
      });
      heading.appendChild(toggleBtn);
      const badgesEl = el(doc, 'div', 'df-slice-badges');
      const acts = el(doc, 'div', 'df-file-actions');
      const cBtn = mkButton(doc, '', {
        variant: 'ghost', icon: 'message-circle', iconOnly: true, action: 'comment-slice',
        ariaLabel: `Comment on slice ${slice.title}`, onAction: () => cb.onOpenSliceComment(slice.slice_id),
      });
      const revBadge = mkBadge(doc, '', 'neutral');
      revBadge.dataset['part'] = 'commit-badge';
      revBadge.hidden = true;
      const revCb = doc.createElement('imp-checkbox') as ImpCheckbox;
      revCb.dataset['action'] = 'slice-reviewed';
      revCb.setAttribute('aria-label', `Reviewed slice ${slice.title}`);
      revCb.appendChild(el(doc, 'span', 'df-rev-lbl', 'Reviewed'));
      revCb.addEventListener('imp-change', () => cb.onToggleSliceReviewed(slice.slice_id));
      acts.append(cBtn, revBadge, revCb);
      head.append(heading, badgesEl, acts);
      const body = el(doc, 'div', 'df-slice-body');
      const rationale = el(doc, 'p', 'df-rationale');
      const callouts = el(doc, 'div', 'df-callouts');
      const links = el(doc, 'div', 'df-link-row');
      const threads = el(doc, 'div', 'df-thread-stack');
      const hunks = el(doc, 'div', 'df-slice-hunks');
      body.append(rationale, callouts, links, threads, hunks);
      root.append(head, body);
      ref = { root, toggleBtn, titleEl, badgesEl, revBadge, revCb, body, rationale, callouts, links, threads, hunks, metaSig: '' };
      this._p.set(slice.slice_id, ref);
    }

    const orphan = Boolean(state.snapshot?.stats.orphan_dist_only);
    const cnt = thIdx.sliceCounts.get(slice.slice_id);
    const expanded = isSliceExpanded(slice, state.expandedSlices, orphan, Boolean(cnt?.unresolved));
    setAttr(ref.root, 'data-role', slice.role);
    setAttr(ref.root, 'data-expanded', expanded ? 'true' : 'false');
    setAttr(ref.root, 'data-active', state.activeSliceId === slice.slice_id ? 'true' : null);
    setAttr(ref.toggleBtn, 'aria-expanded', expanded ? 'true' : 'false');
    const sliceHead = ref.root.firstElementChild;
    if (sliceHead) setAttr(sliceHead, 'data-imp-sticky-collapsed', expanded ? 'false' : 'true');
    setText(ref.titleEl, `${index + 1}. ${slice.title}`);

    const slHashes = sliceReviewedHashes(slice, tIdx, state.fileDiffs);
    const rs = computeReviewedState(slHashes, state.reviewedHashes);
    if (ref.revCb.checked !== (rs === 'all')) ref.revCb.checked = rs === 'all';
    if (ref.revCb.indeterminate !== (rs === 'partial')) ref.revCb.indeterminate = rs === 'partial';
    const slProg = pickProgressBadge(slHashes, state.progressBadges);
    syncCommitBadgeEl(ref.revBadge, slProg);
    setAttr(ref.root, 'data-commit-state', slProg?.badge.state ?? null);

    const mSig = JSON.stringify([
      state.snapshot?.rev.snapshot_hash ?? '',
      slice.role, slice.rationale, slice.freshness, slice.hunk_refs.length, slice.file_only_refs.length,
      cnt?.unresolved ?? 0, slice.callouts?.length ?? 0, slice.symbol_links?.length ?? 0, slice.secondary_refs?.length ?? 0,
    ]);
    if (ref.metaSig !== mSig) {
      ref.metaSig = mSig;
      const bs: HTMLElement[] = [
        mkBadge(doc, ROLE_LABEL[slice.role], slice.role === 'remaining' ? 'warn' : 'neutral', 'outline'),
        mkBadge(doc, `${slice.hunk_refs.length} hunk${slice.hunk_refs.length === 1 ? '' : 's'}`, 'neutral', 'outline'),
      ];
      if (slice.file_only_refs.length) bs.push(mkBadge(doc, `${slice.file_only_refs.length} file-only`, 'neutral', 'outline'));
      if (slice.freshness === 'carried_over') bs.push(mkBadge(doc, 'Carried over', 'info', 'outline'));
      else if (slice.freshness === 'stale') bs.push(mkBadge(doc, 'Stale', 'warn'));
      if (cnt?.unresolved) bs.push(mkBadge(doc, `${cnt.unresolved} unresolved`, 'warn'));
      syncChildren(ref.badgesEl, bs);

      setText(ref.rationale, slice.rationale);
      setHidden(ref.rationale, !slice.rationale);

      const cNodes = (slice.callouts ?? []).map((co) => {
        const cm = CALLOUT_META[co.kind];
        const jump = tIdx.hunkToFile.has(co.hunk_id) ? mkButton(doc, 'Jump', {
          variant: 'ghost', action: 'jump-callout',
          onAction: () => cb.onJumpHunk(co.hunk_id, co.line_span?.start, co.line_span?.side),
        }) : undefined;
        return mkCallout(doc, cm.tone, cm.label, co.text, jump);
      });
      setHidden(ref.callouts, cNodes.length === 0);
      syncChildren(ref.callouts, cNodes);

      const lNodes: HTMLElement[] = [];
      for (const sl of slice.symbol_links ?? []) {
        if (!tIdx.hunkToFile.has(sl.to_hunk)) continue;
        lNodes.push(mkButton(doc, sl.label, {
          variant: 'outline', icon: 'link', action: 'symbol-link',
          onAction: () => cb.onJumpHunk(sl.to_hunk, sl.line ?? undefined),
        }));
      }
      for (const sr of slice.secondary_refs ?? []) {
        const hasH = Boolean(sr.hunk_id && tIdx.hunkToFile.has(sr.hunk_id));
        const hasP = Boolean(sr.path && tIdx.fileByPath.has(sr.path));
        if (!hasH && !hasP) continue;
        lNodes.push(mkButton(doc, `See also: ${sr.note || sr.path || sr.hunk_id!.slice(0, 10)}`, {
          variant: 'ghost', action: 'secondary-ref',
          onAction: () => hasH ? cb.onJumpHunk(sr.hunk_id!, sr.line_span?.start, sr.line_span?.side) : cb.onPivot({ path: sr.path! }),
        }));
      }
      setHidden(ref.links, lNodes.length === 0);
      syncChildren(ref.links, lNodes);
    }

    const st: HTMLElement[] = [];
    const slRec = slProg ? renderCommitRecoveryRow(doc, slProg, cb) : null;
    if (slRec) st.push(slRec);
    for (const th of thIdx.bySlice.get(slice.slice_id) ?? []) {
      st.push(revDom.syncThread(doc, th, thIdx.placement.get(th.root.id)!, state, cb));
    }
    for (const d of state.drafts) {
      if (state.composer?.editingDraftId === d.id) continue;
      if (d.anchor.kind === 'slice' && d.anchor.slice_id === slice.slice_id) st.push(revDom.syncDraftCard(doc, d, cb));
    }
    if (state.composer?.anchor.kind === 'slice' && state.composer.anchor.slice_id === slice.slice_id) {
      st.push(revDom.syncComposer(doc, state.composer, state.submitting, cb));
    }
    setHidden(ref.threads, st.length === 0);
    syncChildren(ref.threads, st);

    setHidden(ref.body, !expanded && st.length === 0);
    if (!expanded) {
      setHidden(ref.hunks, true);
      return ref.root;
    }
    setHidden(ref.hunks, false);

    const groups = new Map<string, string[]>();
    for (const hid of slice.hunk_refs) {
      const f = tIdx.hunkToFile.get(hid);
      if (!f) continue;
      const list = groups.get(f.path);
      if (list) list.push(hid); else groups.set(f.path, [hid]);
    }
    const gNodes: HTMLElement[] = [];
    for (const [path, hids] of groups) {
      const file = tIdx.fileByPath.get(path)!;
      const gKey = `${slice.slice_id}:${path}`;
      let grp = this._q.get(gKey);
      if (!grp) {
        const root = el(doc, 'div', 'df-slice-file');
        root.dataset['filePath'] = path;
        root.dataset['impStickySection'] = '1';
        const head = el(doc, 'div', 'df-slice-file-head imp-section-sticky-head');
        head.dataset['impStickyHead'] = '1';
        head.dataset['impStickyCollapsed'] = 'false';
        const body = el(doc, 'div', 'df-file-body');
        root.append(head, body);
        grp = { root, head, body, bodySig: '' };
        this._q.set(gKey, grp);
      }
      const firstHid = hids[0]!;
      const hSig = `${path}:${file.status}:${hids.join(',')}`;
      if (grp.head.dataset['sig'] !== hSig) {
        grp.head.dataset['sig'] = hSig;
        const sm = STATUS_META[file.status];
        const gl = el(doc, 'span', 'df-status', sm.glyph);
        gl.dataset['tone'] = sm.tone;
        syncChildren(grp.head, [
          gl,
          el(doc, 'span', 'df-file-path df-mono df-grow', path),
          mkButton(doc, 'Open in file', {
            variant: 'ghost', action: 'open-in-file',
            onAction: () => cb.onPivot({ path, hunkId: firstHid }),
          }),
        ]);
      }
      const fd = state.fileDiffs.get(path);
      const err = state.fileErrors.get(path);
      if (err) {
        const bSig = `err:${err}`;
        if (grp.bodySig !== bSig) { grp.bodySig = bSig; syncChildren(grp.body, [el(doc, 'p', 'df-err-text df-pad', err)]); }
      } else if (!fd) {
        if (state.fileLoading.has(path)) { grp.bodySig = 'load'; syncDelayedSkeleton(grp.body, 3, state.loadingVisible); }
        else if (grp.bodySig !== 'unloaded') {
          grp.bodySig = 'unloaded';
          syncChildren(grp.body, [mkButton(doc, 'Load diff', { variant: 'outline', action: 'load-diff', onAction: () => cb.onToggleFileExpand(path, true) })]);
        }
      } else {
        const hSet = new Set(hids);
        const sub = fd.hunks.filter((h) => hSet.has(h.hunk_id));
        const svg = isSvgPath(path, fd.binary?.mime_type);
        const dv = sub.length > 0 ? this._w(doc, `tour:${gKey}`, file, fd, sub, hSet, slice.slice_id, state, thIdx, revDom, cb) : null;
        const more = sub.length < hids.length && Boolean(fd.has_more);
        const bSig = `dv:${fd.snapshot_hash}:${sub.length > 0 ? 1 : 0}:${more ? 1 : 0}:${state.diffViewReady ? 1 : (state.loadingVisible ? 2 : 0)}:${svg ? mediaBodySig(file, fd, state) : ''}`;
        if (grp.bodySig !== bSig) {
          grp.bodySig = bSig;
          const kids: HTMLElement[] = [];
          if (svg) kids.push(renderBinaryOrImage(doc, file, fd, state, cb));
          if (dv) kids.push(dv);
          if (more) kids.push(mkButton(doc, 'Load more hunks', { variant: 'outline', action: 'load-more-hunks', onAction: () => cb.onLoadMoreFile(path) }));
          syncChildren(grp.body, kids);
        }
      }
      gNodes.push(grp.root);
    }

    for (const p of slice.file_only_refs) {
      const f = tIdx.fileByPath.get(p);
      if (!f) continue;
      const gKey = `${slice.slice_id}:fo:${p}`;
      let grp = this._q.get(gKey);
      if (!grp) {
        const root = el(doc, 'div', 'df-slice-file');
        root.dataset['impStickySection'] = '1';
        const head = el(doc, 'div', 'df-slice-file-head imp-section-sticky-head');
        head.dataset['impStickyHead'] = '1';
        head.dataset['impStickyCollapsed'] = 'false';
        const body = el(doc, 'div', 'df-file-body');
        root.append(head, body);
        grp = { root, head, body, bodySig: '' };
        this._q.set(gKey, grp);
      }
      const hSig = `${p}:${f.status}`;
      if (grp.head.dataset['sig'] !== hSig) {
        grp.head.dataset['sig'] = hSig;
        const sm = STATUS_META[f.status];
        const gl = el(doc, 'span', 'df-status', sm.glyph);
        gl.dataset['tone'] = sm.tone;
        syncChildren(grp.head, [gl, el(doc, 'span', 'df-file-path df-mono df-grow', p), mkButton(doc, 'Open in file', {
          variant: 'ghost', action: 'open-in-file', onAction: () => cb.onPivot({ path: p }),
        })]);
      }
      const fd = state.fileDiffs.get(p);
      const bSig = `fo:${mediaBodySig(f, fd, state)}`;
      if (grp.bodySig !== bSig) {
        grp.bodySig = bSig;
        syncChildren(grp.body, [renderBinaryOrImage(doc, f, fd, state, cb)]);
      }
      gNodes.push(grp.root);
    }
    syncChildren(ref.hunks, gNodes);
    return ref.root;
  }

  syncHiddenFilter(q: string, filter: string): void {
    const fb = this._e;
    if (!fb) return;
    if (fb.value !== q) fb.value = q;
    if (filter === 'all' && fb.shortcuts.some((s) => s.active)) {
      delete fb.dataset['filterSig'];
      fb.shortcuts = fb.shortcuts.map((s) => (s.active ? { ...s, active: false } : s));
    }
  }

  clearOutline(): void {
    this._k.clear();
    this._l.clear();
    this._m = '';
    if (this._i?.firstChild) syncChildren(this._i, []);
    if (this._j?.firstChild) syncChildren(this._j, []);
    if (this._b) setHidden(this._b, true);
    this.syncHiddenFilter('', 'all');
  }

  prune(liveFiles: ReadonlySet<string>, liveSlices: ReadonlySet<string>): void {
    for (const k of this._o.keys()) if (!liveFiles.has(k)) this._o.delete(k);
    for (const k of this._p.keys()) if (!liveSlices.has(k)) this._p.delete(k);
    for (const k of this._q.keys()) {
      const sid = k.slice(0, k.indexOf(':'));
      if (!liveSlices.has(sid)) this._q.delete(k);
    }
    for (const k of this._n.keys()) {
      if (k.startsWith('file:') && !liveFiles.has(k.slice(5))) this._n.delete(k);
      else if (k.startsWith('tour:')) {
        const rest = k.slice(5);
        const sid = rest.slice(0, rest.indexOf(':'));
        if (!liveSlices.has(sid)) this._n.delete(k);
      }
    }
  }
}
