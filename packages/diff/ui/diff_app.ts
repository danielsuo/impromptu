// packages/diff/ui/diff_app.ts — Async controller for Diff Mode (`diff.view`, `/?view=diff`).
// Lazy-loads `<imp-diff-view>` + `diff_view.css`, coordinates `/api/diff/*` via `./diff_api.js`,
// SSE-driven `preserveDom` refreshes, draft persistence, keyboard shortcuts, and WebMCP commands.

import type { DiffViewBlameSpan, DiffViewCommentOpenDetail, DiffViewContextExpandDetail, DiffViewMode, DiffViewSelection } from '@imp/components/diff_view';
import { hasPageSearchHost, recoverFilterFocus, registerPageSearch } from '@imp/components/omnibox_search';
import { createWorkingToasts } from '@imp/components/toast';
import { getDefaultImpClient } from '@imp/core/host/client';
import type { CommandSpec } from '@imp/core/dispatch';
import type { DrivableHandle } from '@imp/core/drivable';
import { announce } from '@imp/core/focus';
import { signal } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import {
  ACTION_DIFF_PROGRESS,
  ACTION_DIFF_REPLY,
  ACTION_DIFF_RESOLVE,
  ACTION_DIFF_SUBMIT,
  type DiffPurgeReason,
  asDiffOutboxState,
  createDiffApi,
  createDiffReviewOps,
  enqueueDiffProgress,
  enqueueDiffReply,
  enqueueDiffResolve,
  enqueueDiffSubmit,
  errMsg,
  isAbort,
  projectDiffOutbox,
  registerDiffOutboxExecutors,
} from './diff_api.js';
import { bindDiffOutboxLifecycle, createDiffCommitCallbacks, watchDiffOutboxOp } from './diff_types.js';
import {
  applyDiffFocus,
  attachDiffDrivable,
  bindDiffKeys,
  bindDiffLifecycle,
  bindDiffPrefetch,
  bindSplitPref,
  bindStepperSwipe,
  bindViewport,
  blameRange,
  computeCommentStep,
  createChromeEmitter,
  createDelayedFlag,
  createDiffHostEnv,
  createDiffReviewOverlay,
  createDraftStore,
  focusPickerRow,
  loadDiffViewComponent,
  makeComposerState,
  openActiveComment,
  resolveDiffViewCssUrl,
  reviewRespSig,
  scrollToSliceCard,
  seedSnapshotFocus,
  stepListNav,
  toggleMultiHunkSpan,
} from './diff_dom.js';
import {
  type ThreadIndex,
  type TourIndex,
  buildChangeAnchor,
  buildFileAnchor,
  buildInlineAnchor,
  buildSliceAnchor,
  collectVisibleFilePaths,
  computePivotTarget,
  computeReviewedState,
  fileReviewedHashes,
  hasChangeScheme,
  indexThreads,
  indexTour,
  makeClientOpId,
  mergeContextLines,
  normalizePickerScope,
  normalizeWorktreeScope,
  parseDiffRoute,
  putLru,
  resolveActiveTab,
  resolveCanonicalChangeRef,
  sliceReviewedHashes,
  touchLru,
} from './diff_model.js';
import { type ImpDiffPage, defineDiffPage } from './diff_render.js';
import {
  type AnchorSpan,
  type ChangeSnapshot,
  type ChangeTour,
  type CommentAnchor,
  DIFF_MAX_L1_FILES,
  type DiffBlobPair,
  type DiffCallbacks,
  type DiffCommentView,
  type DiffCommitBadgeInfo,
  type DiffComposerState,
  type DiffDraft,
  type DiffListResp,
  type DiffProgressView,
  type DiffReviewResp,
  type DiffReviewView,
  type DiffRouteState,
  type DiffSide,
  type DiffTab,
  type DiffTaskInfo,
  type DiffUiState,
  type FileDiff,
  IMP_DIFF_PAGE_TAG,
  type ImageCompareMode,
  type ProviderDescribe,
  type SubmitGrouping,
  type SubmitMode,
} from './diff_types.js';
import type { DiffWidgetHost } from './index.js';

export { resolveDiffViewCssUrl };

const SSE_DEBOUNCE_MS = 350;
const INITIAL_EAGER_FILES = 16;
const SIGN_IN_MSG = 'Sign in required.';

