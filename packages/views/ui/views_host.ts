// packages/views/ui/views_host.ts — Universal runtime surface (imp.view@1, imp.doc@1,
// imp.frame@1, imp.markdown@1) and `views.host` detail widget (preview, configure, inspect).

import { type ImpCheckbox, defineCheckbox } from '@imp/components/checkbox';
import { type ImpErrorBoundary, defineErrorBoundary } from '@imp/components/error_boundary';
import type { ImpFilterBox } from '@imp/components/filter_box';
import type { ImpFrame } from '@imp/components/frame';
import type { ImpInput } from '@imp/components/input';
import { type ImpMarkdown, defineMarkdown } from '@imp/components/markdown';
import { isPlainEscape, recoverFilterFocus, registerPageSearch } from '@imp/components/omnibox_search';
import { attachStickySections } from '@imp/components/section';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import type { ImpTabs, TabItem } from '@imp/components/tabs';
import { type ImpTextarea, defineTextarea } from '@imp/components/textarea';
import { mintClientOpId } from '@imp/core/dispatch';
import { defaultUndoStack } from '@imp/core/doors';
import { hasOpenOverlay, isEditableElement } from '@imp/core/focus';
import { resolveViewportTier } from '@imp/core/layout';
import { type UiState, isProtoKey, mountDocument } from '@imp/core/mount';
import { effect, signal } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { type ViewsHub, acquireViewsHub } from './views_api.js';
import {
  addDashboardInstance,
  buildPageConfigForm,
  buildPagePromotionButtons,
  buildPageViewCard,
  openForkClassDialog,
  openMoveInstanceDialog,
  restoreInstance,
  softCloseInstance,
} from './views_dialogs.js';
import {
  applyDocPatches,
  applyOfflineCompleteness,
  bindDocSelection,
  buildRpcRefreshPatches,
  closePopover,
  collectCustomDisplayPaths,
  createDocDispatcher,
  createViewsActionRunner,
  el,
  enableDocStickySections,
  ensureDocumentComponents,
  ensureViewsComponents,
  hasSnapshotFormSources,
  mkBadge,
  mkButton,
  mkCallout,
  mkCheckbox,
  mkInput,
  mkLabeled,
  mkPopover,
  mkSelect,
  mkStateCard,
  mkTextarea,
  normalizeDocCustomSnapshots,
  queueViewsOp,
  setAttr,
  setBoolAttr,
  setText,
  shouldPreserveDom,
  syncChildren,
  syncCommitBadge,
  syncDocContent,
  syncPromotedPageHost,
  syncSelect,
  watchCompact,
  wrapInstanceUiState,
} from './views_dom.js';
import {
  bindTriggerPresence,
  buildMigrationBanner,
  buildStagedWideningBanner,
  createLinkingControls,
  renderInspectPane,
} from './views_inspector.js';
import {
  DEFAULT_WORKBENCH_ID,
  ERR_OFFLINE_ONE_WAY,
  ERR_TAINT_BLOCKED,
  applyInstanceParamsToDoc,
  buildOpenPageIntent,
  checkViewSourcesLimit,
  classifyDetachedSnapshot,
  collectDocFilterSelectDefaults,
  describeNavBadge,
  describeNavPinOverride,
  describeOriginBadge,
  effectiveInstanceVersion,
  formatErrorMessage,
  formatParamValue,
  formatPlacementSummary,
  hasRpcViewSources,
  hasSnapshotViewSources,
  isAbortError,
  isClassEditable,
  isClassForkable,
  isClassInstantiable,
  isClassTainted,
  isDeclarativeParadigm,
  isLiveInstance,
  isModuleClass,
  isPageBackedClass,
  isPendingInstance,
  isProjectedPageInstance,
  isPromotedInstanceStale,
  pageDefaultsStorageKey,
  parseJsonObject,
  parseParamInput,
  readPromotedPageSlug,
  renderCacheKey,
  resolveEffectiveManifest,
  resolveEffectiveSelection,
  resolveLinkedInstanceState,
  resolveTierPlacement,
} from './views_model.js';
import type {
  FrameProtocol,
  JsonObject,
  JsonValue,
  MountMode,
  UiDocument,
  UpgradePolicy,
  ViewClassGetResp,
  ViewClassRecord,
  ViewInstanceRecord,
  ViewParadigm,
  ViewParamDef,
  ViewsHostTab,
  ViewsWidgetHost,
} from './views_types.js';

const HOST_INLINE_PX = 480;
const UPGRADE_OPTS: readonly SelectOption[] = [
  { value: 'follow_latest', label: 'Follow latest LKG' },
  { value: 'pin_version', label: 'Pin version' },
];

export interface ViewSurfaceTarget {
  readonly cls?: ViewClassRecord;
  readonly instance?: ViewInstanceRecord;
  readonly offline: boolean;
  readonly mode?: MountMode;
}

export interface ViewSurfaceHandle {
  readonly el: HTMLElement;
  update(target: ViewSurfaceTarget, opts?: { readonly force?: boolean }): void;
  hasActiveFilter(): boolean;
  clearFilters(): boolean;
  dispose(): void;
}

export { syncDocContent };