export function mountDiffView(root: HTMLElement, ctx: WidgetContext, host?: DiffWidgetHost, executorsRegistered = false): void {
  defineDiffPage();
  const page = root.ownerDocument.createElement(IMP_DIFF_PAGE_TAG) as ImpDiffPage;
  root.replaceChildren(page);
  let authRequired = Boolean(ctx.state.sync?.peek().authRequired), needsReload = false;
  let handlePurge = (_r: DiffPurgeReason): void => {};
  const env = createDiffHostEnv(root, page, ctx, host, () => authRequired, (r) => handlePurge(r), () => api.cancelPrefetches());
  const { doc, win, inWorkbenchShell, isOffline, defaultTabPref, isViewActive, navigate } = env;
  const httpClient = host?.client ?? getDefaultImpClient();
  let route: DiffRouteState = parseDiffRoute(ctx.params.peek());
  const api = createDiffApi(httpClient, () => route.store || host?.getStoreId?.() || '', env.apiOpts);
  let diffMultiMod: typeof import('./diff_direct_store.js') | null = null;
  const pickerMultiCache = new Map<string, DiffListResp>();
  const outboxState = asDiffOutboxState(host?.state ?? ctx.state);
  if (outboxState && !executorsRegistered) {
    registerDiffOutboxExecutors({
      state: outboxState,
      client: httpClient,
      ...(host?.registerActionExecutor ? { registerActionExecutor: host.registerActionExecutor } : {}),
      signal: ctx.signal,
    });
  }
  const viewerName = (): string => env.apiOpts.getViewer?.() || 'You';
  const modePref = ctx.state.local<string>('persisted', 'diff.mode', 'unified');
  const wrapPref = ctx.state.local<boolean>('persisted', 'diff.wrap', false);
  const splitPref = ctx.state.local<number>('persisted', 'diff.split', 0.24);
  const draftStore = createDraftStore(host, ctx.state.local<Record<string, string>>('persisted', 'diff.drafts', {}));

  let canonicalRef = '', loadedChange = '', viewportWidth = win?.innerWidth || 1280, keyboardOpen = false;
  let diffViewReady = Boolean(typeof customElements !== 'undefined' && customElements.get('imp-diff-view'));
  let loading = false, error: string | null = null, notice: string | null = null;
  let pickerLoading = false, pickerError: string | null = null, picker: DiffListResp | null = null, pickerInput = '';
  let pendingPickerFocusRef: string | null = null;
  let knownProviders: readonly ProviderDescribe<unknown>[] = [];
  let knownReviewProviders: readonly ProviderDescribe<unknown>[] = [];
  let snapshot: ChangeSnapshot | null = null;
  let tour: ChangeTour | null = null, pendingTour: ChangeTour | null = null, tourError: string | null = null;
  let review: DiffReviewView | null = null, syncingReview = false;
  let comments: readonly DiffCommentView[] = [], unresolvedCount = 0;
  let progress: DiffProgressView | null = null, reviewedHashes = new Set<string>();
  let commentBadges: ReadonlyMap<string, DiffCommitBadgeInfo> = new Map();
  let progressBadges: ReadonlyMap<string, DiffCommitBadgeInfo> = new Map();
  const committedOps = new Set<string>(), cancelledOps = new Set<string>();
  const undoRestores = new Map<string, () => void>();
  let activeOutboxIds = new Set<string>();
  const fileDiffs = new Map<string, FileDiff>(), fileLoading = new Set<string>(), fileErrors = new Map<string, string>();
  const fileBlame = new Map<string, readonly DiffViewBlameSpan[]>(), fileBlobs = new Map<string, DiffBlobPair>();
  const mediaUrls = new Map<string, string>(), imageModes = new Map<string, ImageCompareMode>();
  const imageSteps = new Map<string, number>(), imageShowBefore = new Set<string>();
  const expandedFiles = new Map<string, boolean>(), expandedSlices = new Map<string, boolean>(), collapsedDirs = new Set<string>();
  let flatTree = false, treeScrollTop = 0, authorFilter = '';
  const hasDiffFilter = (): boolean => route.q.length > 0 || route.filter !== 'all' || authorFilter.length > 0;
  const searchActive = signal(hasDiffFilter());
  const searchQuery = signal(route.q);
  const searchVersion = signal(0);
  const syncSearchState = (bump = false): void => {
    const act = hasDiffFilter();
    if (searchActive.peek() !== act) searchActive.value = act;
    if (searchQuery.peek() !== route.q) searchQuery.value = route.q;
    if (bump) searchVersion.value = searchVersion.peek() + 1;
  };
  let mode: DiffViewMode = modePref.peek() === 'split' ? 'split' : 'unified';
  let wrap = Boolean(wrapPref.peek()), ignoreWhitespace = false, showBlame = false;
  let activePath = '', activeHunkId = '', activeSliceId = '', activeCommentId = '';
  let activeSelection: { path: string; sel: DiffViewSelection } | null = null;
  let multiHunkSpans: AnchorSpan[] = [];
  let outlineCollapsed = false, outlineOpen = false, rosterOpen = false, reviewDrawerOpen = false;
  let drafts: DiffDraft[] = [];
  const selectedComments = new Map<string, string>(), replyDrafts = new Map<string, string>();
  const busyComments = new Set<string>(), tasks = new Map<string, DiffTaskInfo>();
  let grouping: SubmitGrouping = 'smart', submitMode: SubmitMode = 'amend';
  let submitting = false, submitError: string | null = null, pendingSubmitOpId: string | null = null;
  let composer: DiffComposerState | null = null, composerOrigin: HTMLElement | null = null;
  let replyOpenId: string | null = null, lastRevSig = '';
  let linkedTaskIds = new Set<string>();
  let tIdx: TourIndex = indexTour(null, null), thIdx: ThreadIndex = indexThreads([], tIdx);
  let idxSnap: ChangeSnapshot | null = null, idxTour: ChangeTour | null = null;
  let idxComments: readonly DiffCommentView[] = comments, idxTIdx = tIdx, idxAuthor = '';
  let loadAc: AbortController | null = null, pickerAc: AbortController | null = null;
  let cancelSse = (): void => {}, rafId: number | null = null;
  let treeScrollBound = false, pendingFocus: string | null = null, loadGen = 0;
  let drv: DrivableHandle | null = null;

  const persistDrafts = (): void => { if (snapshot) draftStore.save(snapshot.change_key, drafts); };
  const activeTab = (): DiffTab => resolveActiveTab(route.tab, snapshot, defaultTabPref());
  const canSyncReview = (): boolean => Boolean(
    review || (canonicalRef && knownReviewProviders.some((p) => p.schemes.some((s) => canonicalRef.startsWith(`${s}:`)))),
  );
  const emitChrome = createChromeEmitter(page, inWorkbenchShell, ctx.signal);
  const curSig = (): AbortSignal => loadAc?.signal ?? ctx.signal;
  const useWs = (): boolean => Boolean(ignoreWhitespace && snapshot?.caps.ignore_whitespace);
  const scheduleNextSlice = bindDiffPrefetch(page, ctx.signal, api, () => ({
    snapshot, tour, routeChange: route.change, canonicalRef, tab: activeTab(), defaultTab: defaultTabPref(),
    activeSliceId, ignoreWs: useWs(), tIdx, providers: knownProviders, reviewProviders: knownReviewProviders,
  }));

  const clearSnapState = (): void => {
    fileDiffs.clear(); fileLoading.clear(); fileErrors.clear(); fileBlame.clear();
    fileBlobs.clear(); mediaUrls.clear(); api.revokeUrls();
    snapshot = null; tour = null; pendingTour = null; tourError = null; lastRevSig = '';
  };
  const revOv = createDiffReviewOverlay();
  const toasts = createWorkingToasts(doc, ctx.signal);
  const syncRev = (p = revOv.project()): void => {
    if (outboxState && (snapshot || canonicalRef)) {
      const op = projectDiffOutbox(
        outboxState.outbox?.peek() ?? [],
        snapshot?.change_key ?? '',
        canonicalRef,
        {
          offline: isOffline(),
          viewerName: viewerName(),
          baseComments: p.comments,
          baseUnresolved: p.unresolvedCount,
          baseProgress: p.progress,
          baseReviewed: p.reviewedHashes,
        },
      );
      comments = op.comments;
      unresolvedCount = op.unresolvedCount;
      progress = op.progress;
      reviewedHashes = op.reviewedHashes;
      commentBadges = op.commentBadges;
      progressBadges = op.progressBadges;
      activeOutboxIds = new Set(op.changeEntries.map((e) => e.clientOpId));
    } else {
      comments = p.comments;
      unresolvedCount = p.unresolvedCount;
      progress = p.progress;
      reviewedHashes = p.reviewedHashes;
      commentBadges = new Map();
      progressBadges = new Map();
      activeOutboxIds = new Set();
    }
    lastRevSig = '';
  };
  const isLive = (g: number): boolean => g === loadGen && !ctx.signal.aborted;
  const say = (m: string): void => announce(m, 'polite', doc);
  const clearReviewState = (): void => {
    review = null; syncRev(revOv.clear()); busyComments.clear(); toasts.clear();
    commentBadges = new Map(); progressBadges = new Map(); activeOutboxIds = new Set();
    undoRestores.clear(); committedOps.clear(); cancelledOps.clear();
    linkedTaskIds = new Set();
    selectedComments.clear(); composer = null; replyOpenId = null; multiHunkSpans = [];
    activeSelection = null; pendingSubmitOpId = null; submitError = null; activeCommentId = '';
  };
  const applyReview = (r: DiffReviewResp, fromNet = false, started?: readonly [number, number]): boolean => {
    const sig = reviewRespSig(r);
    if (sig === lastRevSig && !revOv.active() && !activeOutboxIds.size) return false;
    review = r.review ?? null;
    syncRev(revOv.apply(r, fromNet, started));
    lastRevSig = sig;
    linkedTaskIds = new Set(comments.flatMap((c) => c.linked_task_ids ?? []));
    return true;
  };
  const cacheCurrentReview = (): void => {
    const sh = snapshot?.rev.snapshot_hash;
    if (!snapshot || !canonicalRef || !sh) return;
    const b = revOv.base();
    api.putReview(canonicalRef, sh, {
      schema_version: 1,
      change_ref: canonicalRef,
      change_key: snapshot.change_key,
      review,
      comments: b.baseComments,
      unresolved_count: b.baseUnresolved ?? b.baseComments.filter((c) => !c.is_reply && c.status !== 'resolved').length,
      progress: b.baseProgress,
    });
  };

  const loadDelay = createDelayedFlag(env.delayMs, () => schedule());
  const pickerDelay = createDelayedFlag(env.delayMs, () => schedule());

  const flush = (): void => {
    if (rafId !== null) { win?.cancelAnimationFrame?.(rafId); rafId = null; }
    if (ctx.signal.aborted) return;
    if (idxSnap !== snapshot || idxTour !== tour) { idxSnap = snapshot; idxTour = tour; tIdx = indexTour(snapshot, tour); }
    if (idxComments !== comments || idxTIdx !== tIdx || idxAuthor !== authorFilter) {
      idxComments = comments; idxTIdx = tIdx; idxAuthor = authorFilter;
      thIdx = indexThreads(comments, tIdx, authorFilter);
    }
    const tab = activeTab();
    const loadingVisible = loadDelay.sync(Boolean(route.change && !error && (
      !snapshot || (tab === 'tour' && !tour && !tourError) || fileLoading.size > 0 || (!diffViewReady && fileDiffs.size > 0)
    )));
    const pickerLoadingVisible = pickerDelay.sync(Boolean(!route.change && !picker && !pickerError && pickerLoading));
    const state: DiffUiState = {
      route, activeTab: tab, inWorkbenchShell, viewportWidth, keyboardOpen,
      offline: isOffline(), diffViewReady, loading, loadingVisible, error, notice,
      pickerLoading, pickerLoadingVisible, pickerError, picker, pickerScope: normalizePickerScope(route.scope), pickerInput,
      snapshot, tour, pendingTour, tourError, review, canSyncReview: canSyncReview(), syncingReview,
      comments, unresolvedCount, progress, reviewedHashes,
      fileDiffs, fileLoading, fileErrors, fileBlame, fileBlobs, mediaUrls,
      imageModes, imageSteps, imageShowBefore, expandedFiles, expandedSlices, collapsedDirs,
      flatTree, treeScrollTop, authorFilter, mode, wrap, ignoreWhitespace, showBlame,
      activePath, activeHunkId, activeSliceId, activeCommentId, activeSelection, multiHunkSpans,
      outlineCollapsed, outlineOpen, rosterOpen, reviewDrawerOpen,
      drafts, selectedComments, grouping, submitMode, submitting, submitError,
      composer, replyOpenId, replyDrafts, busyComments,
      commentBadges, progressBadges, outboxEnabled: Boolean(outboxState),
      tasks, nowMs: Date.now(),
    };
    page.render(state, tIdx, thIdx);
    if (!treeScrollBound) {
      const ts = page.getTreeScroll();
      if (ts) {
        treeScrollBound = true;
        ts.addEventListener('scroll', () => { treeScrollTop = ts.scrollTop; if (ts.dataset['virtual'] === 'true') schedule(); }, { passive: true, signal: ctx.signal });
      }
    }
    emitChrome(snapshot, route.change, route.task);
    if (pendingFocus && snapshot) {
      const fr = applyDiffFocus(page, pendingFocus, tab, tIdx, activeHunkId, activeSliceId, (tb, p, h, s) => page.findDiffView(tb, p, h, s));
      if (fr.done) { pendingFocus = null; if (fr.commentId) activeCommentId = fr.commentId; }
    }
    if (!route.change && pendingPickerFocusRef && (focusPickerRow(page, pendingPickerFocusRef) || !pickerLoading)) {
      pendingPickerFocusRef = null;
    }
    syncSearchState(true);
    drv?.bumpEpoch();
  };

  const clearDiffFilters = (restoreFocus = false): boolean => {
    const hadQ = route.q.length > 0, hadF = route.filter !== 'all', hadA = authorFilter.length > 0;
    if (!hadQ && !hadF && !hadA) return false;
    const prev = doc.activeElement;
    const patch: Record<string, unknown> = {};
    if (hadQ) patch['q'] = '';
    if (hadF) patch['filter'] = '';
    route = { ...route, q: '', filter: 'all' };
    authorFilter = '';
    syncSearchState();
    if (hadQ || hadF) navigate(patch, true);
    flush();
    if (restoreFocus) recoverFilterFocus(doc, prev, page);
    return true;
  };

  const schedule = (): void => {
    if (ctx.signal.aborted || rafId !== null) return;
    if (win?.requestAnimationFrame) rafId = win.requestAnimationFrame(flush);
    else flush();
  };

  handlePurge = (reason) => {
    loadGen++; loadAc?.abort(); loadAc = null; pickerAc?.abort(); pickerAc = null;
    cancelSse();
    loadDelay.reset(); pickerDelay.reset();
    clearSnapState(); clearReviewState();
    expandedFiles.clear(); expandedSlices.clear(); replyDrafts.clear(); tasks.clear();
    drafts = []; picker = null; knownProviders = []; knownReviewProviders = [];
    loadedChange = ''; canonicalRef = ''; loading = false; pickerLoading = false; notice = null;
    const msg = reason === 'auth' || reason === 'purge' ? SIGN_IN_MSG : null;
    error = msg; pickerError = msg;
    if (reason === 'scope') needsReload = true;
    flush();
  };

  const ensureDiffViewLoaded = (): void => {
    void loadDiffViewComponent(doc, host?.diffViewCssUrl, api.baseUrl, diffViewReady,
      () => { diffViewReady = true; schedule(); },
      (e) => { if (!ctx.signal.aborted) { error = `Failed to load diff renderer: ${errMsg(e)}`; schedule(); } });
  };

  const loadProviders = async (sig: AbortSignal): Promise<void> => {
    if (knownProviders.length || knownReviewProviders.length || isOffline()) return;
    try {
      const r = await api.listChanges('recent', 1, false, sig);
      knownProviders = r.providers ?? [];
      knownReviewProviders = r.review_providers ?? [];
    } catch { /* fallback to verbatim ref */ }
  };

  const loadPicker = async (remote = false): Promise<void> => {
    api.syncScope(); api.cancelPrefetches(); needsReload = false;
    pickerAc?.abort();
    const ac = (pickerAc = new AbortController());
    pickerLoading = true; pickerError = null;
    if (!picker) pickerDelay.reset();
    flush();
    try {
      const stSpaces = (ctx.state as { readonly spaces?: { readonly peek?: () => readonly unknown[] } }).spaces?.peek?.();
      const gCfg = (globalThis as { readonly __impDirectStoreConfig?: { readonly stores?: readonly unknown[] } }).__impDirectStoreConfig;
      const maybeMulti = (Array.isArray(stSpaces) && stSpaces.length >= 2)
        || (Array.isArray(gCfg?.stores) && gCfg.stores.length >= 2)
        || Boolean(route.store);
      let r: DiffListResp;
      if (maybeMulti) {
        const dm = diffMultiMod ?? (diffMultiMod = await import('./diff_direct_store.js'));
        if (ac.signal.aborted || ctx.signal.aborted) return;
        const spaces = await dm.discoverDiffSpaces({ client: httpClient, stateSpaces: stSpaces ?? null, signal: ac.signal });
        if (ac.signal.aborted || ctx.signal.aborted) return;
        if (spaces.length >= 2) {
          r = await dm.fetchMultiSpaceChanges({
            spaces,
            ...(route.store ? { activeSpaceId: route.store } : {}),
            cachedByStore: pickerMultiCache,
            onRevokeStore: (sid) => { pickerMultiCache.delete(sid); },
            signal: ac.signal,
            fetchSpace: async (sp, spSig) => {
              const spApi = createDiffApi(httpClient, () => sp.id, env.apiOpts);
              const res = await spApi.listChanges(normalizePickerScope(route.scope), 50, remote, spSig);
              pickerMultiCache.set(sp.id, res);
              return res;
            },
          });
        } else {
          r = await api.listChanges(normalizePickerScope(route.scope), 50, remote, ac.signal);
        }
      } else {
        r = await api.listChanges(normalizePickerScope(route.scope), 50, remote, ac.signal);
      }
      if (ac.signal.aborted || ctx.signal.aborted) return;
      picker = r; knownProviders = r.providers ?? []; knownReviewProviders = r.review_providers ?? [];
    } catch (e) {
      if (!isAbort(e) && !ctx.signal.aborted && pickerAc === ac) pickerError = errMsg(e);
    } finally {
      if (pickerAc === ac) { pickerLoading = false; schedule(); }
    }
  };

  const loadBlame = async (path: string): Promise<void> => {
    if (!snapshot?.caps.blame || !showBlame || fileBlame.has(path)) return;
    const rg = blameRange(fileDiffs.get(path));
    if (!rg) return;
    const gen = loadGen, sh = snapshot.rev.snapshot_hash;
    try {
      const b = await api.getBlame(canonicalRef, sh, path, rg[0], rg[1], curSig());
      if (gen === loadGen && snapshot?.rev.snapshot_hash === sh) { putLru(fileBlame, path, b, DIFF_MAX_L1_FILES); schedule(); }
    } catch { /* optional blame */ }
  };

  const loadFile = async (path: string, cursor?: string): Promise<FileDiff | undefined> => {
    if (!snapshot) return undefined;
    if (!cursor && fileDiffs.has(path)) return touchLru(fileDiffs, path);
    if (fileLoading.has(path)) return fileDiffs.get(path);
    const gen = loadGen, ref = canonicalRef, sh = snapshot.rev.snapshot_hash, ws = useWs();
    const ok = (): boolean => gen === loadGen && !ctx.signal.aborted && snapshot?.rev.snapshot_hash === sh && useWs() === ws;
    if (!cursor) {
      const warm = api.peekFile(ref, sh, path, ws);
      if (!ok()) return undefined;
      if (warm) {
        putLru(fileDiffs, path, warm, DIFF_MAX_L1_FILES);
        fileErrors.delete(path);
        if (showBlame) void loadBlame(path);
        return warm;
      }
    }
    fileLoading.add(path); fileErrors.delete(path); schedule();
    try {
      if (!cursor && !api.isFileInFlight(ref, sh, path, ws) && api.hasColdFiles()) {
        const cold = await api.readFile(ref, sh, path, ws);
        if (!ok()) return undefined;
        if (cold) {
          putLru(fileDiffs, path, cold, DIFF_MAX_L1_FILES);
          if (showBlame) void loadBlame(path);
          return cold;
        }
      }
      const fd = await api.getFile(ref, sh, path, ws, cursor, curSig());
      if (!ok()) return undefined;
      const prev = cursor ? fileDiffs.get(path) : undefined;
      const merged = prev ? { ...fd, hunks: [...prev.hunks, ...fd.hunks] } : fd;
      putLru(fileDiffs, path, merged, DIFF_MAX_L1_FILES);
      if (showBlame) void loadBlame(path);
      return merged;
    } catch (e) {
      if (!isAbort(e) && ok()) fileErrors.set(path, errMsg(e));
      return undefined;
    } finally {
      if (ok()) { fileLoading.delete(path); schedule(); }
    }
  };

  const loadVisibleFiles = (preferSlice = activeSliceId): void => {
    if (!snapshot) return;
    const want = collectVisibleFilePaths(snapshot, tour, activeTab(), expandedFiles, expandedSlices, comments, authorFilter, preferSlice);
    for (const p of want.slice(0, INITIAL_EAGER_FILES)) {
      if (!fileDiffs.has(p) && !fileLoading.has(p) && !fileErrors.has(p)) void loadFile(p);
    }
  };

  const loadReview = async (gen: number, sig: AbortSignal): Promise<void> => {
    if (!canonicalRef) return;
    const sh = snapshot?.rev.snapshot_hash;
    let netDone = false;
    if (!review && sh) {
      const wr = api.peekReview(canonicalRef, sh);
      if (gen !== loadGen) return;
      if (wr) applyReview(wr);
      else {
        if (outboxState) { syncRev(); schedule(); }
        void api.readReview(canonicalRef, sh).then((cr) => {
          if (!cr || netDone || gen !== loadGen || ctx.signal.aborted || snapshot?.rev.snapshot_hash !== sh) return;
          applyReview(cr); schedule();
        });
      }
    }
    if (isOffline()) {
      if (outboxState) { syncRev(); schedule(); }
      return;
    }
    const started = revOv.stamp();
    try {
      const r = await api.getReview(canonicalRef, sh, sig);
      netDone = true;
      if (gen !== loadGen || ctx.signal.aborted || snapshot?.rev.snapshot_hash !== sh) return;
      const changed = applyReview(r, true, started);
      if (linkedTaskIds.size) void api.fetchTasks([...linkedTaskIds], tasks, ctx.signal).then((ch) => { if (ch && gen === loadGen) schedule(); });
      if (changed) { loadVisibleFiles(); schedule(); }
    } catch { /* cold IDB read above or prior overlay remains visible */ }
  };

  const loadTour = async (gen: number, sig: AbortSignal, fromSse = false): Promise<void> => {
    if (!snapshot) return;
    const ref = canonicalRef, sh = snapshot.rev.snapshot_hash, bsh = snapshot.interdiff?.from_snapshot_hash;
    const ok = (): boolean => gen === loadGen && !ctx.signal.aborted && snapshot?.rev.snapshot_hash === sh;
    const setTour = (next: ChangeTour): void => {
      tourError = null;
      if (fromSse && tour && tour.tour_id !== next.tour_id && next.source !== 'deterministic') pendingTour = next;
      else { tour = next; if (!activeSliceId) activeSliceId = route.section || next.slices[0]?.slice_id || ''; }
    };
    if (!fromSse && !tour) {
      const hit = api.peekTour(ref, sh, bsh, true);
      if (!ok()) return;
      if (hit) { setTour(hit.data); if (hit.freshPrefetch || isOffline()) return; }
      else if (isOffline()) {
        const cold = await api.readTour(ref, sh, bsh);
        if (cold && ok()) { setTour(cold); loadVisibleFiles(); schedule(); return; }
      }
    }
    try {
      const next = await api.getTour(ref, sh, bsh, sig);
      if (!ok()) return;
      if (fromSse && tour && tour.tour_id === next.tour_id && tour.source === next.source) return;
      setTour(next);
      loadVisibleFiles(); scheduleNextSlice(); schedule();
    } catch (e) {
      if (!isAbort(e) && ok() && !tour) {
        const cold = await api.readTour(ref, sh, bsh);
        if (!ok()) return;
        if (cold) { setTour(cold); loadVisibleFiles(); } else tourError = errMsg(e);
        schedule();
      }
    }
  };

  const startSnapshot = (snap: ChangeSnapshot, ref: string, gen: number, sig: AbortSignal, resetExp: boolean): void => {
    if (resetExp) { expandedFiles.clear(); expandedSlices.clear(); }
    snapshot = snap; canonicalRef = snap.change_ref || ref;
    submitMode = snap.mutable ? 'amend' : 'follow_up';
    drafts = draftStore.load(snap.change_key);
    const sf = seedSnapshotFocus(snap, route.focus, expandedFiles);
    activePath = sf.path; activeHunkId = sf.hunkId;
    activeSliceId = route.section; pendingFocus = route.focus || null;
    loading = false; error = null;
    void loadProviders(sig).then(() => { if (gen === loadGen) schedule(); });
    void loadReview(gen, sig);
    void loadTour(gen, sig);
    loadVisibleFiles();
  };

  const loadSnapshot = async (): Promise<void> => {
    api.syncScope(); needsReload = false;
    loadAc?.abort();
    const ac = (loadAc = new AbortController());
    let gen = ++loadGen;
    if (loadedChange !== route.change) { loadedChange = route.change; clearReviewState(); }
    else { busyComments.clear(); toasts.clear(); }
    loading = true; error = null; loadDelay.reset();
    clearSnapState(); expandedFiles.clear(); expandedSlices.clear();
    void ensureDiffViewLoaded();
    const sc = route.scope === 'staged' || route.scope === 'unstaged' || route.scope === 'worktree' ? route.scope : undefined;
    const rev = route.rev, base = route.base;
    try {
      let ref = route.change;
      if (!hasChangeScheme(ref)) {
        if (!knownProviders.length && !knownReviewProviders.length && !isOffline()) {
          api.cancelPrefetches(); flush();
          await loadProviders(ac.signal);
          if (gen !== loadGen || ctx.signal.aborted) return;
        }
        ref = resolveCanonicalChangeRef(ref, knownProviders, knownReviewProviders);
      }
      canonicalRef = ref;
      const warm = api.peekSnapshot(ref, rev, base, sc, true);
      if (warm) startSnapshot(warm.data, ref, gen, ac.signal, false);
      const off = isOffline();
      if (warm && (warm.freshPrefetch || off)) {
        api.cancelPrefetches(); scheduleNextSlice(); flush();
        return;
      }
      if (!warm && off) {
        api.cancelPrefetches(); flush();
        const cold = await api.readSnapshot(ref, rev, base, sc);
        if (gen !== loadGen || ctx.signal.aborted) return;
        if (cold) { startSnapshot(cold, ref, gen, ac.signal, false); flush(); return; }
      }
      let netDone = false;
      const req = api.getSnapshot(ref, rev, base, sc, ac.signal);
      api.cancelPrefetches();
      if (warm) scheduleNextSlice();
      else {
        void api.readSnapshot(ref, rev, base, sc).then((cold) => {
          if (!cold || netDone || gen !== loadGen || ctx.signal.aborted || snapshot) return;
          startSnapshot(cold, ref, gen, ac.signal, false);
          scheduleNextSlice(); flush();
        });
      }
      flush();
      const snap = await req;
      netDone = true;
      if (gen !== loadGen || ctx.signal.aborted) return;
      const prev = snapshot;
      if (prev && prev.rev.snapshot_hash === snap.rev.snapshot_hash) {
        snapshot = snap; canonicalRef = snap.change_ref || ref;
        submitMode = snap.mutable ? 'amend' : 'follow_up';
        if (prev.interdiff?.from_snapshot_hash !== snap.interdiff?.from_snapshot_hash) { tour = null; void loadTour(gen, ac.signal); }
        loadVisibleFiles(); schedule();
      } else {
        let nextSig = ac.signal;
        if (prev) { ac.abort(); nextSig = (loadAc = new AbortController()).signal; gen = ++loadGen; api.cancelPrefetches(); clearSnapState(); clearReviewState(); loadDelay.reset(); }
        startSnapshot(snap, ref, gen, nextSig, Boolean(prev));
        scheduleNextSlice();
        if (prev) flush(); else schedule();
      }
    } catch (e) {
      if (isAbort(e) || gen !== loadGen || ctx.signal.aborted) return;
      if (!snapshot) {
        const cold = await api.readSnapshot(canonicalRef || route.change, rev, base, sc);
        if (gen !== loadGen || ctx.signal.aborted) return;
        if (cold) { startSnapshot(cold, canonicalRef || route.change, gen, ac.signal, false); flush(); return; }
        loading = false; error = errMsg(e); schedule();
      }
    }
  };

  const ops = createDiffReviewOps({
    api, toasts, busy: busyComments, isOffline, gen: () => loadGen, isLive, sig: curSig,
    sync: () => syncRev(), flush, schedule, say, setNotice: (m) => { notice = m; },
    reload: loadReview, getProgress: () => progress, getReviewed: () => reviewedHashes,
    beginReviewed: revOv.beginReviewed, enqueueProgress: revOv.enqueueProgress,
  });
  const { guardOnline } = ops;

  const watchDiffOp = (
    opId: string,
    o: { pending: string; done: string; tone?: 'ok' | 'neutral'; err: string; wt?: import('@imp/components/toast').ImpToast | null },
  ): void => {
    if (!outboxState) return;
    const g = loadGen;
    watchDiffOutboxOp(outboxState, opId, {
      signal: ctx.signal,
      toasts,
      isOffline,
      isLive: () => isLive(g),
      isCommitted: (id) => committedOps.has(id),
      isCancelled: (id) => cancelledOps.has(id),
      onUndo: (id) => { void cb.onCommitUndo?.(id); },
      ...o,
    });
  };

  const toggleReviewed = async (hashes: readonly string[], label: string, resolve?: () => Promise<readonly string[]>): Promise<void> => {
    if (!outboxState) { await ops.toggleReviewed(snapshot, canonicalRef, hashes, label, resolve); return; }
    if (!snapshot || !hashes.length) return;
    const g = loadGen, snap = snapshot, ref = canonicalRef;
    const want = computeReviewedState(hashes, reviewedHashes) !== 'all';
    const word = want ? 'reviewed' : 'unreviewed';
    const done = `Marked ${label} ${word}`;
    let target = hashes;
    if (resolve && !isOffline()) {
      try {
        target = await resolve();
        if (!isLive(g) || !target.length) return;
      } catch (e) {
        if (isLive(g) && !isAbort(e)) {
          notice = `Could not save progress: ${errMsg(e)}`;
          toasts.emit({ title: 'Could not save progress', description: errMsg(e), tone: 'danger', durationMs: 4000 });
          schedule();
        }
        return;
      }
    }
    const base = revOv.base();
    const pending = `Marking ${label} ${word}\u2026`;
    const wt = isOffline() ? null : toasts.open(pending);
    const resP = enqueueDiffProgress(outboxState, {
      changeKey: snap.change_key,
      changeRef: ref,
      revId: snap.rev.rev_id,
      snapHash: snap.rev.snapshot_hash,
      hashes: target,
      wantReviewed: want,
      label,
      baseReviewed: base.baseReviewed,
      ...(base.baseProgress ? { expectedVersion: base.baseProgress.version } : {}),
    });
    syncRev(); say(done); flush();
    try {
      const res = await resP;
      if (!isLive(g)) { toasts.dismiss(wt); return; }
      if (res.cancelled) {
        syncRev(); flush();
        toasts.settle(wt, { title: `Reverted ${label}`, tone: 'neutral', durationMs: 2000 });
      } else if (res.entry) {
        watchDiffOp(res.entry.clientOpId, { pending, done, tone: 'neutral', err: 'Could not save progress', wt });
      } else {
        toasts.dismiss(wt);
      }
    } catch (e) {
      if (isLive(g)) {
        notice = `Could not save progress: ${errMsg(e)}`;
        toasts.settle(wt, { title: 'Could not save progress', description: errMsg(e), tone: 'danger', durationMs: 4000 });
        syncRev(); flush();
      } else toasts.dismiss(wt);
    }
  };

  const openComposer = (anchor: CommentAnchor, existing?: DiffDraft): void => {
    if (doc.activeElement instanceof HTMLElement) composerOrigin = doc.activeElement;
    composer = makeComposerState(anchor, existing);
    flush(); page.getComposerInput()?.focus();
  };

  const submitBatch = async (
    batchDrafts: readonly DiffDraft[],
    selected: readonly { comment_id: string; expected_version?: number; user_intent?: string }[],
    clearDrawer: boolean,
  ): Promise<boolean> => {
    if (!snapshot || (!batchDrafts.length && !selected.length)) return false;
    if (batchDrafts.some((d) => d.publish_state !== 'local_only' && d.publish_state !== 'local_draft')) {
      toasts.emit({ title: 'Needs connection', description: 'External publish is online-only (E_OFFLINE_ONE_WAY).', tone: 'warn', durationMs: 3500 });
      return false;
    }
    if (!outboxState) {
      if (submitting || !guardOnline()) return false;
      const gen = loadGen;
      submitting = true; submitError = null;
      const opId = clearDrawer ? (pendingSubmitOpId ??= makeClientOpId('rev')) : makeClientOpId('rev');
      flush();
      const wt = toasts.open('Submitting review\u2026');
      try {
        if (snapshot.mutable && snapshot.caps.local_snapshots) {
          await api.captureSnapshot(canonicalRef, 'pre-review', curSig()).catch(() => null);
        }
        if (gen !== loadGen || ctx.signal.aborted) { toasts.dismiss(wt); return false; }
        const resp = await api.submitReview({
          changeRef: canonicalRef, opId, drafts: batchDrafts, selected, grouping,
          mode: snapshot.mutable ? submitMode : 'follow_up',
          ...(route.task ? { reviewedTaskId: route.task } : {}),
        }, curSig());
        if (gen !== loadGen || ctx.signal.aborted) { toasts.dismiss(wt); return false; }
        if (clearDrawer) {
          drafts = []; selectedComments.clear(); pendingSubmitOpId = null;
          persistDrafts(); reviewDrawerOpen = false;
        }
        for (const t of resp.tasks) tasks.set(t.task_id, { id: t.task_id, status: 'todo', title: t.title });
        notice = resp.tasks.length ? `Created ${resp.tasks.map((t) => t.task_id).join(', ')}` : `Saved ${resp.created_comment_ids.length} comment(s)`;
        announce(notice, 'polite', doc);
        toasts.settle(wt, { title: notice, tone: 'ok', durationMs: 3500 });
        await loadReview(gen, curSig());
        return true;
      } catch (e) {
        const msg = await ops.fail(e, gen, wt, 'Dispatch failed');
        if (msg !== null) submitError = msg;
        return false;
      } finally {
        submitting = false; schedule();
      }
    }
    const g = loadGen, snap = snapshot, ref = canonicalRef;
    submitError = null;
    const opId = clearDrawer ? (pendingSubmitOpId ??= makeClientOpId('rev')) : makeClientOpId('rev');
    const prevDrafts = [...drafts];
    const prevSelected = new Map(selectedComments);
    if (clearDrawer) {
      drafts = []; selectedComments.clear(); pendingSubmitOpId = null;
      persistDrafts(); reviewDrawerOpen = false;
    }
    undoRestores.set(opId, () => {
      if (g !== loadGen) return;
      if (clearDrawer) {
        drafts = prevDrafts;
        selectedComments.clear();
        for (const [k, v] of prevSelected) selectedComments.set(k, v);
        persistDrafts();
      }
    });
    const wt = isOffline() ? null : toasts.open('Submitting review\u2026');
    const p = enqueueDiffSubmit(outboxState, {
      changeKey: snap.change_key,
      changeRef: ref,
      clientOpId: opId,
      drafts: batchDrafts,
      selected,
      grouping,
      mode: snap.mutable ? submitMode : 'follow_up',
      ...(route.task ? { reviewedTaskId: route.task } : {}),
      captureSnapshot: Boolean(snap.mutable && snap.caps.local_snapshots),
      authorName: viewerName(),
    });
    const total = batchDrafts.length + selected.length;
    say(`Queued ${total} review comment${total === 1 ? '' : 's'}`);
    syncRev(); flush();
    try {
      const entry = await p;
      if (!isLive(g)) { toasts.dismiss(wt); return false; }
      watchDiffOp(entry.clientOpId, {
        pending: 'Submitting review\u2026',
        done: `Saved ${total} comment${total === 1 ? '' : 's'}`,
        tone: 'ok',
        err: 'Dispatch failed',
        wt,
      });
      return true;
    } catch (e) {
      undoRestores.get(opId)?.();
      undoRestores.delete(opId);
      if (isLive(g)) {
        submitError = errMsg(e);
        toasts.settle(wt, { title: 'Dispatch failed', description: submitError, tone: 'danger', durationMs: 4500 });
        syncRev(); flush();
      } else toasts.dismiss(wt);
      return false;
    }
  };

  const jumpToHunk = (hid: string, line?: number, side?: DiffSide): void => {
    const f = tIdx.hunkToFile.get(hid);
    if (!f) return;
    activeHunkId = hid; activePath = f.path; expandedFiles.set(f.path, true);
    const sl = tIdx.hunkToSlice.get(hid);
    if (sl) { activeSliceId = sl.slice_id; expandedSlices.set(sl.slice_id, true); }
    void loadFile(f.path);
    api.cancelPrefetches();
    scheduleNextSlice();
    pendingFocus = line ? `file:${f.path}:${side === 'old' ? 'L' : 'R'}${line}` : `hunk:${hid}`;
    const order = activeTab() === 'tour' ? tIdx.tourOrderHunks : tIdx.filesOrderHunks;
    const i = order.indexOf(hid);
    if (i >= 0) announce(`Hunk ${i + 1} of ${order.length} in ${f.path}`, 'polite', doc);
    schedule();
  };

  const stepComment = (delta: -1 | 1, unresolvedOnly: boolean): void => {
    const st = computeCommentStep(thIdx, tIdx, activeCommentId, delta, unresolvedOnly);
    if (!st) return;
    activeCommentId = st.id;
    if (st.path) { activePath = st.path; expandedFiles.set(st.path, true); void loadFile(st.path); }
    if (st.hunkId) activeHunkId = st.hunkId;
    if (st.sliceId) { activeSliceId = st.sliceId; expandedSlices.set(st.sliceId, true); }
    pendingFocus = `comment:${st.id}`;
    announce(st.label, 'polite', doc); schedule();
  };

  const runCommentOp = ops.comment;

  const cb: DiffCallbacks = {
    onOpenChange: (ref, extra) => navigate({ change: ref, rev: '', base: '', section: '', focus: '', scope: '', ...(route.store ? { store: route.store } : {}), ...extra }),
    onPickerScope: (scope) => navigate({ scope }, true),
    onPickerInput: (val) => { pickerInput = val; },
    onRefreshPicker: (remote) => { void loadPicker(remote); },
    onRetry: () => { void loadSnapshot(); },
    onDismissNotice: () => { notice = null; schedule(); },
    onSelectTab: (tab) => { if (tab !== activeTab()) { route = { ...route, tab }; navigate({ tab }, true); loadVisibleFiles(); api.cancelPrefetches(); scheduleNextSlice(); schedule(); } },
    onPivot: (opts) => {
      const sel = activeSelection?.sel;
      const sameFile = !opts?.path || opts.path === activePath;
      const t = computePivotTarget({
        fromTab: activeTab(), tIdx, fileDiffs,
        activePath: opts?.path ?? activePath,
        activeHunkId: opts?.hunkId ?? (sameFile ? activeHunkId : ''),
        activeSliceId,
        side: opts?.side ?? (sameFile ? sel?.side : undefined),
        line: opts?.line ?? (sameFile ? sel?.start_line : undefined),
        endLine: opts?.line || !sameFile ? undefined : sel?.end_line,
      });
      if (t.path) { activePath = t.path; expandedFiles.set(t.path, true); void loadFile(t.path); }
      if (t.hunkId) activeHunkId = t.hunkId;
      if (t.section) { activeSliceId = t.section; expandedSlices.set(t.section, true); }
      pendingFocus = t.focus || null;
      route = { ...route, tab: t.tab, section: t.section, focus: t.focus };
      navigate({ tab: t.tab, section: t.section, focus: t.focus, rev: route.rev, base: route.base }, true);
      announce(`Switched to ${t.tab === 'tour' ? 'Tour' : 'Files'}`, 'polite', doc);
      loadVisibleFiles(); api.cancelPrefetches(); scheduleNextSlice(); schedule();
    },
    onSelectRev: (rev) => navigate({ rev }),
    onSelectBase: (base) => navigate({ base }),
    onSelectStack: (changeRef) => navigate({ change: changeRef, rev: '', base: '', section: '', focus: '' }),
    onSelectScope: (scope) => navigate({ scope: normalizeWorktreeScope(scope) }, true),
    onToggleMode: () => {
      if (viewportWidth < 1024) return;
      mode = mode === 'split' ? 'unified' : 'split'; modePref.value = mode;
      announce(`${mode} diff`, 'polite', doc); schedule();
    },
    onToggleWrap: () => { wrap = !wrap; wrapPref.value = wrap; announce(wrap ? 'Line wrap on' : 'Line wrap off', 'polite', doc); schedule(); },
    onToggleIgnoreWs: () => { ignoreWhitespace = !ignoreWhitespace; if (snapshot?.caps.ignore_whitespace) { fileDiffs.clear(); fileLoading.clear(); fileErrors.clear(); loadVisibleFiles(); api.cancelPrefetches(); scheduleNextSlice(); } schedule(); },
    onToggleBlame: () => {
      if (!snapshot?.caps.blame) return;
      showBlame = !showBlame;
      if (showBlame) for (const p of fileDiffs.keys()) void loadBlame(p);
      announce(showBlame ? 'Blame shown' : 'Blame hidden', 'polite', doc); schedule();
    },
    onToggleOutline: () => { if (viewportWidth >= 1120) outlineCollapsed = !outlineCollapsed; else outlineOpen = !outlineOpen; schedule(); },
    onSetOutlineOpen: (o) => { if (outlineOpen !== o) { outlineOpen = o; schedule(); } },
    onSetRosterOpen: (o) => { if (rosterOpen !== o) { rosterOpen = o; schedule(); } },
    onSetReviewDrawerOpen: (o) => { if (reviewDrawerOpen !== o) { reviewDrawerOpen = o; schedule(); } },
    onSyncReview: () => {
      if (!canonicalRef || syncingReview) return;
      if (isOffline()) {
        toasts.emit({ title: 'Needs connection', description: 'Remote review sync is online-only (E_OFFLINE_ONE_WAY).', tone: 'warn', durationMs: 3000 });
        return;
      }
      syncingReview = true;
      ops.syncReview(canonicalRef, () => { syncingReview = false; schedule(); });
    },
    onAcceptPendingTour: () => { if (pendingTour) { tour = pendingTour; pendingTour = null; loadVisibleFiles(); scheduleNextSlice(); schedule(); } },
    onFilterChange: (filter) => { route = { ...route, filter }; syncSearchState(); navigate({ filter: filter === 'all' ? '' : filter }, true); schedule(); },
    onQueryChange: (q) => { route = { ...route, q }; syncSearchState(); navigate({ q }, true); schedule(); },
    onAuthorFilter: (a) => { authorFilter = a; syncSearchState(); schedule(); },
    onToggleFlatTree: () => { flatTree = !flatTree; schedule(); },
    onToggleDir: (k) => { if (collapsedDirs.has(k)) collapsedDirs.delete(k); else collapsedDirs.add(k); schedule(); },
    onTreeScroll: (st) => { treeScrollTop = st; schedule(); },
    onSelectFile: (path) => {
      activePath = path; activeHunkId = tIdx.fileByPath.get(path)?.hunk_ids[0] ?? '';
      expandedFiles.set(path, true); outlineOpen = false; pendingFocus = `file:${path}`;
      void loadFile(path); api.cancelPrefetches(); schedule();
    },
    onToggleFileExpand: (path, next) => { expandedFiles.set(path, next); if (next) { fileErrors.delete(path); void loadFile(path); api.cancelPrefetches(); } schedule(); },
    onLoadMoreFile: (path) => { const c = fileDiffs.get(path)?.next_cursor; if (c) void loadFile(path, c); },
    onToggleFileReviewed: (path) => {
      const f = tIdx.fileByPath.get(path);
      if (!f) return;
      const fd = fileDiffs.get(path);
      void toggleReviewed(
        fileReviewedHashes(f, fd),
        path,
        !f.is_file_only && !fd ? async () => fileReviewedHashes(f, await loadFile(path)) : undefined,
      );
    },
    onSelectSlice: (sid) => {
      activeSliceId = sid; expandedSlices.set(sid, true);
      const sl = tIdx.sliceById.get(sid);
      if (sl?.hunk_refs[0]) { activeHunkId = sl.hunk_refs[0]; activePath = tIdx.hunkToFile.get(activeHunkId)?.path ?? activePath; }
      outlineOpen = false; loadVisibleFiles(sid); api.cancelPrefetches(); scheduleNextSlice(); flush();
      scrollToSliceCard(page, sid);
    },
    onToggleSliceExpand: (sid, next) => { expandedSlices.set(sid, next); if (next) { loadVisibleFiles(sid); api.cancelPrefetches(); scheduleNextSlice(); } schedule(); },
    onToggleSliceReviewed: (sid) => {
      const sl = tIdx.sliceById.get(sid);
      if (!sl) return;
      const missing = [...new Set(sl.hunk_refs.map((h) => tIdx.hunkToFile.get(h)?.path).filter((p): p is string => Boolean(p) && !fileDiffs.has(p!)))];
      void toggleReviewed(
        sliceReviewedHashes(sl, tIdx, fileDiffs),
        sl.title,
        missing.length ? async () => { await Promise.all(missing.map((p) => loadFile(p))); return sliceReviewedHashes(sl, tIdx, fileDiffs); } : undefined,
      );
    },
    onJumpHunk: jumpToHunk,
    onStepHunk: (delta) => {
      const order = activeTab() === 'tour' ? tIdx.tourOrderHunks : tIdx.filesOrderHunks;
      if (!order.length) return;
      const cur = order.indexOf(activeHunkId);
      jumpToHunk(order[cur < 0 ? 0 : Math.max(0, Math.min(order.length - 1, cur + delta))]!);
    },
    onStepUnit: (delta) => {
      if (activeTab() === 'tour' && tour?.slices.length) {
        const cur = tour.slices.findIndex((s) => s.slice_id === activeSliceId);
        cb.onSelectSlice(tour.slices[Math.max(0, Math.min(tour.slices.length - 1, (cur < 0 ? 0 : cur) + delta))]!.slice_id);
      } else if (snapshot?.files.length) {
        const cur = snapshot.files.findIndex((f) => f.path === activePath);
        cb.onSelectFile(snapshot.files[Math.max(0, Math.min(snapshot.files.length - 1, (cur < 0 ? 0 : cur) + delta))]!.path);
      }
    },
    onHunkFocus: (path, hid) => {
      const ns = tIdx.hunkToSlice.get(hid)?.slice_id ?? activeSliceId;
      if (path === activePath && hid === activeHunkId && ns === activeSliceId) return;
      activePath = path; activeHunkId = hid;
      if (ns !== activeSliceId) { activeSliceId = ns; scheduleNextSlice(); }
      schedule();
    },
    onLineSelect: (path, sel) => { activeSelection = sel ? { path, sel } : null; if (sel) { activePath = path; activeHunkId = sel.hunk_id; } },
    onContextExpand: (path, d: DiffViewContextExpandDetail) => {
      if (!snapshot?.caps.context) return;
      const gen = loadGen, sh = snapshot.rev.snapshot_hash;
      void api.getContext(canonicalRef, sh, path, d.side, d.start, d.end, curSig())
        .then((cl) => { if (gen !== loadGen || snapshot?.rev.snapshot_hash !== sh) return; const fd = fileDiffs.get(path); if (fd) { fileDiffs.set(path, mergeContextLines(fd, d, cl)); schedule(); } })
        .catch((e) => { if (!isAbort(e) && gen === loadGen) { notice = `Context load failed: ${errMsg(e)}`; schedule(); } });
    },
    onOpenInlineComment: (path, d: DiffViewCommentOpenDetail, sliceId) => {
      if (snapshot) openComposer(buildInlineAnchor(snapshot, path, d, fileDiffs.get(path), sliceId));
    },
    onOpenFileComment: (path) => { const f = tIdx.fileByPath.get(path); if (snapshot && f) openComposer(buildFileAnchor(snapshot, f)); },
    onOpenSliceComment: (sid) => { const s = tIdx.sliceById.get(sid); if (snapshot && tour && s) openComposer(buildSliceAnchor(snapshot, tour, s)); },
    onOpenChangeComment: () => { if (snapshot) openComposer(buildChangeAnchor(snapshot)); },
    onComposerPatch: (patch) => {
      if (!composer) return;
      const prev = composer; composer = { ...prev, ...patch };
      if (patch.kind !== undefined || patch.publish_state !== undefined || !prev.body.trim() !== !composer.body.trim()) schedule();
    },
    onComposerSave: (startNow) => {
      if (!composer || !composer.body.trim()) return;
      const draft: DiffDraft = {
        id: composer.editingDraftId ?? makeClientOpId('dr'), anchor: composer.anchor,
        body: composer.body.trim(), kind: composer.kind, publish_state: composer.publish_state,
      };
      if (startNow) {
        void submitBatch([draft], [], false).then((ok) => {
          if (!ok) return;
          if (composer?.editingDraftId) { drafts = drafts.filter((d) => d.id !== draft.id); persistDrafts(); }
          composer = null; multiHunkSpans = []; schedule();
        });
        return;
      }
      drafts = composer.editingDraftId ? drafts.map((d) => (d.id === draft.id ? draft : d)) : [...drafts, draft];
      pendingSubmitOpId = null; persistDrafts(); composer = null; multiHunkSpans = [];
      announce('Added draft to review', 'polite', doc); schedule(); composerOrigin?.focus();
    },
    onComposerCancel: () => { composer = null; schedule(); composerOrigin?.focus(); },
    onEditDraft: (id) => { const d = drafts.find((x) => x.id === id); if (d) { reviewDrawerOpen = false; openComposer(d.anchor, d); } },
    onRemoveDraft: (id) => { drafts = drafts.filter((d) => d.id !== id); pendingSubmitOpId = null; persistDrafts(); schedule(); },
    onToggleSelectComment: (cid) => { if (selectedComments.has(cid)) selectedComments.delete(cid); else selectedComments.set(cid, ''); pendingSubmitOpId = null; schedule(); },
    onCommentIntent: (cid, intent) => { if (selectedComments.has(cid)) { selectedComments.set(cid, intent); pendingSubmitOpId = null; } },
    onSelectAllUnresolved: () => { for (const th of thIdx.unresolved) if (!selectedComments.has(th.root.id)) selectedComments.set(th.root.id, ''); pendingSubmitOpId = null; schedule(); },
    onFixWithTask: (cid) => { const th = thIdx.byId.get(cid); if (th) void submitBatch([], [{ comment_id: cid, expected_version: th.root.version }], false); },
    onSetGrouping: (g) => { grouping = g; pendingSubmitOpId = null; schedule(); },
    onSetSubmitMode: (m) => { submitMode = m; pendingSubmitOpId = null; schedule(); },
    onSubmitReview: () => {
      const sel = [...selectedComments.entries()].flatMap(([cid, intent]) => {
        const th = thIdx.byId.get(cid);
        return th ? [{ comment_id: cid, expected_version: th.root.version, ...(intent.trim() ? { user_intent: intent.trim() } : {}) }] : [];
      });
      void submitBatch(drafts, sel, true);
    },
    onToggleReply: (cid) => { replyOpenId = cid && replyOpenId === cid ? null : cid; schedule(); },
    onReplyInput: (cid, text) => {
      const wasEmpty = !(replyDrafts.get(cid) ?? '').trim();
      replyDrafts.set(cid, text);
      if (wasEmpty !== !text.trim()) schedule();
    },
    onSubmitReply: (cid) => {
      const th = thIdx.byId.get(cid);
      const raw = replyDrafts.get(cid) ?? '';
      const body = raw.trim();
      if (!th || !body || busyComments.has(cid)) return;
      const g = loadGen, opId = makeClientOpId('rep');
      if (!outboxState) {
        if (!guardOnline()) return;
        const ov = revOv.beginReply(th.root, body, 'local_draft', opId);
        replyDrafts.delete(cid);
        if (replyOpenId === cid) replyOpenId = null;
        runCommentOp(cid, {
          pending: 'Saving reply\u2026',
          done: 'Reply saved',
          err: 'Reply failed',
          commit: (r) => ov.commit(r),
          rollback: () => { ov.rollback(); if (g === loadGen) { replyDrafts.set(cid, raw); replyOpenId = cid; } },
        }, () => api.replyComment(cid, body, 'local_draft', opId, curSig()));
        return;
      }
      replyDrafts.delete(cid);
      if (replyOpenId === cid) replyOpenId = null;
      undoRestores.set(opId, () => { if (g === loadGen) { replyDrafts.set(cid, raw); replyOpenId = cid; } });
      const wt = isOffline() ? null : toasts.open('Saving reply\u2026');
      const p = enqueueDiffReply(outboxState, {
        changeKey: snapshot?.change_key ?? th.root.change_key,
        changeRef: canonicalRef || th.root.change_ref,
        root: th.root,
        replyId: `dcmt-${opId}`,
        body,
        publishState: 'local_draft',
        authorName: viewerName(),
        clientOpId: opId,
      });
      syncRev(); flush();
      void p.then((e) => {
        if (isLive(g)) watchDiffOp(e.clientOpId, { pending: 'Saving reply\u2026', done: 'Reply saved', tone: 'ok', err: 'Reply failed', wt });
        else toasts.dismiss(wt);
      }).catch((e) => {
        undoRestores.get(opId)?.(); undoRestores.delete(opId);
        if (isLive(g)) {
          toasts.settle(wt, { title: 'Reply failed', description: errMsg(e), tone: 'danger', durationMs: 4000 });
          syncRev(); flush();
        } else toasts.dismiss(wt);
      });
    },
    onResolveComment: (cid, resolved) => {
      const th = thIdx.byId.get(cid);
      if (!th || busyComments.has(cid)) return;
      const done = resolved ? 'Thread resolved' : 'Thread reopened';
      if (!outboxState) {
        if (!guardOnline()) return;
        const ov = revOv.beginResolve(cid, resolved ? 'resolved' : 'open');
        announce(done, 'polite', doc);
        runCommentOp(cid, {
          pending: resolved ? 'Resolving thread\u2026' : 'Reopening thread\u2026',
          done,
          tone: resolved ? 'ok' : 'neutral',
          err: 'Update failed',
          commit: (r) => ov.commit(r),
          rollback: () => ov.rollback(),
        }, () => api.resolveComment(cid, resolved, th.root.version, makeClientOpId('res'), curSig()));
        return;
      }
      const g = loadGen;
      const pending = resolved ? 'Resolving thread\u2026' : 'Reopening thread\u2026';
      announce(done, 'polite', doc);
      const wt = isOffline() ? null : toasts.open(pending);
      const p = enqueueDiffResolve(outboxState, {
        changeKey: snapshot?.change_key ?? th.root.change_key,
        changeRef: canonicalRef || th.root.change_ref,
        commentId: cid,
        resolved,
        expectedVersion: th.root.version,
      });
      syncRev(); flush();
      void p.then((e) => {
        if (isLive(g)) watchDiffOp(e.clientOpId, {
          pending,
          done,
          tone: resolved ? 'ok' : 'neutral',
          err: 'Update failed',
          wt,
        });
        else toasts.dismiss(wt);
      }).catch((e) => {
        if (isLive(g)) {
          toasts.settle(wt, { title: 'Update failed', description: errMsg(e), tone: 'danger', durationMs: 4000 });
          syncRev(); flush();
        } else toasts.dismiss(wt);
      });
    },
    ...createDiffCommitCallbacks(outboxState, {
      toasts, isOffline, getBase: () => revOv.base(),
      onSyncFlush: () => { syncRev(); flush(); },
      onReload: () => { void loadReview(loadGen, curSig()); },
      onMarkCancelled: (id) => { cancelledOps.add(id); },
      onRunUndoRestore: (id) => { undoRestores.get(id)?.(); },
      onDropUndoRestore: (id) => { undoRestores.delete(id); },
      onRestoreReply: (cid, text) => { replyDrafts.set(cid, text); replyOpenId = cid; },
      onRestoreDrafts: (rs) => { drafts = [...drafts, ...rs]; persistDrafts(); reviewDrawerOpen = true; },
      mkDraftId: () => makeClientOpId('dr'),
    }),
    onViewDelta: (fromRev, toRev, cid) => navigate({ base: fromRev, rev: toRev, ...(cid ? { focus: `comment:${cid}` } : {}) }),
    onViewAtRev: (revId, cid) => navigate({ rev: revId, base: '', ...(cid ? { focus: `comment:${cid}` } : {}) }),
    onOpenTask: (taskId) => navigate({ view: 'tasks', task: taskId }),
    onOpenAgent: (handle) => navigate({ view: 'agents', agent: handle }),
    onImageMode: (path, m) => { imageModes.set(path, m); schedule(); },
    onImageStep: (path, step) => { imageSteps.set(path, Math.max(0, Math.min(10, step))); schedule(); },
    onImageToggleSide: (path) => { if (imageShowBefore.has(path)) imageShowBefore.delete(path); else imageShowBefore.add(path); schedule(); },
    onLoadBlobs: (path) => {
      if (!snapshot) return;
      const gen = loadGen;
      fileBlobs.set(path, { loading: true }); schedule();
      void api.fetchBlobPair(canonicalRef, snapshot.rev.snapshot_hash, path, tIdx.fileByPath.get(path), fileDiffs.get(path), curSig())
        .then((pair) => { if (gen === loadGen) fileBlobs.set(path, pair); })
        .catch((e) => { if (gen === loadGen && !isAbort(e)) fileBlobs.set(path, { error: errMsg(e) }); })
        .finally(() => { if (gen === loadGen) schedule(); });
    },
    onLoadMedia: (ref) => { void api.fetchBlob(ref, ctx.signal).then((u) => { mediaUrls.set(ref, u); schedule(); }).catch(() => {}); },
  };

  page.bind(cb, ctx.signal);
  bindSplitPref(page.getSplit(), splitPref, ctx.signal);
  bindStepperSwipe(page.getStepper(), page, ctx.signal, () => viewportWidth, (d) => cb.onStepUnit(d));
  const registerDiffCmd = typeof host?.registerCommand === 'function'
    ? (spec: CommandSpec, sig: AbortSignal) => { host.registerCommand!(spec, sig); }
    : typeof ctx.registerCommand === 'function'
      ? (spec: CommandSpec) => { ctx.registerCommand(spec); }
      : undefined;
  bindDiffKeys(doc, ctx.signal, cb, {
    isActive: isViewActive,
    hasSnapshot: () => Boolean(route.change && snapshot),
    onPickerStep: (d) => !route.change && stepListNav(page, '.df-picker-row', d),
    page,
    ...(host?.keyEngine?.handleKeyDown ? { forwardKeyDown: (ev: KeyboardEvent) => host.keyEngine!.handleKeyDown!(ev) } : {}),
    ...(registerDiffCmd ? { registerCommand: registerDiffCmd } : {}),
    onEscape: (opts) => {
      if (composer) { cb.onComposerCancel(); return true; }
      if (replyOpenId) { cb.onToggleReply(null); return true; }
      if (multiHunkSpans.length || activeSelection) { multiHunkSpans = []; activeSelection = null; schedule(); return true; }
      if (opts?.nonEmptyEditable) return false;
      if (opts?.fromShell) return Boolean(route.change) && clearDiffFilters(true);
      return !hasPageSearchHost(page) && clearDiffFilters(true);
    },
    stepComment,
    expandContext: () => { page.findDiffView(activeTab(), activePath, activeHunkId, activeSliceId)?.expandContext(); },
    toggleReviewed: () => {
      if (activeTab() === 'tour' && activeSliceId) cb.onToggleSliceReviewed(activeSliceId);
      else if (activePath) cb.onToggleFileReviewed(activePath);
    },
    focusFilter: () => {
      if (activeTab() !== 'files') { route = { ...route, tab: 'files' }; navigate({ tab: 'files' }, true); loadVisibleFiles(); }
      if (viewportWidth >= 1120) outlineCollapsed = false; else outlineOpen = true;
      flush(); page.getFilterInput()?.focus();
    },
    toggleMultiHunk: () => {
      if (!activePath || !activeHunkId) return;
      multiHunkSpans = toggleMultiHunkSpan(multiHunkSpans, activePath, activeHunkId, fileDiffs.get(activePath));
      schedule();
    },
    openComment: () => {
      if (!snapshot) return;
      const tab = activeTab();
      openActiveComment(snapshot, tab, tIdx, activePath, activeHunkId, activeSliceId, multiHunkSpans, activeSelection,
        page.findDiffView(tab, activePath, activeHunkId, activeSliceId), cb, (a) => openComposer(a));
    },
  });
  if (host?.keyEngine) {
    const ke = host.keyEngine;
    const syncDiffHints = (): void => {
      for (const [act, label, cmd] of [
        ['toggle-mode', 'Toggle split mode', 'diff.mode.toggle'],
        ['toggle-wrap', 'Toggle line wrap', 'diff.wrap.toggle'],
        ['toggle-blame', 'Toggle blame', 'diff.blame.toggle'],
      ] as const) {
        const btn = page.querySelector?.<HTMLElement>(`[data-action="${act}"]`);
        if (!btn) continue;
        const chord = ke.chordsFor(cmd)[0] ?? '';
        const next = chord ? `${label} (${ke.formatChord(chord)})` : label;
        if (btn.title !== next) btn.title = next;
      }
    };
    syncDiffHints();
    doc.addEventListener('imp-workbench-keymap', syncDiffHints, { signal: ctx.signal });
  }

  registerPageSearch(page, {
    id: 'diff.view',
    label: 'Search Diff',
    placeholder: 'Search files or changes\u2026',
    emptyText: 'No matches',
    version: searchVersion,
    filterActive: searchActive,
    getFilter: () => searchQuery.value,
    applyFilter: (q) => cb.onQueryChange(q),
    clearFilter: () => { clearDiffFilters(false); },
    getItems: () => route.change && snapshot
      ? snapshot.files.map((f) => ({
          id: f.path, label: f.path, category: 'Files', badge: f.status, icon: 'file',
          onSelect: () => cb.onSelectFile(f.path),
        }))
      : (picker?.page.items ?? []).map((it) => ({
          id: it.change_ref, label: it.title || it.change_ref, description: it.change_ref,
          category: 'Changes', badge: it.state, icon: 'code',
          onSelect: () => cb.onOpenChange(it.change_ref),
        })),
  }, ctx.signal);

  drv = attachDiffDrivable(page, ctx.signal, cb, () => ({
    label: snapshot?.title || 'Diff Mode', change: route.change, tab: activeTab(), mode, wrap, showBlame,
    activePath, activeHunkId, activeSliceId, draftCount: drafts.length,
    selectedCount: selectedComments.size, unresolvedCount, coverageVerified: tour?.coverage.verified ?? false,
  }));

  if (outboxState) {
    bindDiffOutboxLifecycle(outboxState, {
      signal: ctx.signal,
      hasChange: () => Boolean(snapshot || canonicalRef),
      getChangeKey: () => snapshot?.change_key ?? '',
      getChangeRef: () => canonicalRef,
      isOffline,
      getActiveIds: () => activeOutboxIds,
      isCommitted: (id) => committedOps.has(id),
      isCancelled: (id) => cancelledOps.has(id),
      onSyncRev: () => syncRev(),
      onSchedule: schedule,
      onReload: () => { void loadReview(loadGen, curSig()); },
      onCommitted: (ev) => {
        committedOps.add(ev.entry.clientOpId);
        undoRestores.delete(ev.entry.clientOpId);
        const k = ev.entry.action?.kind, d = ev.data;
        if (k === ACTION_DIFF_PROGRESS && d && Array.isArray(d['reviewed_hashes'])) {
          revOv.applyProgress(d as unknown as DiffProgressView); cacheCurrentReview();
        } else if (k === ACTION_DIFF_REPLY && d && d['reply'] && typeof d['reply'] === 'object') {
          revOv.upsertComment(d['reply'] as DiffCommentView); cacheCurrentReview();
        } else if (k === ACTION_DIFF_RESOLVE && d && d['comment'] && typeof d['comment'] === 'object') {
          revOv.upsertComment(d['comment'] as DiffCommentView); cacheCurrentReview();
        } else if (k === ACTION_DIFF_SUBMIT && d) {
          const spawned = Array.isArray(d['tasks']) ? (d['tasks'] as Array<{ task_id?: string; title?: string }>) : [];
          for (const t of spawned) if (typeof t?.task_id === 'string') tasks.set(t.task_id, { id: t.task_id, status: 'todo', ...(typeof t.title === 'string' ? { title: t.title } : {}) });
          if (spawned.length) { notice = `Created ${spawned.map((t) => t.task_id).filter(Boolean).join(', ')}`; say(notice); }
        }
      },
    });
  }

  const syncViewport = bindViewport(doc, win, ctx.signal, (nw, nkb) => {
    if (nw !== viewportWidth || nkb !== keyboardOpen) { viewportWidth = nw; keyboardOpen = nkb; schedule(); }
  });
  const reloadActive = (): void => { if (route.change) void loadSnapshot(); else void loadPicker(false); };
  const life = bindDiffLifecycle(ctx, doc, SSE_DEBOUNCE_MS, {
    getNav: env.getNav, isActive: isViewActive, hasSnapshot: () => Boolean(snapshot),
    getRoute: () => route, setRoute: (r) => { route = r; if (!r.change) authorFilter = ''; syncSearchState(); },
    syncScope: () => api.syncScope(), needsReload: () => needsReload,
    isAuthRequired: () => authRequired, setAuthRequired: (v) => { authRequired = v; },
    onAuthWipe: () => api.wipe('auth', true), onReload: reloadActive, onMarkReload: () => { needsReload = true; },
    onLeaveView: () => {
      api.cancelPrefetches();
      page.closeMorePop();
      if (outlineOpen || rosterOpen || reviewDrawerOpen) { outlineOpen = rosterOpen = reviewDrawerOpen = false; schedule(); }
    },
    onPicker: (pc, rel) => { if (pc) pendingPickerFocusRef = pc; if (rel) void loadPicker(false); else schedule(); },
    onSnapshot: () => { pendingPickerFocusRef = null; void loadSnapshot(); },
    onSameSnapshot: (prev, next) => {
      pendingPickerFocusRef = null;
      if (next.section && next.section !== prev.section) { activeSliceId = next.section; expandedSlices.set(next.section, true); loadVisibleFiles(); scheduleNextSlice(); }
      if (next.focus && next.focus !== prev.focus) pendingFocus = next.focus;
      if (next.tab !== prev.tab) { loadVisibleFiles(); scheduleNextSlice(); }
      if (next.section !== prev.section || next.focus !== prev.focus || next.tab !== prev.tab || next.filter !== prev.filter || next.q !== prev.q || next.task !== prev.task) schedule();
    },
    onOfflineChange: (off) => { if (off) api.cancelPrefetches(); schedule(); },
    onSse: () => { void loadReview(loadGen, curSig()); if (tour?.source === 'deterministic') void loadTour(loadGen, curSig(), true); },
    ...(host?.subscribeStoreDelta ? { subscribeStoreDelta: host.subscribeStoreDelta } : {}),
    getLinkedTaskIds: () => linkedTaskIds,
  });
  cancelSse = life.cancelSse;

  const onHostAbort = (): void => { if (!ctx.signal.aborted) handlePurge('dispose'); };
  host?.signal?.addEventListener('abort', onHostAbort, { once: true });

  ctx.signal.addEventListener('abort', () => {
    host?.signal?.removeEventListener('abort', onHostAbort);
    life.stop(); loadAc?.abort(); pickerAc?.abort();
    if (rafId !== null) win?.cancelAnimationFrame?.(rafId);
    loadDelay.reset(); pickerDelay.reset();
    clearSnapState(); clearReviewState(); tasks.clear(); picker = null; drafts = [];
    api.dispose(); page.remove();
  }, { once: true });

  syncViewport();
  if (authRequired) api.wipe('auth', true); else reloadActive();
}