/** Creates a reusable, LKG-preserving runtime surface for any View Class or View Instance. */
export function createViewSurface(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly state: UiState;
  readonly host?: ViewsWidgetHost;
  readonly scopeId: string;
  readonly compact?: boolean;
  readonly stickyDocs?: boolean;
  readonly onRevert?: (cls: ViewClassRecord, targetVersion: number) => void;
  readonly onEscape?: () => boolean | void;
  readonly onFilterChange?: () => void;
}): ViewSurfaceHandle {
  const { doc, hub, state, host } = opts;
  ensureViewsComponents();
  defineErrorBoundary();
  defineMarkdown();
  const root = el(doc, 'div', opts.compact ? 'vw-surface vw-surface-compact' : 'vw-surface');
  root.dataset['part'] = 'view-surface';

  const faultBar = el(doc, 'div', 'vw-fault-bar');
  faultBar.hidden = true;
  const boundary = doc.createElement('imp-error-boundary') as ImpErrorBoundary;
  boundary.scope = opts.scopeId;
  boundary.fallbackTitle = 'View failed to render';
  const stage = el(doc, 'div', 'vw-surface-stage');
  boundary.appendChild(stage);
  root.append(faultBar, boundary);

  let disposed = false;
  let lastTarget: ViewSurfaceTarget | null = null;
  let mountedSig = '';
  let pendingSig = '';
  let mountedKind: ViewParadigm | 'none' = 'none';
  let liveBox: HTMLElement | null = null;
  let liveAc: AbortController | null = null;
  let liveFilterDefs = new Map<string, string>();
  const filterActive = signal(false);
  const readFilterSelects = (): Array<readonly [ImpSelect, string]> => {
    if (!liveBox || !liveFilterDefs.size) return [];
    const out: Array<readonly [ImpSelect, string]> = [];
    for (const s of liveBox.querySelectorAll<ImpSelect>('imp-select[data-node-id]')) {
      const id = s.getAttribute('data-node-id');
      if (id && liveFilterDefs.has(id) && !s.disabled) out.push([s, liveFilterDefs.get(id)!]);
    }
    return out;
  };
  const readFilterBoxes = (): ImpFilterBox[] =>
    liveBox ? [...liveBox.querySelectorAll<ImpFilterBox>('imp-filter-box')].filter((b) => !b.disabled) : [];
  const hasActiveFilter = (): boolean => {
    if (!liveBox || liveBox.inert) return false;
    for (const b of readFilterBoxes()) if (b.active || b.value.length > 0) return true;
    for (const [s, def] of readFilterSelects()) if ((s.value ?? '') !== def) return true;
    return false;
  };
  const syncFilterActive = (): void => {
    const next = hasActiveFilter();
    if (filterActive.peek() === next) return;
    filterActive.value = next;
    opts.onFilterChange?.();
  };
  const clearFilterSelects = (): boolean => {
    let changed = false;
    for (const [s, def] of readFilterSelects()) {
      if ((s.value ?? '') === def) continue;
      s.value = def;
      s.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { value: def } }));
      changed = true;
    }
    return changed;
  };
  const clearFilters = (): boolean => {
    if (!liveBox || liveBox.inert) return false;
    let changed = false;
    for (const b of readFilterBoxes()) if ((b.active || b.value.length > 0) && b.clear('escape')) changed = true;
    if (clearFilterSelects()) changed = true;
    if (changed) syncFilterActive();
    return changed;
  };
  let runAc: AbortController | null = null;
  let runGen = 0;
  let presenceInstId = '';
  let stopPresence: (() => void) | null = null;

  const syncPresence = (target: ViewSurfaceTarget): void => {
    const rec = target.instance;
    const cls = target.cls?.class;
    const clsOk = Boolean(cls && !isClassTainted(cls) && cls.lifecycle !== 'trashed' && cls.lifecycle !== 'deleted');
    const nextId = rec && clsOk && !isPendingInstance(rec) && !isProjectedPageInstance(rec, target.cls) && !target.offline && !rec.instance.detached_snapshot && isLiveInstance(rec)
      ? rec.instance.id
      : '';
    if (nextId === presenceInstId) return;
    stopPresence?.();
    stopPresence = null;
    presenceInstId = nextId;
    if (nextId) stopPresence = bindTriggerPresence(hub, nextId, opts.scopeId);
  };

  const clearFault = (): void => {
    faultBar.hidden = true;
    syncChildren(faultBar, []);
    if (liveBox) liveBox.inert = false;
  };

  const commitBox = (box: HTMLElement, ac: AbortController, kind: ViewParadigm, sig: string, offline: boolean, filterDefs?: Map<string, string>): void => {
    liveAc?.abort();
    liveAc = ac;
    liveBox = box;
    liveFilterDefs = filterDefs ?? new Map();
    mountedKind = kind;
    mountedSig = sig;
    const off = offline || hub.isOffline();
    const isDoc = kind === 'imp.view@1' || kind === 'imp.doc@1';
    root.dataset['paradigm'] = kind;
    root.dataset['state'] = 'live';
    root.dataset['offline'] = off ? 'true' : 'false';
    clearFault();
    if (isDoc) syncDocContent(box);
    syncChildren(stage, [box]);
    applyOfflineCompleteness(box, off);
    if (isDoc) {
      const hasFb = Boolean(box.querySelector('imp-filter-box'));
      if (hasFb || liveFilterDefs.size > 0) {
        box.addEventListener('imp-input', syncFilterActive, { signal: ac.signal });
        box.addEventListener('imp-change', syncFilterActive, { signal: ac.signal });
        box.addEventListener('imp-clear', (ev) => {
          if ((ev as CustomEvent<{ reason?: string }>).detail?.reason === 'escape') clearFilterSelects();
          syncFilterActive();
        }, { signal: ac.signal });
        box.addEventListener('imp-close', (ev) => {
          if ((ev.target as Element | null)?.tagName === 'IMP-FILTER-BOX' && readFilterSelects().some(([s, def]) => (s.value ?? '') !== def)) ev.preventDefault();
        }, { signal: ac.signal });
        if (liveFilterDefs.size > 0) {
          registerPageSearch(box, {
            id: `views.surface:${opts.scopeId}`,
            filterActive,
            getFilter: () => readFilterBoxes().map((b) => b.value.trim()).filter(Boolean).join(' '),
            clearFilter: () => { clearFilters(); },
            getItems: () => [],
          }, ac.signal);
        }
      }
    }
    syncFilterActive();
    if (typeof MutationObserver === 'function' && isDoc) {
      const mo = new MutationObserver(() => {
        if (liveBox !== box) return;
        syncDocContent(box);
        enableDocStickySections(box);
        if (lastTarget?.offline || hub.isOffline()) applyOfflineCompleteness(box, true);
      });
      mo.observe(box, { childList: true, subtree: true, attributes: true, attributeFilter: ['completeness', 'markdown', 'text', 'label', 'badge', 'empty-label', 'hidden'] });
      ac.signal.addEventListener('abort', () => mo.disconnect(), { once: true });
    }
    if (isDoc) enableDocStickySections(box);
  };

  const retryBtn = (): HTMLElement => mkButton(doc, 'Retry', { action: 'retry-surface', onAction: () => { if (lastTarget) update(lastTarget, { force: true }); } });
  const showOfflineCard = (title: string, desc: string, sig: string): void => {
    liveAc?.abort(); liveAc = null; liveBox = null; liveFilterDefs = new Map(); mountedKind = 'none';
    syncFilterActive();
    mountedSig = `offline:${sig}`; root.dataset['state'] = 'offline'; root.dataset['offline'] = 'true';
    clearFault(); syncChildren(stage, [mkStateCard(doc, 'offline', title, desc, [retryBtn()])]);
  };
  const showFault = (title: string, message: string, cls: ViewClassRecord | undefined, sig: string): void => {
    mountedSig = `err:${sig}`; root.dataset['state'] = liveBox ? 'lkg-fault' : 'error';
    const rv = cls?.class.prev_version;
    const actions: HTMLElement[] = [
      retryBtn(),
      ...(cls && rv !== undefined && opts.onRevert ? [mkButton(doc, `Revert to v${rv}`, { action: 'revert-lkg', onAction: () => opts.onRevert?.(cls, rv) })] : []),
    ];
    if (liveBox) {
      liveBox.inert = true;
      const c = mkCallout(doc, 'danger', `${title} (LKG)`, message), s = el(doc, 'div', 'vw-row-actions');
      s.dataset['slot'] = 'actions'; s.append(...actions); c.appendChild(s);
      syncChildren(faultBar, [c]); faultBar.hidden = false;
      return;
    }
    clearFault(); syncChildren(stage, [mkStateCard(doc, 'error', title, message, actions)]);
  };

  boundary.onRetry = () => { if (lastTarget) update(lastTarget, { force: true }); };

  const resolveEffectiveInputs = (target: ViewSurfaceTarget) => {
    const rec = target.instance;
    if (!rec) return { paramValues: undefined, filterState: undefined, linkedFrom: [] as readonly string[], activeSelection: [] as readonly { readonly id: string }[] };
    return resolveLinkedInstanceState(rec, hub.snapshot.peek().instances);
  };

  const mountDoc = async (
    rawDoc: UiDocument,
    kind: 'imp.view@1' | 'imp.doc@1',
    target: ViewSurfaceTarget,
    tainted: boolean,
    readOnly: boolean,
    mode: MountMode,
    sig: string,
    gen: number,
    rpcMeta?: { readonly ver: number; readonly sha: string; readonly baseParams: JsonObject; readonly useParams: boolean },
  ): Promise<void> => {
    const inst = target.instance?.instance;
    const effInputs = resolveEffectiveInputs(target);
    const baseDoc = applyInstanceParamsToDoc(rawDoc, rpcMeta ? rpcMeta.baseParams : effInputs.paramValues, rpcMeta ? undefined : effInputs.filterState);
    const displayPaths = collectCustomDisplayPaths(baseDoc);
    const prepared = normalizeDocCustomSnapshots(baseDoc, displayPaths);
    await ensureDocumentComponents(prepared);
    if (disposed || gen !== runGen) return;
    const box = el(doc, 'div', 'vw-doc-mount');
    if (opts.stickyDocs && !opts.compact && mode !== 'inline' && inst?.surface !== 'inline' && inst?.surface !== 'glance') {
      box.dataset['vwStickyDocs'] = 'true';
    }
    const ac = new AbortController();
    const cls = target.cls?.class;
    const manifest = resolveEffectiveManifest(
      cls?.granted_manifest ?? (prepared.capabilities as { capabilities: readonly string[]; reads?: readonly string[]; writes?: readonly string[]; tainted?: boolean } | undefined),
      { tainted, firstParty: cls?.trust === 'first-party', readOnly },
    );
    const scopePrefix = inst ? `block:${inst.id}` : `view:${cls?.id ?? opts.scopeId}`;
    const wrapped = wrapInstanceUiState(host?.state ?? state, scopePrefix, hub.isOffline, displayPaths);
    const cmdTitles = new Map((prepared.commands ?? []).map((c) => [c.id, c.title]));
    const { dispatcher, toasts } = createDocDispatcher(doc, hub.isOffline, ac.signal, host?.frameBridge?.dispatcher, cmdTitles);
    let curDoc = prepared;
    let refreshRpc: (() => void) | null = null;
    const res = mountDocument(box, prepared, {
      state: wrapped,
      manifest,
      scopeId: `${opts.scopeId}:${scopePrefix}`,
      mode,
      signal: ac.signal,
      dispatcher,
      callAction: async (req) => {
        const label = cmdTitles.get(req.commandId) ?? req.commandId;
        const wt = toasts.open(`Running ${label}\u2026`);
        try {
          const out = await hub.api.callWidgetAction(req, {
            ...(cls?.id && { classId: cls.id }),
            tainted: tainted || readOnly,
            confirmed: req.door === 'one-way',
          });
          if (!ac.signal.aborted) {
            toasts.settle(wt, { tone: 'ok', message: `${label} completed` });
            if (req.door !== 'read') refreshRpc?.();
          } else toasts.dismiss(wt);
          return out;
        } catch (e) {
          if (ac.signal.aborted || isAbortError(e)) toasts.dismiss(wt);
          else toasts.settle(wt, { tone: 'danger', message: formatErrorMessage(e), durationMs: 5000 });
          throw e;
        }
      },
      open: (intent) => {
        if (host?.navigate && typeof intent['view'] === 'string') host.navigate(intent);
      },
    });
    if (!res.ok) {
      ac.abort();
      const msg = res.diagnostics.map((d) => `${d.code}${d.nodeId ? ` (${d.nodeId})` : ''}: ${d.message}`).join('; ');
      showFault('Declarative view rejected', msg || 'E_MOUNT_FAILED', target.cls, sig);
      return;
    }
    bindDocSelection(box, res.applyPatch, () => curDoc.form, ac.signal);
    if (prepared.form && '_presents' in prepared.form) {
      const syncStale = (): void => {
        const tuples: [string, string, number, number][] = [];
        for (const r of box.querySelectorAll<HTMLElement>('[data-overlay-stale="true"]')) {
          const d = r.dataset;
          tuples.push([d['overlayViewId'] ?? '', d['overlayRef'] ?? '', Number(d['overlaySourceRev'] ?? 0), Number(d['canonicalRev'] ?? 0)]);
          if (r.querySelector('[data-part="overlay-stale"]')) continue;
          const b = el(doc, 'button', 'vw-overlay-stale');
          b.type = 'button'; b.dataset['part'] = 'overlay-stale'; b.setAttribute('aria-pressed', 'false');
          b.textContent = 'Stale summary · Show original';
          const ot = r.getAttribute('title'), os = r.getAttribute('subtitle'), ct = d['canonicalTitle'], cs = d['canonicalSummary'];
          b.addEventListener('click', (ev) => {
            ev.stopPropagation();
            const raw = b.getAttribute('aria-pressed') !== 'true';
            b.setAttribute('aria-pressed', String(raw));
            b.textContent = raw ? 'Showing original · Show summary' : 'Stale summary · Show original';
            if (ct !== undefined) r.setAttribute('title', raw ? ct : (ot ?? ct));
            if (cs !== undefined) r.setAttribute('subtitle', raw ? cs : (os ?? cs));
          }, { signal: ac.signal });
          r.appendChild(b);
        }
        if (tuples.length) box.dataset['staleOverlays'] = JSON.stringify(tuples);
        else delete box.dataset['staleOverlays'];
      };
      syncStale();
      if (typeof MutationObserver === 'function') {
        const mo = new MutationObserver(syncStale);
        mo.observe(box, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-overlay-stale'] });
        ac.signal.addEventListener('abort', () => mo.disconnect(), { once: true });
      }
    }
    if (rpcMeta && cls && kind === 'imp.view@1' && (hasSnapshotViewSources(cls.spec) || hasSnapshotFormSources(prepared))) {
      const liveParams: Record<string, JsonValue> = { ...rpcMeta.baseParams };
      let useParams = rpcMeta.useParams;
      let rTimer: ReturnType<typeof setTimeout> | undefined;
      let rAc: AbortController | null = null;
      ac.signal.addEventListener('abort', () => { clearTimeout(rTimer); rAc?.abort(); }, { once: true });
      const doRefresh = (): void => {
        if (disposed || ac.signal.aborted || hub.isOffline()) return;
        rAc?.abort();
        const cur = (rAc = new AbortController());
        const ps = useParams && Object.keys(liveParams).length ? JSON.stringify(liveParams) : undefined;
        const rk = renderCacheKey({ classId: cls.id, version: rpcMeta.ver, sha256: rpcMeta.sha, mode, ...(ps && { params: ps }) });
        void hub.fetchRender({ class_id: cls.id, version: rpcMeta.ver, mode, ...(ps && { params: ps }) }, rk, cur.signal, { force: true }).then((nr) => {
          if (disposed || ac.signal.aborted || cur.signal.aborted || !nr.ui_document) return;
          const nextDoc = normalizeDocCustomSnapshots(nr.ui_document, displayPaths);
          const patches = buildRpcRefreshPatches(nextDoc, curDoc);
          curDoc = nextDoc;
          applyDocPatches(box, res.applyPatch, patches);
        }).catch(() => { /* keep live LKG snapshot on transient filter fetch error */ });
      };
      refreshRpc = doRefresh;
      if (hasRpcViewSources(cls.spec)) {
        const onParam = (ev: Event): void => {
          const ctrl = (ev.target as Element | null)?.closest<HTMLElement>('[data-param]');
          const pk = ctrl?.getAttribute('data-param');
          if (!ctrl || !pk || isProtoKey(pk) || !box.contains(ctrl)) return;
          const dv = (ev as CustomEvent<{ value?: unknown }>).detail?.value;
          const val = ev.type === 'imp-clear' ? '' : String(dv ?? (ctrl as HTMLElement & { value?: string }).value ?? '');
          if (liveParams[pk] === val) return;
          liveParams[pk] = val;
          useParams = true;
          clearTimeout(rTimer);
          rTimer = setTimeout(doRefresh, ctrl.tagName === 'IMP-FILTER-BOX' ? 140 : 0);
        };
        box.addEventListener('imp-change', onParam, { signal: ac.signal });
        box.addEventListener('imp-clear', onParam, { signal: ac.signal });
      }
    }
    commitBox(box, ac, kind, sig, target.offline, collectDocFilterSelectDefaults(rawDoc));
  };

  const mountMarkdown = (content: string, emptyLabel: string, sig: string, offline: boolean): void => {
    const box = el(doc, 'div', 'vw-md-mount');
    const ac = new AbortController();
    if (!content.trim()) {
      box.appendChild(mkStateCard(doc, 'empty', 'No content', emptyLabel));
    } else {
      const md = doc.createElement('imp-markdown') as ImpMarkdown;
      md.src = content;
      box.appendChild(md);
    }
    commitBox(box, ac, 'imp.markdown@1', sig, offline);
  };

  const mountFrame = async (
    p: { readonly title: string; readonly protocol: FrameProtocol; readonly srcModule?: string; readonly srcHtml?: string; readonly srcUrl?: string; readonly readOnly?: boolean },
    target: ViewSurfaceTarget, sig: string, gen: number,
  ): Promise<void> => {
    await import('@imp/components/frame');
    if (disposed || gen !== runGen) return;
    if (hub.isOffline()) {
      if (mountedKind === 'imp.frame@1' && liveBox) root.dataset['offline'] = 'true';
      else showOfflineCard('Frame unavailable offline', 'Reconnect to load frame.', sig);
      return;
    }
    const cls = target.cls?.class, box = el(doc, 'div', 'vw-frame-mount'), ac = new AbortController();
    const f = Object.assign(doc.createElement('imp-frame') as ImpFrame, {
      title: p.title, protocol: p.protocol, maxHeight: opts.compact ? 320 : 'fill' as const,
      capabilities: resolveEffectiveManifest(cls?.granted_manifest, { tainted: false, firstParty: cls?.trust === 'first-party', ...(p.readOnly && { readOnly: true }) }),
      ...(host?.frameBridge && { hostBridge: host.frameBridge }),
    });
    setAttr(f, 'src-module', p.srcModule); setAttr(f, 'src-html', p.srcHtml); setAttr(f, 'src-url', p.srcUrl);
    f.addEventListener('imp-frame-chord', (ev) => {
      if ((ev as CustomEvent<{ chord?: string }>).detail?.chord === 'Escape' && opts.onEscape?.()) ev.preventDefault();
    }, { signal: ac.signal });
    box.appendChild(f); commitBox(box, ac, 'imp.frame@1', sig, false);
  };

  const update = (target: ViewSurfaceTarget, uopts?: { readonly force?: boolean }): void => {
    if (disposed) return;
    lastTarget = target;
    syncPresence(target);
    const mode: MountMode = target.mode ?? 'widget';
    const inst = target.instance;
    const cls = target.cls;
    const snap = inst?.instance.detached_snapshot;
    const ver = inst ? effectiveInstanceVersion(inst, cls) : (cls?.class.lkg_version ?? cls?.class.class_version ?? 1);
    const pageSaved = !snap && cls && isModuleClass(cls.class)
      ? state.local<JsonObject>('persisted', pageDefaultsStorageKey(cls.class.id), {}).peek()
      : null;
    const showPageCard = Boolean(pageSaved && cls && !isDeclarativeParadigm(cls.class.paradigm));
    const effInputs = resolveEffectiveInputs(target);
    setAttr(root, 'data-linked-from', effInputs.linkedFrom.length ? effInputs.linkedFrom.join(',') : null);
    setAttr(root, 'data-active-selection', effInputs.activeSelection.length ? effInputs.activeSelection.map((s) => s.id).join(',') : null);
    setAttr(root, 'data-effective-version', String(ver));
    const paramsSig = inst || pageSaved
      ? JSON.stringify([effInputs.paramValues, effInputs.filterState, pageSaved])
      : '';
    const sig = snap
      ? `snap:${inst!.instance.id}:${snap.source_class_version}:${snap.captured_at_ms}:${mode}`
      : `${cls?.class.id ?? 'none'}:${ver}:${cls?.class.spec_sha256 ?? ''}:${cls?.class.tainted ? 1 : 0}:${inst?.instance.id ?? ''}:${paramsSig}:${mode}`;

    root.dataset['offline'] = target.offline ? 'true' : 'false';
    const runKey = `${target.offline ? 'off' : 'on'}:${sig}`;
    if (!uopts?.force && (mountedSig === sig || pendingSig === runKey)) {
      if (liveBox) applyOfflineCompleteness(liveBox, target.offline);
      return;
    }
    if (!uopts?.force && target.offline && mountedSig === `offline:${sig}`) return;

    runAc?.abort();
    const rac = (runAc = new AbortController());
    const gen = ++runGen;
    pendingSig = runKey;

    const showLoading = (): void => {
      if (liveBox) return;
      root.dataset['state'] = 'loading';
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('lines', opts.compact ? '3' : '5');
      sk.setAttribute('delay', '120');
      syncChildren(stage, [sk]);
    };

      const run = async (): Promise<void> => {
      if (showPageCard && pageSaved && cls) {
        commitBox(buildPageViewCard(doc, cls.class, { ...inst?.instance.param_values, ...pageSaved }, host?.navigate ? (i) => host.navigate?.(i) : undefined), new AbortController(), cls.class.paradigm, sig, target.offline);
        return;
      }
      if (snap && inst) {
        const k = classifyDetachedSnapshot(snap);
        if (k.paradigm === 'imp.frame@1') {
          const b = el(doc, 'div', 'vw-doc-mount'); b.appendChild(mkStateCard(doc, 'empty', snap.badge, 'Frame stripped on view deletion.'));
          commitBox(b, new AbortController(), 'imp.frame@1', sig, target.offline); return;
        }
        if (k.paradigm === 'imp.doc@1') { await mountDoc(k.doc, 'imp.doc@1', target, true, true, mode, sig, gen); return; }
        if (k.paradigm === 'imp.markdown@1' && k.content !== undefined) { mountMarkdown(k.content, k.emptyLabel ?? 'Empty.', sig, target.offline); return; }
        const key = renderCacheKey({ instanceId: inst.instance.id, version: snap.source_class_version, mode });
        if (!hub.getCachedRender(key)) {
          if (target.offline) { showOfflineCard('Snapshot offline', 'Reconnect to compile snapshot.', sig); return; }
          showLoading();
        }
        const res = await hub.fetchRender({ instance_id: inst.instance.id, mode }, key, rac.signal, uopts);
        if (disposed || gen !== runGen) return;
        if (res.ui_document) await mountDoc(res.ui_document, 'imp.view@1', target, true, true, mode, sig, gen);
        else if (res.markdown !== undefined) mountMarkdown(res.markdown, res.empty_label ?? 'Empty.', sig, target.offline);
        else showFault('Snapshot unavailable', 'Unsupported snapshot.', undefined, sig);
        return;
      }
      if (!cls) { showFault('View missing', 'View not found.', undefined, sig); return; }
      const c = cls.class, tainted = isClassTainted(c), cur = ver === c.class_version, isFrame = c.paradigm === 'imp.frame@1';
      const srcChk = cur ? checkViewSourcesLimit(c.paradigm, c.spec) : { ok: true as const, count: 0 };
      if (!srcChk.ok) { showFault('Source limit exceeded', srcChk.message, cls, sig); return; }
      if (isFrame && cur && tainted) { showFault('Frame blocked', `${ERR_TAINT_BLOCKED}: tainted frame forbidden.`, cls, sig); return; }
      if (c.paradigm === 'imp.markdown@1' && cur && typeof c.spec['content'] === 'string') {
        mountMarkdown(c.spec['content'], typeof c.spec['empty_label'] === 'string' ? c.spec['empty_label'] : 'No content.', sig, target.offline);
        return;
      }
      const baseParams: JsonObject = { ...effInputs.paramValues, ...effInputs.filterState, ...pageSaved };
      const useParams = c.paradigm === 'imp.view@1' && cur && hasSnapshotViewSources(c.spec);
      const paramsJson = useParams && Object.keys(baseParams).length ? JSON.stringify(baseParams) : undefined;
      const sha = cur ? c.spec_sha256 : '';
      const key = renderCacheKey({ classId: c.id, version: ver, sha256: sha, mode, ...(paramsJson && { params: paramsJson }) });
      if ((isFrame && cur && target.offline) || (!hub.getCachedRender(key) && target.offline)) {
        if (c.paradigm === 'imp.doc@1' && cur) { await mountDoc(c.spec as unknown as UiDocument, 'imp.doc@1', target, tainted, false, mode, sig, gen); return; }
        showOfflineCard(isFrame ? 'Frame unavailable offline' : 'View unavailable offline', 'Reconnect to load this view.', sig);
        return;
      }
      if (!hub.getCachedRender(key)) showLoading();
      const res = await hub.fetchRender({ class_id: c.id, version: ver, mode, ...(paramsJson && { params: paramsJson }) }, key, rac.signal, uopts);
      if (disposed || gen !== runGen) return;
      if (res.paradigm === 'imp.frame@1') {
        if (tainted) { showFault('Frame blocked', `${ERR_TAINT_BLOCKED}: tainted frame forbidden.`, cls, sig); return; }
        await mountFrame({
          title: res.title || c.title, protocol: res.protocol === 'mcp-apps' ? 'mcp-apps' : 'imp',
          ...(res.src_module !== undefined && { srcModule: res.src_module }),
          ...(res.src_html !== undefined && { srcHtml: res.src_html }),
          ...(res.src_url !== undefined && { srcUrl: res.src_url }),
          ...(res.tainted && { readOnly: true }),
        }, target, sig, gen);
      } else if (res.paradigm === 'imp.markdown@1') {
        mountMarkdown(res.markdown ?? '', res.empty_label ?? 'No content.', sig, target.offline);
      } else if (res.ui_document && (res.paradigm === 'imp.view@1' || res.paradigm === 'imp.doc@1')) {
        await mountDoc(res.ui_document, res.paradigm, target, tainted || res.tainted, Boolean(res.frozen), mode, sig, gen, { ver, sha, baseParams, useParams });
      } else showFault('Render failed', 'Empty view payload.', cls, sig);
    };

    void run().catch((err) => {
      if (disposed || gen !== runGen || isAbortError(err)) return;
      if (hub.isOffline() && !liveBox) {
        showOfflineCard('View unavailable offline', 'Reconnect to load this view.', sig);
        return;
      }
      showFault('Unable to load view', formatErrorMessage(err), cls, sig);
    }).finally(() => {
      if (gen === runGen) pendingSig = '';
    });
  };

  return {
    el: root,
    update,
    hasActiveFilter,
    clearFilters,
    dispose() {
      disposed = true;
      stopPresence?.();
      stopPresence = null;
      runAc?.abort();
      liveAc?.abort();
      root.remove();
    },
  };
}

export { restoreInstance, softCloseInstance };

export function mountViewsHost(root: HTMLElement, ctx: WidgetContext, host?: ViewsWidgetHost): void {
  ensureViewsComponents();
  if (typeof customElements !== 'undefined') { defineCheckbox(); defineTextarea(); }
  const doc = root.ownerDocument;
  const hub = acquireViewsHub(doc, ctx.state, host, ctx.signal);
  const navigate = (next: Record<string, unknown>, replace = false): void => {
    if (host?.navigate) host.navigate(next, { replace });
    else void ctx.dispatch('workbench.navigate', replace ? { ...next, replace: true } : next);
  };

  const page = el(doc, 'section', 'vw-root vw-host');
  page.dataset['widget'] = 'views.host';
  page.setAttribute('aria-label', 'View detail');

  const header = el(doc, 'header', 'vw-header');
  const titleEl = el(doc, 'h2', 'vw-title', 'View');
  const hostCommitBadge = mkBadge(doc, '');
  hostCommitBadge.dataset['part'] = 'commit-badge';
  hostCommitBadge.hidden = true;
  const badgesEl = el(doc, 'div', 'vw-badges vw-host-badges');
  badgesEl.hidden = true;
  const headActions = el(doc, 'div', 'vw-row-actions');
  const moreBtn = mkButton(doc, '', {
    variant: 'ghost', icon: 'more-horizontal', ariaLabel: 'More actions', action: 'host-more', part: 'host-more-btn', onAction: () => {},
  });
  moreBtn.hidden = true;
  const morePop = mkPopover(doc, 'host-more-popover', 'View actions', moreBtn);
  morePop.addEventListener('imp-action', () => closePopover(morePop), { signal: ctx.signal });
  headActions.appendChild(moreBtn);
  header.append(titleEl, hostCommitBadge, headActions, morePop);

  const banners = el(doc, 'div', 'vw-banners');
  banners.hidden = true;
  const tabs = doc.createElement('imp-tabs') as ImpTabs;
  tabs.className = 'vw-tabs';
  tabs.setAttribute('variant', 'line');
  tabs.dataset['part'] = 'host-tabs';

  const mkPane = (part?: string): HTMLDivElement => { const d = el(doc, 'div', 'vw-pane'); if (part) d.dataset['part'] = part; return d; };
  const scroller = el(doc, 'div', 'vw-scroll');
  const previewPane = mkPane('host-preview'), configPane = mkPane('host-configure'), inspectPane = mkPane('host-inspect'), emptyPane = mkPane();
  scroller.append(badgesEl, banners, emptyPane, previewPane, configPane, inspectPane);
  page.append(header, tabs, scroller);
  syncChildren(root, [page]);
  const sticky = attachStickySections(scroller, { signal: ctx.signal });

  let headLead: HTMLElement[] = [], headPromo: HTMLElement[] = [], headTail: HTMLElement[] = [], hostCompact = false;
  const applyHeadActions = (): void => {
    const fold = hostCompact && headPromo.length > 0;
    moreBtn.hidden = !fold;
    if (fold) {
      syncChildren(morePop, headPromo);
      syncChildren(headActions, [...headLead, moreBtn, ...headTail]);
    } else {
      closePopover(morePop);
      syncChildren(morePop, []);
      syncChildren(headActions, [...headLead, ...headPromo, moreBtn, ...headTail]);
    }
  };
  hostCompact = watchCompact(page, HOST_INLINE_PX, ctx.signal, (c) => { hostCompact = c; applyHeadActions(); })();

  const isPageSlot = ctx.paneId === 'slot:views.page';
  const readSlug = (p: JsonObject): string => (isPageSlot ? readPromotedPageSlug(p) : '');
  const readId = (p: JsonObject): string => (typeof p['view_id'] === 'string' ? p['view_id'].trim() : '');
  const readSec = (p: JsonObject): ViewsHostTab => (p['section'] === 'configure' || p['section'] === 'inspect' ? p['section'] : 'preview');
  const readWb = (p: JsonObject): string => (typeof p['workbench'] === 'string' && p['workbench'].trim() ? p['workbench'].trim() : DEFAULT_WORKBENCH_ID);
  const p0 = ctx.params.peek();
  let pageSlug = readSlug(p0), viewId = readId(p0), activeTab: ViewsHostTab = readSec(p0);
  let configSig = '', inspectSig = '', closingSlug = '', detailCache: ViewClassGetResp | null = null, detailKey = '', detailAc: AbortController | null = null;

  const refreshPages = async (): Promise<void> => { await host?.refreshPages?.().catch(() => {}); };
  const closeDetail = (): void => navigate({ view: 'views', view_id: null, section: null }, Boolean(pageSlug));
  const closeStalePage = (offline: boolean): void => {
    const slug = pageSlug;
    if (!slug || closingSlug === slug) return;
    closingSlug = slug;
    const done = (): void => { if (!ctx.signal.aborted && pageSlug === slug && closingSlug === slug) closeDetail(); };
    if (offline) done();
    else void refreshPages().finally(done);
  };
  const runner = createViewsActionRunner(doc, ctx.signal, { isOffline: hub.isOffline, onConflict: () => { void hub.refresh({ force: true }); } });
  const doRevert = async (cls: ViewClassRecord, v: number): Promise<void> => {
    await runner.run(`revert:${cls.class.id}`, `Reverting ${cls.class.slug}\u2026`, async () => {
      const r = await hub.api.revertClass({ class_id: cls.class.id, target_version: v, expected_version: cls.node_version, summary: `Revert to v${v}` }, ctx.signal);
      hub.upsertClass(r.record); detailKey = ''; void hub.refresh({ force: true });
      return { value: r, toast: { tone: 'ok', message: `Reverted ${cls.class.slug} to v${r.reverted_to_version}` } };
    });
  };

  const hasBlockingEsc = (): boolean => hasOpenOverlay(doc) || Boolean(doc.querySelector?.(
    'imp-select[open],imp-omnibox[open],imp-omnibox[data-page-search],imp-omnibox [data-part="input"][aria-expanded="true"]',
  ));
  const surface = createViewSurface({
    doc, hub, state: ctx.state, ...(host && { host }), scopeId: ctx.paneId, stickyDocs: true,
    onRevert: (c, v) => { void doRevert(c, v); },
    onEscape: () => {
      if (hasBlockingEsc()) return false;
      if (activeTab === 'preview' && surface.clearFilters()) return true;
      if (!pageSlug && viewId) { closeDetail(); return true; }
      return false;
    },
  });
  const auxSlot = el(doc, 'div', 'vw-stack');
  auxSlot.dataset['part'] = 'page-aux-preview';
  auxSlot.hidden = true;
  let auxKey = '', auxAc: AbortController | null = null;
  const clearAux = (): void => {
    auxAc?.abort(); auxAc = null; auxKey = '';
    auxSlot.hidden = true;
    syncChildren(auxSlot, []);
  };
  const syncAux = (cls: ViewClassRecord | undefined): void => {
    const pg = !pageSlug && host?.mountAuxView && !root.closest('[data-imp-aux-host]') ? cls?.class.page : undefined;
    const list = pg?.aux_views ?? [];
    const pick = list.find((a) => a.contexts.includes('glance')) ?? list.find((a) => a.contexts.includes('inline'));
    if (!pg || !pick || !host?.mountAuxView) { if (auxKey) clearAux(); return; }
    const auxCtx = pick.contexts.includes('glance') ? 'glance' : 'inline';
    const nextKey = `${pg.page_id}:${auxCtx}:${pick.id}:${pick.paradigm}`;
    if (nextKey === auxKey) return;
    clearAux();
    auxKey = nextKey;
    auxSlot.hidden = false;
    auxAc = new AbortController();
    host.mountAuxView(auxSlot, pg.page_id, auxCtx, { signal: auxAc.signal });
  };
  previewPane.append(surface.el, auxSlot);
  tabs.addEventListener('imp-change', (ev) => {
    const val = (ev as CustomEvent<{ value?: string }>).detail?.value;
    if (val === 'preview' || val === 'configure' || val === 'inspect') {
      activeTab = val; navigate({ view: pageSlug || 'views', view_id: viewId || null, section: val === 'preview' ? null : val }, true); render();
    }
  }, { signal: ctx.signal });
  page.addEventListener('keydown', (ev) => {
    if (!isPlainEscape(ev) || hasBlockingEsc()) return;
    const t = (ev.target instanceof Element ? ev.target : null) ?? doc.activeElement;
    const inFb = Boolean(t?.closest?.('imp-filter-box'));
    if (isEditableElement(t) && !inFb) return;
    if (activeTab === 'preview' && surface.hasActiveFilter()) {
      const prev = doc.activeElement;
      if (surface.clearFilters()) { ev.preventDefault(); ev.stopPropagation(); recoverFilterFocus(doc, prev, page); return; }
    }
    if (inFb) return;
    if (!pageSlug && viewId) { ev.preventDefault(); closeDetail(); }
  }, { signal: ctx.signal });

  const openPageView = (cls: ViewClassRecord, inst?: ViewInstanceRecord, extra?: JsonObject): void => {
    const saved = ctx.state.local<JsonObject>('persisted', pageDefaultsStorageKey(cls.class.id), {}).peek();
    const intent = buildOpenPageIntent(cls.class, { ...(inst?.instance.param_values ?? {}), ...saved, ...(extra ?? {}) });
    if (intent) navigate(intent);
  };

  const renderPageConfig = (cls: ViewClassRecord, inst?: ViewInstanceRecord): void => {
    const c = cls.class;
    const savedSig = ctx.state.local<JsonObject>('persisted', pageDefaultsStorageKey(c.id), {});
    const saved = savedSig.peek();
    const sig = `page:${c.id}|${cls.node_version}|${JSON.stringify(saved)}`;
    if (sig === configSig || (configSig.startsWith(`page:${c.id}|`) && shouldPreserveDom(configPane))) return;
    configSig = sig;
    syncChildren(configPane, [buildPageConfigForm({
      doc, cls: c, saved, toasts: runner.toasts,
      ...(inst ? { baseParams: inst.instance.param_values } : {}),
      onCommit: (next, open) => {
        savedSig.value = next;
        configSig = '';
        if (open) openPageView(cls, inst, next);
        else render();
      },
    })]);
  };

  const renderConfig = (inst: ViewInstanceRecord, cls: ViewClassRecord | undefined): void => {
    if (cls && isPageBackedClass(cls.class)) { renderPageConfig(cls, inst); return; }
    const sig = `${inst.instance.id}|${inst.node_version}|${cls?.node_version ?? 0}`;
    if (sig === configSig) return;
    if (configSig.startsWith(`${inst.instance.id}|`) && shouldPreserveDom(configPane)) return;
    configSig = sig;

    const i = inst.instance;
    const schema: Readonly<Record<string, ViewParamDef>> = cls?.class.params_schema ?? {};
    const form = el(doc, 'div', 'vw-stack');
    const titleInp = mkInput(doc, { label: 'Title override', part: 'inst-title', value: i.title_override ?? '', placeholder: cls?.class.title ?? i.class_id });
    let policy: UpgradePolicy = i.upgrade_policy;
    const pinInp = mkInput(doc, { label: 'Pinned version', part: 'inst-pinned-version', type: 'number', value: String(i.pinned_class_version ?? cls?.class.lkg_version ?? 1), disabled: policy !== 'pin_version' });
    const polSel = mkSelect(doc, 'Upgrade policy', 'inst-upgrade-policy', (v) => { policy = v as UpgradePolicy; setBoolAttr(pinInp, 'disabled', policy !== 'pin_version'); });
    syncSelect(polSel, UPGRADE_OPTS, policy);
    const polRow = el(doc, 'div', 'vw-form-grid');
    polRow.append(mkLabeled(doc, 'Upgrade policy', polSel), mkLabeled(doc, 'Pinned version', pinInp));
    form.append(mkLabeled(doc, 'Title override', titleInp), polRow);
    const readers = new Map<string, () => string | boolean>(), paramEntries = Object.entries(schema);
    if (paramEntries.length) {
      const pSec = el(doc, 'section', 'vw-stack');
      pSec.dataset['impStickySection'] = '1';
      const pHead = el(doc, 'h3', 'vw-subhead imp-section-sticky-head', 'Parameters');
      pHead.dataset['impStickyHead'] = '1';
      pHead.dataset['impStickyCollapsed'] = 'false';
      pSec.appendChild(pHead);
      for (const [name, def] of paramEntries) {
        const cur = i.param_values[name], lbl = def.label || name;
        if (def.type === 'boolean') {
          const cb: ImpCheckbox = mkCheckbox(doc, lbl, `param-${name}`, Boolean(cur ?? def.default));
          readers.set(name, () => cb.checked); pSec.appendChild(cb);
        } else if (def.enum?.length && def.type !== 'string_list') {
          let val = formatParamValue(def, cur);
          const sel: ImpSelect = mkSelect(doc, lbl, `param-${name}`, (v) => { val = v; });
          syncSelect(sel, def.enum.map((e) => ({ value: String(e), label: String(e) })), val);
          readers.set(name, () => val); pSec.appendChild(mkLabeled(doc, lbl, sel, def.description));
        } else {
          const inp: ImpInput = mkInput(doc, { label: lbl, part: `param-${name}`, type: def.type === 'number' ? 'number' : 'text', value: formatParamValue(def, cur) });
          readers.set(name, () => inp.value); pSec.appendChild(mkLabeled(doc, lbl, inp, def.description));
        }
      }
      form.appendChild(pSec);
    }
    const filterTa: ImpTextarea = mkTextarea(doc, { label: 'Filter state JSON', part: 'inst-filters', rows: 3, value: JSON.stringify(i.filter_state ?? {}, null, 2) });
    const linking = createLinkingControls({ doc, hub, runner, signal: ctx.signal, inst, offline: hub.isOffline() });
    const tier = resolveViewportTier(doc.defaultView?.innerWidth ?? 1280);
    const placeRow = el(doc, 'div', 'vw-inline-bar');
    placeRow.append(
      el(doc, 'span', 'vw-muted vw-mono', formatPlacementSummary(i, tier, resolveTierPlacement(i.placement, tier))),
      mkButton(doc, 'Move / Resize\u2026', {
        action: 'host-move-instance',
        onAction: () => openMoveInstanceDialog({
          doc, hub, signal: ctx.signal, instance: inst, title: i.title_override || cls?.class.title || i.id,
          tier: resolveViewportTier(doc.defaultView?.innerWidth ?? 1280),
          onMoved: ({ instance: mi }) => {
            if (i.surface !== 'page' && mi.surface !== 'page') return;
            if (pageSlug && mi.surface !== 'page') { navigate({ view: 'views', tab: 'dashboard', view_id: mi.id }, true); void refreshPages(); }
            else void refreshPages().then(() => {
              const ns = mi.placement.page_slug;
              if (ns && host?.nav && (i.placement.page_nav ?? 'none') !== (mi.placement.page_nav ?? 'none')) {
                host.nav.setPinned(ns, (mi.placement.page_nav ?? 'none') !== 'none', { silent: true });
              }
              if (pageSlug && ns && ns !== pageSlug) navigate({ view: ns }, true);
            });
          },
        }),
      }),
    );
    form.append(mkLabeled(doc, 'Filter state (JSON)', filterTa), linking.el, placeRow);

    const errEl = el(doc, 'p', 'vw-err');
    errEl.setAttribute('role', 'alert'); errEl.dataset['part'] = 'config-error'; errEl.hidden = true;
    const fail = (msg: string): void => { setText(errEl, msg); errEl.hidden = false; };
    const saveBtn = mkButton(doc, 'Save changes', {
      variant: 'primary', action: 'save-instance',
      onAction: async () => {
        errEl.hidden = true;
        const nextParams: Record<string, JsonValue> = {};
        for (const [name, def] of paramEntries) {
          const p = parseParamInput(name, def, readers.get(name)!());
          if (!p.ok) { fail(p.error); return; }
          if (p.value !== undefined) nextParams[name] = p.value;
        }
        const fP = parseJsonObject('Filter state', filterTa.value, true);
        if (!fP.ok) { fail(fP.error); return; }
        const lP = linking.read();
        if (!lP.ok) { fail(lP.error); return; }
        const t = titleInp.value.trim(), pin = policy === 'pin_version' ? Math.max(1, Math.trunc(Number(pinInp.value) || 1)) : undefined;
        const req = {
          instance_id: i.id, expected_version: inst.node_version, upgrade_policy: policy, filter_state: fP.value,
          ...(t ? { title_override: t } : (i.title_override ? { clear_title_override: true } : {})),
          ...(pin !== undefined && { pinned_class_version: pin }),
          ...(paramEntries.length ? { param_values: nextParams } : {}),
          ...(lP.follows !== undefined && { follows_selection_of: lP.follows }),
          ...(lP.clearFollows && { clear_follows_selection: true }),
          ...(lP.bindings !== undefined && { link_bindings: lP.bindings }),
        };
        if (hub.outbox) {
          let undoFn: (() => Promise<void>) | undefined;
          const op = await queueViewsOp({
            doc, hub, signal: ctx.signal, pending: 'Saving settings\u2026', toasts: runner.toasts,
            enqueue: () => hub.enqueueUpdate(req, `Update ${i.title_override || cls?.class.title || i.id}`),
            done: (enq) => {
              undoFn = async () => {
                if (await hub.cancelPendingOp(enq.clientOpId, false)) { configSig = ''; render(); return; }
                const rid = hub.resolveInstanceId(i.id);
                const cur = hub.snapshot.peek().instances.find((x) => x.instance.id === rid || x.instance.id === i.id) ?? inst;
                await queueViewsOp({
                  doc, hub, signal: ctx.signal, pending: 'Restoring settings\u2026', toasts: runner.toasts,
                  enqueue: () => hub.enqueueUpdate({
                    instance_id: cur.instance.id, expected_version: cur.node_version, upgrade_policy: i.upgrade_policy,
                    ...(i.title_override ? { title_override: i.title_override } : { clear_title_override: true }),
                    ...(i.pinned_class_version !== undefined && { pinned_class_version: i.pinned_class_version }),
                    param_values: i.param_values, filter_state: i.filter_state,
                  }, 'Restore settings'),
                  done: () => ({ tone: 'neutral', message: 'Restored settings' }),
                });
                configSig = '';
              };
              return { tone: 'ok', message: 'Saved settings', undo: undoFn, undoLabel: 'Undo' };
            },
            onConflict: (m) => fail(m),
            onFailed: (m) => fail(m),
          });
          if (op) {
            configSig = '';
            if (undoFn) defaultUndoStack.push({ id: mintClientOpId(), commandId: 'views.instance.update', label: 'Update instance', timestamp: Date.now(), source: 'pointer', undo: undoFn });
          }
          return;
        }
        setBoolAttr(saveBtn, 'loading', true); setBoolAttr(saveBtn, 'disabled', true);
        try {
          await runner.run(`save:${i.id}`, 'Saving settings\u2026', async () => {
            const u = await hub.api.updateInstance(req, ctx.signal);
            configSig = ''; hub.upsertInstance(u);
            const undo = async (): Promise<void> => {
              await runner.run(`undo:${i.id}`, 'Restoring settings\u2026', async () => {
                const b = await hub.api.updateInstance({
                  instance_id: i.id, expected_version: u.node_version, upgrade_policy: i.upgrade_policy,
                  ...(i.title_override ? { title_override: i.title_override } : { clear_title_override: true }),
                  ...(i.pinned_class_version !== undefined && { pinned_class_version: i.pinned_class_version }),
                  param_values: i.param_values, filter_state: i.filter_state,
                }, ctx.signal);
                configSig = ''; hub.upsertInstance(b);
                return { value: b, toast: { tone: 'neutral', message: 'Restored settings' } };
              });
            };
            defaultUndoStack.push({ id: mintClientOpId(), commandId: 'views.instance.update', label: 'Update instance', timestamp: Date.now(), source: 'pointer', undo });
            return { value: u, toast: { tone: 'ok', message: 'Saved settings', undo, undoLabel: 'Undo' } };
          }, (err) => { if (!isAbortError(err)) fail(formatErrorMessage(err)); });
        } finally { setBoolAttr(saveBtn, 'loading', false); setBoolAttr(saveBtn, 'disabled', false); }
      },
    });
    const actRow = el(doc, 'div', 'vw-row-actions');
    actRow.append(saveBtn, mkButton(doc, 'Reset', { variant: 'ghost', action: 'reset-instance-form', onAction: () => { configSig = ''; renderConfig(inst, cls); } }));
    form.append(errEl, actRow);
    syncChildren(configPane, [form]);
  };

  const ensureDetail = (cls: ViewClassRecord): void => {
    const key = `${cls.class.id}|${cls.owner}|${cls.node_version}`;
    if (detailKey === key) return;
    detailKey = key;
    detailCache = hub.getCachedDetail(cls.class.id) ?? null;
    detailAc?.abort();
    const dac = (detailAc = new AbortController());
    void hub.fetchDetail(cls.class.id, dac.signal, { force: true }).then((res) => {
      if (dac.signal.aborted || ctx.signal.aborted) return;
      detailCache = res;
      render();
    }).catch(() => { /* keep cached or inline metadata */ });
  };

  const renderInspect = (cls: ViewClassRecord, inst: ViewInstanceRecord | undefined, offline: boolean): void => {
    ensureDetail(cls);
    const c = cls.class;
    const det = detailCache?.record.class.id === c.id ? detailCache : null;
    const sig = `${c.id}|${cls.owner}|${cls.node_version}|${inst?.instance.id ?? ''}|${inst?.node_version ?? 0}|${det?.revisions?.length ?? -1}|${det?.mirror_state ?? ''}|${det?.staged_diff?.staged_version ?? ''}|${offline ? 1 : 0}`;
    if (sig === inspectSig) return;
    if (inspectSig.startsWith(`${c.id}|`) && shouldPreserveDom(inspectPane)) return;
    inspectSig = sig;
    renderInspectPane({
      doc, pane: inspectPane, hub, runner, signal: ctx.signal, cls, ...(inst ? { inst } : {}),
      detail: det, offline, pageSlug, navigate, refreshPages, closeDetail, doRevert,
      onResetDetail: () => { detailKey = ''; inspectSig = ''; headSig = ''; },
    });
  };

  let headSig = '';
  const render = (): void => {
    syncPromotedPageHost(doc, page, ctx.paneId, pageSlug);
    const snap = hub.snapshot.peek(), canQ = Boolean(hub.outbox);
    const settled = snap.hydrated && !snap.loading && (!snap.fromCache || snap.offline);
    const effViewId = viewId ? (hub.resolveInstanceId?.(viewId) ?? viewId) : '';
    const sel = resolveEffectiveSelection(pageSlug, effViewId, snap.classes, snap.instances);
    if (sel.kind === 'none' || sel.kind === 'missing') {
      if (pageSlug && sel.kind === 'missing' && settled) {
        closeStalePage(snap.offline);
        return;
      }
      header.hidden = sel.kind === 'none';
      syncCommitBadge(hostCommitBadge, null);
      badgesEl.hidden = true;
      banners.hidden = true;
      tabs.hidden = true;
      previewPane.hidden = true;
      clearAux();
      configPane.hidden = true;
      inspectPane.hidden = true;
      emptyPane.hidden = false;
      headLead = []; headPromo = [];
      if (sel.kind === 'missing') {
        setText(titleEl, 'View not found'); setAttr(titleEl, 'title', null); syncChildren(badgesEl, []);
        headTail = [mkButton(doc, '', { variant: 'ghost', icon: 'x', ariaLabel: 'Close view', action: 'close-detail', onAction: closeDetail })];
        syncChildren(emptyPane, [snap.loading && !snap.hydrated ? doc.createElement('imp-skeleton') : mkStateCard(doc, snap.offline && !snap.hydrated ? 'offline' : 'empty', 'View unavailable', `Not found: '${sel.id}'.`)]);
      } else {
        headTail = [];
        syncChildren(emptyPane, [mkStateCard(doc, 'empty', 'Select a view', 'Pick a view to preview, configure, or inspect.')]);
      }
      applyHeadActions();
      headSig = '';
      return;
    }

    const inst = sel.kind === 'instance' ? sel.instance : undefined;
    const cls = sel.cls;
    const detached = inst?.instance.detached_snapshot;
    const label = inst?.instance.title_override || cls?.class.title || inst?.instance.id || 'View';
    if (pageSlug && settled && inst && isPromotedInstanceStale(inst, cls)) {
      closeStalePage(snap.offline);
      return;
    }
    closingSlug = '';
    header.hidden = false;
    emptyPane.hidden = true;
    tabs.hidden = false;

    if (page.closest('[hidden], [data-pane-inactive="true"]')) closePopover(morePop);
    const navHost = host?.nav;
    const pslug = inst && !isProjectedPageInstance(inst, cls) && inst.instance.surface === 'page' ? inst.instance.placement.page_slug : undefined;
    const projPageId = cls && isPageBackedClass(cls.class) && cls.class.lifecycle === 'active' ? (cls.class.page?.page_id.trim() ?? '') : '';
    const navTargetId = pslug || projPageId;
    const navPinned = navTargetId
      ? (navHost ? navHost.pinned.peek().includes(navTargetId) : (pslug ? (inst!.instance.placement.page_nav ?? 'none') !== 'none' : cls?.class.page?.nav !== 'none'))
      : false;
    const navCanUnpin = navHost ? navHost.canUnpin.peek() : true;
    const commitB = (inst ? hub.commitBadgeFor?.(inst.instance.id) : null) ?? (cls ? hub.classCommitBadge?.(cls.class.id) : null) ?? null;
    syncCommitBadge(hostCommitBadge, commitB);
    setAttr(header, 'data-commit-state', commitB?.state ?? null);
    const nextHeadSig = `${inst?.instance.id ?? ''}|${inst?.node_version ?? 0}|${inst?.instance.upgrade_policy ?? ''}|${inst?.instance.pinned_class_version ?? ''}|${cls?.class.id ?? ''}|${cls?.owner ?? ''}|${cls?.node_version ?? 0}|${detailCache?.staged_diff?.staged_version ?? ''}|${activeTab === 'inspect' ? 1 : 0}|${snap.offline ? 1 : 0}|${pageSlug ? 1 : 0}|${navTargetId}:${+navPinned}:${+navCanUnpin}|${commitB ? `${commitB.state}:${commitB.label}` : ''}`;
    if (nextHeadSig !== headSig) {
      headSig = nextHeadSig;
      setText(titleEl, label);
      setAttr(titleEl, 'title', label);
      if (!pageSlug) root.dispatchEvent(new CustomEvent('imp-workbench-detail', { bubbles: true, detail: { view: 'views', keys: [viewId], segments: [{ label }] } }));
      const bs: HTMLElement[] = [];
      if (cls) {
        const c = cls.class, ob = describeOriginBadge(c.origin), nb = describeNavBadge(c.page?.nav), ver = inst ? effectiveInstanceVersion(inst, cls) : c.lkg_version;
        const navOv = c.page && navHost ? describeNavPinOverride(c.page.nav, navPinned) : null;
        bs.push(mkBadge(doc, ob.label, ob.tone), mkBadge(doc, c.paradigm, 'neutral', 'outline'));
        if (nb) bs.push(mkBadge(doc, nb.label, nb.tone));
        if (navOv) bs.push(mkBadge(doc, navOv, navOv === 'Pinned' ? 'accent' : 'neutral', 'outline'));
        if (!c.page) bs.push(mkBadge(doc, `v${ver}`));
        if (isClassTainted(c)) bs.push(mkBadge(doc, 'tainted', 'warn'));
        if (c.federated_store_badge) bs.push(mkBadge(doc, 'federated', 'info'));
        if (inst?.instance.upgrade_policy === 'pin_version' && ver < c.lkg_version) bs.push(mkBadge(doc, `v${c.lkg_version} available`, 'info'));
      }
      if (pslug) bs.push(mkBadge(doc, `${pslug}${navPinned ? ' · nav' : ''}`, 'info'));
      if (detached) bs.push(mkBadge(doc, detached.badge, 'warn'));
      badgesEl.hidden = !bs.length;
      syncChildren(badgesEl, bs);

      headLead = []; headPromo = []; headTail = [];
      const mkForkBtn = (src: ViewClassRecord): HTMLElement => mkButton(doc, '', {
        icon: 'copy', ariaLabel: `Fork ${src.class.title}`, action: 'host-fork-class', disabled: snap.offline,
        onAction: () => openForkClassDialog({
          doc, hub, signal: ctx.signal, source: src,
          onForked: (rec) => navigate({ view: 'views', view_id: rec.class.id }),
        }),
      });
      if (cls && isPageBackedClass(cls.class) && cls.class.lifecycle === 'active') {
        headLead.push(mkButton(doc, '', { variant: 'primary', icon: 'arrow-right', ariaLabel: `Open ${cls.class.title} view`, action: 'open-view', onAction: () => openPageView(cls, inst) }));
        if (isClassForkable(cls.class)) headLead.push(mkForkBtn(cls));
        if (navHost && projPageId) {
          const locked = navPinned && !navCanUnpin;
          const pinBtn = mkButton(doc, navPinned ? 'Unpin nav' : 'Pin to nav', {
            variant: 'ghost', action: 'host-toggle-page-nav', disabled: locked,
            ...(locked ? { title: 'Keep at least one view pinned' } : {}),
            onAction: () => { navHost.setPinned(projPageId, !navPinned); },
          });
          pinBtn.dataset['pinned'] = navPinned ? 'true' : 'false';
          headPromo.push(pinBtn);
        }
      } else if (cls && !inst && !isPageBackedClass(cls.class)) {
        if (isClassInstantiable(cls.class)) {
          const addDis = !canQ && snap.offline;
          headLead.push(mkButton(doc, 'Add to dashboard', {
            variant: 'primary', action: 'host-add-instance', disabled: addDis,
            ...(addDis && { title: 'Unavailable offline' }),
            onAction: () => {
              void addDashboardInstance({
                doc, hub, cls, workbenchId: readWb(ctx.params.peek()), signal: ctx.signal,
                onCreated: (r) => navigate({ view: 'views', tab: 'dashboard', view_id: r.instance.id }),
                onUndone: (closed) => {
                  const rid = hub.resolveInstanceId(viewId);
                  if (viewId === closed.instance.id || rid === closed.instance.id) navigate({ view: 'views', tab: 'dashboard', view_id: null, section: null }, true);
                },
                onViewDashboard: () => navigate({ view: 'views', tab: 'dashboard', view_id: null, section: null }),
                onManifestDirty: refreshPages,
              });
            },
          }));
        }
        if (!isClassEditable(cls.class, cls.owner) && isClassForkable(cls.class)) {
          headLead.push(mkForkBtn(cls));
        }
      }
      if (inst && isLiveInstance(inst) && (canQ || !isPendingInstance(inst)) && !isProjectedPageInstance(inst, cls)) {
        headPromo = buildPagePromotionButtons({ doc, hub, signal: ctx.signal, instance: inst, cls, offline: snap.offline, onPromotedPage: Boolean(pageSlug), navigate, refreshPages, ...(navHost && { nav: navHost }) });
        headTail.push(mkButton(doc, '', { variant: 'ghost', icon: 'trash', ariaLabel: `Remove ${label}`, action: 'host-remove-instance', disabled: !canQ && snap.offline, onAction: async () => { if (await softCloseInstance(doc, hub, inst, label, ctx.signal, undefined, refreshPages)) closeDetail(); } }));
      }
      headTail.push(mkButton(doc, '', { variant: 'ghost', icon: 'x', ariaLabel: 'Close view detail', action: 'close-detail', onAction: closeDetail }));
      applyHeadActions();

      const bNodes: HTMLElement[] = [];
      if (snap.offline) bNodes.push(mkCallout(doc, 'warn', 'Offline · cached view', `One-way actions blocked (${ERR_OFFLINE_ONE_WAY}).`));
      if (cls?.class.staged_version !== undefined) {
        ensureDetail(cls);
        if (activeTab !== 'inspect') {
          const d = detailCache?.record.class.id === cls.class.id ? detailCache.staged_diff : undefined;
          const sb = buildStagedWideningBanner({ doc, hub, runner, signal: ctx.signal, cls, offline: snap.offline, ...(d && { diff: d }), onSettled: () => { detailKey = inspectSig = headSig = ''; } });
          if (sb) bNodes.push(sb);
        }
      }
      if (inst && cls && !detached && !isProjectedPageInstance(inst, cls)) {
        const mb = buildMigrationBanner({
          doc, hub, runner, signal: ctx.signal, inst, cls, offline: snap.offline,
          onOpenConfigure: () => { activeTab = 'configure'; navigate({ view: pageSlug || 'views', view_id: viewId || null, section: 'configure' }, true); render(); },
          onUpdated: () => { configSig = headSig = ''; },
        });
        if (mb) bNodes.push(mb);
      } else if (inst?.instance.migration_notice) bNodes.push(mkCallout(doc, 'info', 'Parameter changes', inst.instance.migration_notice));
      if (detached) bNodes.push(mkCallout(doc, 'warn', detached.badge, 'Frozen read-only snapshot.'));
      banners.hidden = !bNodes.length;
      syncChildren(banners, bNodes);
    }

    const pageConfigurable = Boolean(cls && isPageBackedClass(cls.class) && cls.class.lifecycle === 'active');
    const tabItems: TabItem[] = [{ id: 'preview', label: 'Preview' }];
    if ((inst && !detached) || pageConfigurable) tabItems.push({ id: 'configure', label: 'Configure' });
    if (cls) tabItems.push({ id: 'inspect', label: 'Inspect' });
    if (!tabItems.some((t) => t.id === activeTab)) activeTab = 'preview';
    const tabSig = tabItems.map((t) => t.id).join(',');
    if (tabs.dataset['tabSig'] !== tabSig) {
      tabs.dataset['tabSig'] = tabSig;
      tabs.tabs = tabItems;
    }
    if (tabs.value !== activeTab) tabs.value = activeTab;

    previewPane.hidden = activeTab !== 'preview';
    configPane.hidden = activeTab !== 'configure';
    inspectPane.hidden = activeTab !== 'inspect';

    surface.update({
      ...(cls ? { cls } : {}),
      ...(inst ? { instance: inst } : {}),
      offline: snap.offline,
      mode: 'widget',
    });
    if (activeTab === 'preview') syncAux(cls);
    if (activeTab === 'configure') {
      if (inst && !detached) renderConfig(inst, cls);
      else if (cls && pageConfigurable) renderPageConfig(cls);
    }
    if (activeTab === 'inspect' && cls) renderInspect(cls, inst, snap.offline);
    sticky.measure();
  };

  const unsubParams = ctx.params.subscribe((p) => {
    const ns = readSlug(p), ni = readId(p);
    if (ni !== viewId || ns !== pageSlug) { pageSlug = ns; viewId = ni; configSig = inspectSig = closingSlug = ''; scroller.scrollTop = 0; closePopover(morePop); }
    activeTab = readSec(p);
    render();
  });
  const stopSnap = effect(() => {
    void hub.snapshot.value;
    void hub.outboxRev?.value;
    void host?.nav?.pinned.value;
    void host?.nav?.canUnpin.value;
    render();
  });

  ctx.signal.addEventListener('abort', () => {
    unsubParams();
    stopSnap();
    detailAc?.abort();
    clearAux();
    surface.dispose();
    page.remove();
  }, { once: true });
}

export { mountViewsHost as mount };
