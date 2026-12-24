// plugins/views/ui/views_host.ts — Universal runtime surface (imp.view@1, imp.doc@1,
// imp.frame@1, imp.markdown@1) and `views.host` detail widget (preview, configure, inspect).

import { type ImpCheckbox, defineCheckbox } from '@imp/components/checkbox';
import { type ImpErrorBoundary, defineErrorBoundary } from '@imp/components/error_boundary';
import type { ImpFrame } from '@imp/components/frame';
import type { ImpInput } from '@imp/components/input';
import { type ImpMarkdown, defineMarkdown } from '@imp/components/markdown';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import type { ImpTabs, TabItem } from '@imp/components/tabs';
import { type ImpTextarea, defineTextarea } from '@imp/components/textarea';
import { mintClientOpId } from '@imp/core/dispatch';
import { defaultUndoStack } from '@imp/core/doors';
import { hasOpenOverlay } from '@imp/core/focus';
import { formatCount } from '@imp/core/format';
import { resolveViewportTier } from '@imp/core/layout';
import {
  type NodeQuerySpec,
  type QueryResult,
  type ReadonlySignal,
  type TableQuerySpec,
  type UiState,
  mountDocument,
} from '@imp/core/mount';
import { effect } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { type ViewsHub, acquireViewsHub } from './views_api.js';
import {
  buildPagePromotionButtons,
  openClassEditorDialog,
  openDeleteClassDialog,
  openForkClassDialog,
  openMoveInstanceDialog,
  restoreInstance,
  softCloseInstance,
} from './views_dialogs.js';
import {
  createViewsActionRunner,
  el,
  ensureDocumentComponents,
  ensureViewsComponents,
  mkBadge,
  mkButton,
  mkCallout,
  mkCheckbox,
  mkInput,
  mkLabeled,
  mkSelect,
  mkStateCard,
  mkTextarea,
  setAttr,
  setBoolAttr,
  setText,
  shouldPreserveDom,
  syncChildren,
  syncPromotedPageHost,
  syncSelect,
} from './views_dom.js';
import {
  DEFAULT_WORKSPACE_ID,
  ERR_OFFLINE_ONE_WAY,
  ERR_TAINT_BLOCKED,
  ERR_VIEW_CLASS_BUILTIN,
  MAX_VIEW_SOURCES,
  applyInstanceParamsToDoc,
  checkViewSourcesLimit,
  classifyDetachedSnapshot,
  countViewSources,
  describeMirrorState,
  effectiveInstanceVersion,
  formatErrorMessage,
  formatParamValue,
  formatPlacementSummary,
  formatSharedSource,
  isAbortError,
  isClassDeletable,
  isClassTainted,
  isLiveInstance,
  isPromotedInstanceStale,
  parseJsonObject,
  parseParamInput,
  readPromotedPageSlug,
  renderCacheKey,
  resolveEffectiveManifest,
  resolveEffectiveSelection,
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

const UPGRADE_OPTS: readonly SelectOption[] = [
  { value: 'follow_latest', label: 'Follow latest LKG' },
  { value: 'pin_version', label: 'Pin version' },
];

function makeSubscribableQuery(
  src: ReadonlySignal<QueryResult>,
  sig?: AbortSignal,
): ReadonlySignal<QueryResult> & { subscribe(fn: () => void): () => void } {
  return {
    get value() { return src.value; },
    peek: () => src.peek(),
    subscribe(fn: () => void): () => void {
      let first = true;
      const stop = effect(() => {
        void src.value;
        if (first) { first = false; return; }
        fn();
      });
      sig?.addEventListener('abort', stop, { once: true });
      return () => {
        sig?.removeEventListener('abort', stop);
        stop();
      };
    },
  };
}

function wrapInstanceUiState(raw: UiState, scopePrefix: string, isOffline: () => boolean): UiState {
  return Object.freeze<UiState>({
    ...raw,
    ...(raw.sync
      ? {
          sync: {
            get value() {
              const s = raw.sync!.value;
              return isOffline() && s.phase !== 'offline' ? { ...s, phase: 'offline' as const } : s;
            },
            peek: () => {
              const s = raw.sync!.peek();
              return isOffline() && s.phase !== 'offline' ? { ...s, phase: 'offline' as const } : s;
            },
          },
        }
      : {}),
    ...(raw.query
      ? { query: (spec: NodeQuerySpec, o?: { readonly signal?: AbortSignal }) => makeSubscribableQuery(raw.query!(spec, o), o?.signal) }
      : {}),
    ...(raw.queryTable
      ? { queryTable: (spec: TableQuerySpec, o?: { readonly signal?: AbortSignal }) => makeSubscribableQuery(raw.queryTable!(spec, o), o?.signal) }
      : {}),
    local: <T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T) =>
      raw.local(scope === 'url' ? 'transient' : scope, `${scopePrefix}:${key}`, fallback),
  });
}

function applyOfflineCompleteness(box: HTMLElement, offline: boolean): void {
  for (const kpi of box.querySelectorAll<HTMLElement>('imp-kpi')) {
    if (offline) {
      if (!kpi.hasAttribute('data-vw-prev-comp')) kpi.dataset['vwPrevComp'] = kpi.getAttribute('completeness') ?? '';
      setAttr(kpi, 'completeness', 'stale');
    } else if (kpi.hasAttribute('data-vw-prev-comp')) {
      const prev = kpi.dataset['vwPrevComp'] ?? '';
      delete kpi.dataset['vwPrevComp'];
      setAttr(kpi, 'completeness', prev || null);
    }
  }
  for (const plot of box.querySelectorAll<HTMLElement>('imp-plot')) {
    if (offline) {
      if (!plot.hasAttribute('data-vw-prev-comp')) plot.dataset['vwPrevComp'] = plot.getAttribute('completeness') ?? '';
      setAttr(plot, 'completeness', 'stale-offline');
    } else if (plot.hasAttribute('data-vw-prev-comp')) {
      const prev = plot.dataset['vwPrevComp'] ?? '';
      delete plot.dataset['vwPrevComp'];
      setAttr(plot, 'completeness', prev || null);
    }
  }
}

export interface ViewSurfaceTarget {
  readonly cls?: ViewClassRecord;
  readonly instance?: ViewInstanceRecord;
  readonly offline: boolean;
  readonly mode?: MountMode;
}

export interface ViewSurfaceHandle {
  readonly el: HTMLElement;
  update(target: ViewSurfaceTarget, opts?: { readonly force?: boolean }): void;
  dispose(): void;
}

/** Creates a reusable, LKG-preserving runtime surface for any View Class or View Instance. */
export function createViewSurface(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly state: UiState;
  readonly host?: ViewsWidgetHost;
  readonly scopeId: string;
  readonly compact?: boolean;
  readonly onRevert?: (cls: ViewClassRecord, targetVersion: number) => void;
  readonly onEscape?: () => void;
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
  let runAc: AbortController | null = null;
  let runGen = 0;

  const clearFault = (): void => {
    faultBar.hidden = true;
    syncChildren(faultBar, []);
    if (liveBox) liveBox.inert = false;
  };

  const commitBox = (box: HTMLElement, ac: AbortController, kind: ViewParadigm, sig: string, offline: boolean): void => {
    liveAc?.abort();
    liveAc = ac;
    liveBox = box;
    mountedKind = kind;
    mountedSig = sig;
    const off = offline || hub.isOffline();
    root.dataset['paradigm'] = kind;
    root.dataset['state'] = 'live';
    root.dataset['offline'] = off ? 'true' : 'false';
    clearFault();
    syncChildren(stage, [box]);
    applyOfflineCompleteness(box, off);
    if (typeof MutationObserver === 'function' && (kind === 'imp.view@1' || kind === 'imp.doc@1')) {
      const mo = new MutationObserver(() => {
        if (liveBox === box && (lastTarget?.offline || hub.isOffline())) applyOfflineCompleteness(box, true);
      });
      mo.observe(box, { childList: true, subtree: true, attributes: true, attributeFilter: ['completeness'] });
      ac.signal.addEventListener('abort', () => mo.disconnect(), { once: true });
    }
  };

  const showOfflineCard = (title: string, desc: string, sig: string): void => {
    liveAc?.abort();
    liveAc = null;
    liveBox = null;
    mountedKind = 'none';
    mountedSig = `offline:${sig}`;
    root.dataset['state'] = 'offline';
    root.dataset['offline'] = 'true';
    clearFault();
    const retry = mkButton(doc, 'Retry', {
      icon: 'refresh-cw',
      action: 'retry-surface',
      onAction: () => { if (lastTarget) update(lastTarget, { force: true }); },
    });
    syncChildren(stage, [mkStateCard(doc, 'offline', title, desc, [retry])]);
  };

  const showFault = (title: string, message: string, cls: ViewClassRecord | undefined, sig: string): void => {
    mountedSig = `err:${sig}`;
    root.dataset['state'] = liveBox ? 'lkg-fault' : 'error';
    const actions: HTMLElement[] = [
      mkButton(doc, 'Retry', {
        icon: 'refresh-cw',
        action: 'retry-surface',
        onAction: () => { if (lastTarget) update(lastTarget, { force: true }); },
      }),
    ];
    const revertVer = cls?.class.prev_version;
    if (cls && revertVer !== undefined && opts.onRevert) {
      actions.push(mkButton(doc, `Revert to v${revertVer}`, {
        action: 'revert-lkg',
        onAction: () => opts.onRevert?.(cls, revertVer),
      }));
    }
    if (liveBox) {
      liveBox.inert = true;
      const callout = doc.createElement('imp-callout');
      callout.setAttribute('tone', 'danger');
      callout.setAttribute('title', `${title} (showing last-known-good view)`);
      callout.textContent = message;
      const slot = el(doc, 'div', 'vw-row-actions');
      slot.setAttribute('data-slot', 'actions');
      slot.append(...actions);
      callout.appendChild(slot);
      syncChildren(faultBar, [callout]);
      faultBar.hidden = false;
      return;
    }
    clearFault();
    syncChildren(stage, [mkStateCard(doc, 'error', title, message, actions)]);
  };

  boundary.onRetry = () => { if (lastTarget) update(lastTarget, { force: true }); };

  const mountDoc = async (
    rawDoc: UiDocument,
    kind: 'imp.view@1' | 'imp.doc@1',
    target: ViewSurfaceTarget,
    tainted: boolean,
    readOnly: boolean,
    mode: MountMode,
    sig: string,
    gen: number,
  ): Promise<void> => {
    const inst = target.instance?.instance;
    const prepared = applyInstanceParamsToDoc(rawDoc, inst?.param_values, inst?.filter_state);
    await ensureDocumentComponents(prepared);
    if (disposed || gen !== runGen) return;
    const box = el(doc, 'div', 'vw-doc-mount');
    const ac = new AbortController();
    const cls = target.cls?.class;
    const manifest = resolveEffectiveManifest(
      cls?.granted_manifest ?? (prepared.capabilities as { capabilities: readonly string[]; reads?: readonly string[]; writes?: readonly string[]; tainted?: boolean } | undefined),
      { tainted, firstParty: cls?.trust === 'first-party', readOnly },
    );
    const scopePrefix = inst ? `block:${inst.id}` : `view:${cls?.id ?? opts.scopeId}`;
    const wrapped = wrapInstanceUiState(host?.state ?? state, scopePrefix, hub.isOffline);
    const res = mountDocument(box, prepared, {
      state: wrapped,
      manifest,
      scopeId: `${opts.scopeId}:${scopePrefix}`,
      mode,
      signal: ac.signal,
      callAction: (req) => hub.api.callWidgetAction(req),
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
    commitBox(box, ac, kind, sig, target.offline);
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
    payload: { readonly title: string; readonly protocol: FrameProtocol; readonly srcModule?: string; readonly srcHtml?: string; readonly srcUrl?: string; readonly readOnly?: boolean },
    target: ViewSurfaceTarget,
    sig: string,
    gen: number,
  ): Promise<void> => {
    await import('@imp/components/frame');
    if (disposed || gen !== runGen) return;
    if (hub.isOffline()) {
      if (mountedKind === 'imp.frame@1' && liveBox) {
        root.dataset['offline'] = 'true';
        return;
      }
      showOfflineCard('Sandboxed frame unavailable offline', 'Reconnect to mint a fresh isolated frame session.', sig);
      return;
    }
    const cls = target.cls?.class;
    const box = el(doc, 'div', 'vw-frame-mount');
    const ac = new AbortController();
    const frame = doc.createElement('imp-frame') as ImpFrame;
    frame.title = payload.title;
    frame.protocol = payload.protocol;
    frame.maxHeight = opts.compact ? 320 : 'fill';
    frame.capabilities = resolveEffectiveManifest(cls?.granted_manifest, {
      tainted: false,
      firstParty: cls?.trust === 'first-party',
      ...(payload.readOnly ? { readOnly: true } : {}),
    });
    if (host?.frameBridge) frame.hostBridge = host.frameBridge;
    if (payload.srcModule !== undefined) frame.setAttribute('src-module', payload.srcModule);
    if (payload.srcHtml !== undefined) frame.setAttribute('src-html', payload.srcHtml);
    if (payload.srcUrl !== undefined) frame.setAttribute('src-url', payload.srcUrl);
    frame.addEventListener('imp-frame-chord', (ev) => {
      const chord = (ev as CustomEvent<{ chord?: string }>).detail?.chord;
      if (chord === 'Escape') opts.onEscape?.();
    }, { signal: ac.signal });
    box.appendChild(frame);
    commitBox(box, ac, 'imp.frame@1', sig, false);
  };

  const update = (target: ViewSurfaceTarget, uopts?: { readonly force?: boolean }): void => {
    if (disposed) return;
    lastTarget = target;
    const mode: MountMode = target.mode ?? 'widget';
    const inst = target.instance;
    const cls = target.cls;
    const snap = inst?.instance.detached_snapshot;
    const ver = inst ? effectiveInstanceVersion(inst, cls) : (cls?.class.lkg_version ?? cls?.class.class_version ?? 1);
    const paramsSig = inst ? JSON.stringify([inst.instance.param_values, inst.instance.filter_state]) : '';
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
      if (snap && inst) {
        const kind = classifyDetachedSnapshot(snap);
        if (kind.paradigm === 'imp.frame@1') {
          const box = el(doc, 'div', 'vw-doc-mount');
          box.appendChild(mkStateCard(doc, 'empty', snap.badge, 'Sandboxed frame code was stripped when its View Class was deleted.'));
          commitBox(box, new AbortController(), 'imp.frame@1', sig, target.offline);
          return;
        }
        if (kind.paradigm === 'imp.doc@1') {
          await mountDoc(kind.doc, 'imp.doc@1', target, true, true, mode, sig, gen);
          return;
        }
        if (kind.paradigm === 'imp.markdown@1' && kind.content !== undefined) {
          mountMarkdown(kind.content, kind.emptyLabel ?? 'Empty snapshot.', sig, target.offline);
          return;
        }
        const key = renderCacheKey({ instanceId: inst.instance.id, version: snap.source_class_version, mode });
        if (!hub.getCachedRender(key)) {
          if (target.offline) {
            showOfflineCard('Snapshot unavailable offline', 'Reconnect to compile this detached snapshot.', sig);
            return;
          }
          showLoading();
        }
        const res = await hub.fetchRender({ instance_id: inst.instance.id, mode }, key, rac.signal, uopts);
        if (disposed || gen !== runGen) return;
        if (res.ui_document) await mountDoc(res.ui_document, 'imp.view@1', target, true, true, mode, sig, gen);
        else if (res.markdown !== undefined) mountMarkdown(res.markdown, res.empty_label ?? 'Empty snapshot.', sig, target.offline);
        else showFault('Snapshot unavailable', 'Unsupported detached snapshot payload.', undefined, sig);
        return;
      }

      if (!cls) {
        showFault('View Class missing', 'The referenced View Class could not be found.', undefined, sig);
        return;
      }
      const c = cls.class;
      const tainted = isClassTainted(c);
      const isCurrentVer = ver === c.class_version;
      const srcChk = isCurrentVer ? checkViewSourcesLimit(c.paradigm, c.spec) : { ok: true as const, count: 0 };
      if (!srcChk.ok) {
        showFault('Source limit exceeded', srcChk.message, cls, sig);
        return;
      }

      if (c.paradigm === 'imp.frame@1' && isCurrentVer) {
        if (tainted) {
          showFault('Frame blocked', `${ERR_TAINT_BLOCKED}: imp.frame@1 is forbidden on Ring 3b or tainted views (0 JS).`, cls, sig);
          return;
        }
        if (target.offline) {
          showOfflineCard('Sandboxed frame unavailable offline', 'Reconnect to mint a fresh isolated frame session.', sig);
          return;
        }
      }

      if (c.paradigm === 'imp.markdown@1' && isCurrentVer && typeof c.spec['content'] === 'string') {
        const emptyLabel = typeof c.spec['empty_label'] === 'string' ? c.spec['empty_label'] : 'No content yet.';
        mountMarkdown(c.spec['content'], emptyLabel, sig, target.offline);
        return;
      }

      const key = renderCacheKey({ classId: c.id, version: ver, sha256: isCurrentVer ? c.spec_sha256 : '', mode });
      const cached = hub.getCachedRender(key);
      if (!cached) {
        if (target.offline) {
          if (c.paradigm === 'imp.doc@1' && isCurrentVer) {
            await mountDoc(c.spec as unknown as UiDocument, 'imp.doc@1', target, tainted, false, mode, sig, gen);
            return;
          }
          const isFrame = c.paradigm === 'imp.frame@1';
          showOfflineCard(
            isFrame ? 'Sandboxed frame unavailable offline' : 'View unavailable offline',
            isFrame ? 'Reconnect to mint a fresh isolated frame session.' : 'No cached compiled snapshot is stored for this view.',
            sig,
          );
          return;
        }
        showLoading();
      }
      const res = await hub.fetchRender({ class_id: c.id, version: ver, mode }, key, rac.signal, uopts);
      if (disposed || gen !== runGen) return;
      if (res.paradigm === 'imp.frame@1') {
        if (tainted) {
          showFault('Frame blocked', `${ERR_TAINT_BLOCKED}: imp.frame@1 is forbidden on tainted views.`, cls, sig);
          return;
        }
        await mountFrame({
          title: res.title || c.title,
          protocol: res.protocol === 'mcp-apps' ? 'mcp-apps' : 'imp',
          ...(res.src_module !== undefined ? { srcModule: res.src_module } : {}),
          ...(res.src_html !== undefined ? { srcHtml: res.src_html } : {}),
          ...(res.src_url !== undefined ? { srcUrl: res.src_url } : {}),
          ...(res.tainted ? { readOnly: true } : {}),
        }, target, sig, gen);
      } else if (res.paradigm === 'imp.markdown@1') {
        mountMarkdown(res.markdown ?? '', res.empty_label ?? 'No content yet.', sig, target.offline);
      } else if (res.ui_document) {
        await mountDoc(res.ui_document, res.paradigm, target, tainted || res.tainted, Boolean(res.frozen), mode, sig, gen);
      } else {
        showFault('Render failed', 'Server returned an empty view payload.', cls, sig);
      }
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
    dispose() {
      disposed = true;
      runAc?.abort();
      liveAc?.abort();
      root.remove();
    },
  };
}

export { restoreInstance, softCloseInstance };

const mkRunner = (doc: Document, hub: ViewsHub, sig: AbortSignal) =>
  createViewsActionRunner(doc, sig, { isOffline: hub.isOffline, onConflict: () => { void hub.refresh({ force: true }); } });

/** Mounts the `views.host` detail widget (preview + instance configure + class inspector). */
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
  const titleWrap = el(doc, 'div', 'vw-title-wrap');
  const titleEl = el(doc, 'h2', 'vw-title', 'View');
  const badgesEl = el(doc, 'div', 'vw-badges');
  titleWrap.append(titleEl, badgesEl);
  const headActions = el(doc, 'div', 'vw-row-actions');
  header.append(titleWrap, headActions);

  const banners = el(doc, 'div', 'vw-banners');
  const tabs = doc.createElement('imp-tabs') as ImpTabs;
  tabs.setAttribute('variant', 'line');
  tabs.dataset['part'] = 'host-tabs';

  const scroller = el(doc, 'div', 'vw-scroll');
  const previewPane = el(doc, 'div', 'vw-pane');
  previewPane.dataset['part'] = 'host-preview';
  const configPane = el(doc, 'div', 'vw-pane');
  configPane.dataset['part'] = 'host-configure';
  const inspectPane = el(doc, 'div', 'vw-pane');
  inspectPane.dataset['part'] = 'host-inspect';
  const emptyPane = el(doc, 'div', 'vw-pane');
  scroller.append(emptyPane, previewPane, configPane, inspectPane);
  page.append(header, banners, tabs, scroller);
  syncChildren(root, [page]);

  const isPageSlot = ctx.paneId === 'slot:views.page';
  const readPageSlug = (p: JsonObject): string => (isPageSlot ? readPromotedPageSlug(p) : '');
  const readViewId = (p: JsonObject): string => (typeof p['view_id'] === 'string' ? p['view_id'].trim() : '');
  const readSection = (p: JsonObject): ViewsHostTab =>
    p['section'] === 'configure' || p['section'] === 'inspect' ? p['section'] : 'preview';

  let pageSlug = readPageSlug(ctx.params.peek());
  let viewId = readViewId(ctx.params.peek());
  let activeTab: ViewsHostTab = readSection(ctx.params.peek());
  let configSig = '';
  let inspectSig = '';
  let detailCache: ViewClassGetResp | null = null;
  let detailKey = '';
  let detailAc: AbortController | null = null;

  const refreshPages = async (): Promise<void> => {
    try { await host?.refreshPages?.(); } catch { /* ignore */ }
  };
  const closeDetail = (): void =>
    navigate({ view: 'views', view_id: null, section: null }, Boolean(pageSlug));

  const runner = mkRunner(doc, hub, ctx.signal);
  const doRevert = async (cls: ViewClassRecord, targetVersion: number): Promise<void> => {
    await runner.run(`revert:${cls.class.id}`, `Reverting ${cls.class.slug}\u2026`, async () => {
      const resp = await hub.api.revertClass({
        class_id: cls.class.id,
        target_version: targetVersion,
        expected_version: cls.node_version,
        summary: `Revert to v${targetVersion}`,
      }, ctx.signal);
      hub.upsertClass(resp.record);
      detailKey = '';
      void hub.refresh({ force: true });
      return { value: resp, toast: { tone: 'ok', message: `Reverted ${cls.class.slug} to v${resp.reverted_to_version}` } };
    });
  };

  const surface = createViewSurface({
    doc,
    hub,
    state: ctx.state,
    ...(host ? { host } : {}),
    scopeId: ctx.paneId,
    onRevert: (c, v) => { void doRevert(c, v); },
    onEscape: () => { if (!pageSlug && viewId && !hasOpenOverlay(doc)) closeDetail(); },
  });
  previewPane.appendChild(surface.el);

  tabs.addEventListener('imp-change', (ev) => {
    const val = (ev as CustomEvent<{ value?: string }>).detail?.value;
    if (val === 'preview' || val === 'configure' || val === 'inspect') {
      activeTab = val;
      navigate({ view: pageSlug || 'views', view_id: viewId || null, section: val === 'preview' ? null : val }, true);
      render();
    }
  }, { signal: ctx.signal });

  page.addEventListener('keydown', (ev) => {
    if (ev.key !== 'Escape' || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229) return;
    if (ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey) return;
    if (pageSlug || !viewId || hasOpenOverlay(doc)) return;
    ev.preventDefault();
    closeDetail();
  }, { signal: ctx.signal });

  const renderConfig = (inst: ViewInstanceRecord, cls: ViewClassRecord | undefined): void => {
    const sig = `${inst.instance.id}|${inst.node_version}|${cls?.node_version ?? 0}`;
    if (sig === configSig) return;
    if (configSig.startsWith(`${inst.instance.id}|`) && shouldPreserveDom(configPane)) return;
    configSig = sig;

    const i = inst.instance;
    const schema: Readonly<Record<string, ViewParamDef>> = cls?.class.params_schema ?? {};
    const form = el(doc, 'div', 'vw-stack');
    const titleInp = mkInput(doc, {
      label: 'Title override',
      part: 'inst-title',
      value: i.title_override ?? '',
      placeholder: cls?.class.title ?? i.class_id,
    });
    let policy: UpgradePolicy = i.upgrade_policy;
    const pinInp = mkInput(doc, {
      label: 'Pinned version',
      part: 'inst-pinned-version',
      type: 'number',
      value: String(i.pinned_class_version ?? cls?.class.lkg_version ?? 1),
      disabled: policy !== 'pin_version',
    });
    const polSel = mkSelect(doc, 'Upgrade policy', 'inst-upgrade-policy', (v) => {
      policy = v as UpgradePolicy;
      setBoolAttr(pinInp, 'disabled', policy !== 'pin_version');
    });
    syncSelect(polSel, UPGRADE_OPTS, policy);

    const polRow = el(doc, 'div', 'vw-form-grid');
    polRow.append(mkLabeled(doc, 'Upgrade policy', polSel), mkLabeled(doc, 'Pinned version', pinInp));
    form.append(mkLabeled(doc, 'Title override', titleInp), polRow);

    const readers = new Map<string, () => string | boolean>();
    const paramEntries = Object.entries(schema);
    if (paramEntries.length) {
      form.appendChild(el(doc, 'h3', 'vw-subhead', 'Parameters'));
      for (const [name, def] of paramEntries) {
        const cur = i.param_values[name];
        const lbl = def.label || name;
        if (def.type === 'boolean') {
          const cb: ImpCheckbox = mkCheckbox(doc, lbl, `param-${name}`, Boolean(cur ?? def.default));
          readers.set(name, () => cb.checked);
          form.appendChild(cb);
        } else if (def.enum && def.enum.length > 0 && def.type !== 'string_list') {
          let val = formatParamValue(def, cur);
          const sel: ImpSelect = mkSelect(doc, lbl, `param-${name}`, (v) => { val = v; });
          syncSelect(sel, def.enum.map((e) => ({ value: String(e), label: String(e) })), val);
          readers.set(name, () => val);
          form.appendChild(mkLabeled(doc, lbl, sel, def.description));
        } else {
          const inp: ImpInput = mkInput(doc, {
            label: lbl,
            part: `param-${name}`,
            type: def.type === 'number' ? 'number' : 'text',
            value: formatParamValue(def, cur),
          });
          readers.set(name, () => inp.value);
          form.appendChild(mkLabeled(doc, lbl, inp, def.type === 'string_list' ? 'Comma-separated values.' : def.description));
        }
      }
    }

    const filterTa: ImpTextarea = mkTextarea(doc, {
      label: 'Filter state JSON',
      part: 'inst-filters',
      rows: 4,
      value: JSON.stringify(i.filter_state ?? {}, null, 2),
    });
    form.appendChild(mkLabeled(doc, 'Filter state (JSON)', filterTa, 'Isolated to this instance; siblings stay unchanged.'));

    const tier = resolveViewportTier(doc.defaultView?.innerWidth ?? 1280);
    const eff = resolveTierPlacement(i.placement, tier);
    const placeRow = el(doc, 'div', 'vw-inline-bar');
    placeRow.append(
      el(doc, 'span', 'vw-muted vw-mono', formatPlacementSummary(i, tier, eff)),
      mkButton(doc, 'Move / Resize…', {
        icon: 'settings',
        action: 'host-move-instance',
        onAction: () => openMoveInstanceDialog({
          doc, hub, signal: ctx.signal, instance: inst,
          title: i.title_override || cls?.class.title || i.id,
          tier: resolveViewportTier(doc.defaultView?.innerWidth ?? 1280),
          onMoved: (moved) => {
            const mi = moved.instance;
            if (i.surface !== 'page' && mi.surface !== 'page') return;
            if (pageSlug && mi.surface !== 'page') {
              navigate({ view: 'views', tab: 'dashboard', view_id: mi.id }, true);
              void refreshPages();
            } else {
              const ns = mi.placement.page_slug;
              void refreshPages().then(() => { if (pageSlug && ns && ns !== pageSlug) navigate({ view: ns }, true); });
            }
          },
        }),
      }),
    );
    form.appendChild(placeRow);

    const errEl = el(doc, 'p', 'vw-err');
    errEl.setAttribute('role', 'alert');
    errEl.dataset['part'] = 'config-error';
    errEl.hidden = true;
    form.appendChild(errEl);

    const saveBtn = mkButton(doc, 'Save changes', {
      variant: 'primary',
      action: 'save-instance',
      onAction: async () => {
        errEl.hidden = true;
        const nextParams: Record<string, JsonValue> = {};
        for (const [name, def] of paramEntries) {
          const parsed = parseParamInput(name, def, readers.get(name)!());
          if (!parsed.ok) { setText(errEl, parsed.error); errEl.hidden = false; return; }
          if (parsed.value !== undefined) nextParams[name] = parsed.value;
        }
        const fParsed = parseJsonObject('Filter state', filterTa.value, true);
        if (!fParsed.ok) { setText(errEl, fParsed.error); errEl.hidden = false; return; }
        const trimmedTitle = titleInp.value.trim();
        const pinVer = policy === 'pin_version' ? Math.max(1, Math.trunc(Number(pinInp.value) || 1)) : undefined;
        setBoolAttr(saveBtn, 'loading', true);
        setBoolAttr(saveBtn, 'disabled', true);
        try {
          await runner.run(`save:${i.id}`, 'Saving instance settings\u2026', async () => {
            const updated = await hub.api.updateInstance({
              instance_id: i.id,
              expected_version: inst.node_version,
              ...(trimmedTitle ? { title_override: trimmedTitle } : (i.title_override ? { clear_title_override: true } : {})),
              upgrade_policy: policy,
              ...(pinVer !== undefined ? { pinned_class_version: pinVer } : {}),
              ...(paramEntries.length ? { param_values: nextParams } : {}),
              filter_state: fParsed.value,
            }, ctx.signal);
            configSig = '';
            hub.upsertInstance(updated);
            const undo = async (): Promise<void> => {
              await runner.run(`undo:${i.id}`, 'Undoing settings change\u2026', async () => {
                const back = await hub.api.updateInstance({
                  instance_id: i.id,
                  expected_version: updated.node_version,
                  ...(i.title_override ? { title_override: i.title_override } : { clear_title_override: true }),
                  upgrade_policy: i.upgrade_policy,
                  ...(i.pinned_class_version !== undefined ? { pinned_class_version: i.pinned_class_version } : {}),
                  param_values: i.param_values,
                  filter_state: i.filter_state,
                }, ctx.signal);
                configSig = '';
                hub.upsertInstance(back);
                return { value: back, toast: { tone: 'neutral', message: 'Restored instance settings' } };
              });
            };
            defaultUndoStack.push({
              id: mintClientOpId(),
              commandId: 'views.instance.update',
              label: 'Update view instance',
              timestamp: Date.now(),
              source: 'pointer',
              undo,
            });
            return { value: updated, toast: { tone: 'ok', message: 'Saved instance settings', undo, undoLabel: 'Undo' } };
          }, (err) => {
            if (!isAbortError(err)) { setText(errEl, formatErrorMessage(err)); errEl.hidden = false; }
          });
        } finally {
          setBoolAttr(saveBtn, 'loading', false);
          setBoolAttr(saveBtn, 'disabled', false);
        }
      },
    });
    const resetBtn = mkButton(doc, 'Reset', {
      variant: 'ghost',
      action: 'reset-instance-form',
      onAction: () => { configSig = ''; renderConfig(inst, cls); },
    });
    const actRow = el(doc, 'div', 'vw-row-actions');
    actRow.append(saveBtn, resetBtn);
    form.appendChild(actRow);
    syncChildren(configPane, [form]);
  };

  const ensureDetail = (cls: ViewClassRecord): void => {
    const key = `${cls.class.id}|${cls.node_version}`;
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
    const sig = `${c.id}|${cls.node_version}|${inst?.instance.id ?? ''}|${det?.revisions?.length ?? -1}|${det?.mirror_state ?? ''}|${offline ? 1 : 0}`;
    if (sig === inspectSig) return;
    const wasSpecOpen = Boolean(inspectPane.querySelector<HTMLDetailsElement>('details[data-part="spec-details"]')?.open);
    inspectSig = sig;

    const wrap = el(doc, 'div', 'vw-stack');
    const actRow = el(doc, 'div', 'vw-row-actions');
    const deletable = isClassDeletable(c);
    if (c.lifecycle === 'trashed') {
      actRow.appendChild(mkButton(doc, 'Restore class', {
        variant: 'primary',
        action: 'restore-class',
        disabled: offline,
        onAction: async () => {
          await runner.run(`restore:${c.id}`, `Restoring ${c.slug}\u2026`, async () => {
            const r = await hub.api.restoreClass(c.id, cls.node_version, ctx.signal);
            hub.upsertClass(r.record);
            void refreshPages();
            return { value: r, toast: { tone: 'ok', message: `Restored ${c.slug}` } };
          });
        },
      }));
    } else {
      actRow.append(
        mkButton(doc, 'Edit class', {
          icon: 'edit',
          action: 'edit-class',
          disabled: offline,
          onAction: () => openClassEditorDialog({ doc, hub, signal: ctx.signal, existing: cls }),
        }),
        mkButton(doc, 'Fork class', {
          icon: 'copy',
          action: 'fork-class',
          disabled: offline,
          onAction: () => openForkClassDialog({
            doc, hub, signal: ctx.signal, source: cls,
            ...(inst ? { instance: inst } : {}),
            onForked: (rec, rebound) => navigate({ view: 'views', view_id: rebound ? rebound.instance.id : rec.class.id }),
          }),
        }),
      );
      if (c.prev_version !== undefined) {
        const pv = c.prev_version;
        actRow.appendChild(mkButton(doc, `Revert to v${pv}`, {
          icon: 'refresh-cw',
          action: 'revert-class',
          disabled: offline,
          onAction: () => { void doRevert(cls, pv); },
        }));
      }
      if (deletable) {
        actRow.appendChild(mkButton(doc, 'Delete class…', {
          variant: 'danger',
          icon: 'trash',
          action: 'delete-class',
          disabled: offline,
          ...(offline ? { title: `${ERR_OFFLINE_ONE_WAY}: reconnect to delete a View Class` } : {}),
          onAction: () => openDeleteClassDialog({
            doc, hub, signal: ctx.signal, target: cls,
            onDeleted: () => {
              void refreshPages();
              if (!inst || pageSlug) closeDetail();
            },
          }),
        }));
      }
    }
    wrap.appendChild(actRow);
    if (!deletable && (c.origin === 'builtin' || c.origin === 'plugin')) {
      wrap.appendChild(el(doc, 'p', 'vw-muted', `Compiled ${c.origin} classes cannot be deleted (${ERR_VIEW_CLASS_BUILTIN}); disable the plugin in config.`));
    }

    const dl = el(doc, 'dl', 'vw-kv');
    const kv = (k: string, v: string, mono = false): void => {
      dl.appendChild(el(doc, 'dt', undefined, k));
      dl.appendChild(el(doc, 'dd', mono ? 'vw-mono' : undefined, v));
    };
    kv('Class ID', c.id, true);
    kv('Slug', c.slug, true);
    kv('Paradigm', c.paradigm, true);
    kv('Origin / Ring', `${c.origin} · ${c.ring} (${c.trust})`);
    kv('Versions', `v${c.class_version} · LKG v${c.lkg_version}${c.prev_version ? ` · prev v${c.prev_version}` : ''}${c.staged_version ? ` · staged v${c.staged_version}` : ''}`, true);
    if (c.paradigm === 'imp.view@1') kv('Sources', `${countViewSources(c.spec)} / ${MAX_VIEW_SOURCES} max`, true);
    kv('Spec SHA-256', c.spec_sha256.slice(0, 16), true);
    if (det) kv('Disk mirror', `${describeMirrorState(det.mirror_state).label}${c.disk_mirror_path ? ` (${c.disk_mirror_path})` : ''}`);
    kv('Capabilities', c.granted_manifest.capabilities.join(', ') || 'ui.read', true);
    kv('Shared reads', c.data_ownership.shared_reads.length ? c.data_ownership.shared_reads.map(formatSharedSource).join(', ') : 'None');
    const cols = c.data_ownership.owned_data?.record_collections?.map((rc) => rc.name) ?? [];
    kv('Owned collections', cols.length ? cols.join(', ') : 'None');
    kv('Ephemeral keys', c.data_ownership.ephemeral_keys?.length ? c.data_ownership.ephemeral_keys.join(', ') : 'None');
    wrap.appendChild(dl);

    const revs = det?.revisions ?? [];
    if (revs.length) {
      wrap.appendChild(el(doc, 'h3', 'vw-subhead', `Revisions (${formatCount(revs.length)})`));
      const ul = el(doc, 'ul', 'vw-rev-list');
      for (const r of [...revs].sort((a, b) => b.version - a.version)) {
        const li = el(doc, 'li', 'vw-rev-item');
        const meta = el(doc, 'div', 'vw-rev-meta');
        meta.append(el(doc, 'span', 'vw-mono', `v${r.version}`), el(doc, 'span', 'vw-muted', r.summary || r.spec_sha256.slice(0, 10)));
        if (r.version === c.lkg_version) meta.appendChild(mkBadge(doc, 'LKG', 'ok'));
        if (r.staged) meta.appendChild(mkBadge(doc, 'staged', 'warn'));
        li.appendChild(meta);
        if (!r.staged && r.version !== c.class_version && c.lifecycle !== 'trashed') {
          li.appendChild(mkButton(doc, `Revert to v${r.version}`, {
            variant: 'ghost',
            action: `revert-v${r.version}`,
            disabled: offline,
            onAction: () => { void doRevert(cls, r.version); },
          }));
        }
        ul.appendChild(li);
      }
      wrap.appendChild(ul);
    }

    const details = el(doc, 'details', 'vw-details');
    details.dataset['part'] = 'spec-details';
    details.open = wasSpecOpen;
    details.append(el(doc, 'summary', undefined, 'Spec JSON'), el(doc, 'pre', 'vw-code', JSON.stringify(c.spec, null, 2)));
    wrap.appendChild(details);
    syncChildren(inspectPane, [wrap]);
  };

  let headSig = '';
  const render = (): void => {
    syncPromotedPageHost(doc, page, ctx.paneId, pageSlug);
    const snap = hub.snapshot.peek();
    const settled = snap.hydrated && !snap.loading && (!snap.fromCache || snap.offline);
    const sel = resolveEffectiveSelection(pageSlug, viewId, snap.classes, snap.instances);
    if (sel.kind === 'none' || sel.kind === 'missing') {
      if (pageSlug && sel.kind === 'missing' && settled) {
        closeDetail();
        return;
      }
      header.hidden = sel.kind === 'none';
      banners.hidden = true;
      tabs.hidden = true;
      previewPane.hidden = true;
      configPane.hidden = true;
      inspectPane.hidden = true;
      emptyPane.hidden = false;
      if (sel.kind === 'missing') {
        setText(titleEl, 'View not found');
        syncChildren(badgesEl, []);
        syncChildren(headActions, [mkButton(doc, '', { variant: 'ghost', icon: 'x', iconOnly: true, ariaLabel: 'Close view', action: 'close-detail', onAction: closeDetail })]);
        syncChildren(emptyPane, [
          snap.loading && !snap.hydrated
            ? Object.assign(doc.createElement('imp-skeleton'), { })
            : mkStateCard(doc, snap.offline && !snap.hydrated ? 'offline' : 'empty', 'View unavailable', `No View Class or Instance matched '${sel.id}'.`),
        ]);
      } else {
        syncChildren(emptyPane, [mkStateCard(doc, 'empty', 'Select a view', 'Pick a View Class or dashboard tile to preview, configure, or inspect.')]);
      }
      headSig = '';
      return;
    }

    const inst = sel.kind === 'instance' ? sel.instance : undefined;
    const cls = sel.cls;
    const detached = inst?.instance.detached_snapshot;
    const label = inst?.instance.title_override || cls?.class.title || inst?.instance.id || 'View';
    if (pageSlug && settled && inst && isPromotedInstanceStale(inst, cls)) {
      closeDetail();
      return;
    }
    header.hidden = false;
    emptyPane.hidden = true;
    tabs.hidden = false;

    const nextHeadSig = `${inst?.instance.id ?? ''}|${inst?.node_version ?? 0}|${cls?.class.id ?? ''}|${cls?.node_version ?? 0}|${snap.offline ? 1 : 0}|${pageSlug ? 1 : 0}`;
    if (nextHeadSig !== headSig) {
      headSig = nextHeadSig;
      setText(titleEl, label);
      const bs: HTMLElement[] = [];
      if (cls) {
        bs.push(mkBadge(doc, cls.class.paradigm, 'neutral', 'outline'));
        const ver = inst ? effectiveInstanceVersion(inst, cls) : cls.class.lkg_version;
        bs.push(mkBadge(doc, `v${ver}`, 'neutral'));
        if (isClassTainted(cls.class)) bs.push(mkBadge(doc, 'read-only · tainted', 'warn'));
        if (cls.class.federated_store_badge) bs.push(mkBadge(doc, 'federated', 'info'));
        if (inst?.instance.upgrade_policy === 'pin_version' && ver < cls.class.lkg_version) {
          bs.push(mkBadge(doc, `v${cls.class.lkg_version} available`, 'info'));
        }
      }
      if (inst?.instance.surface === 'page' && inst.instance.placement.page_slug) {
        const pnav = inst.instance.placement.page_nav === 'primary' ? ' · nav' : '';
        bs.push(mkBadge(doc, `${inst.instance.placement.page_slug}${pnav}`, 'info'));
      }
      if (detached) bs.push(mkBadge(doc, detached.badge, 'warn'));
      syncChildren(badgesEl, bs);

      const acts: HTMLElement[] = [];
      if (cls && !inst && cls.class.lifecycle === 'active') {
        acts.push(mkButton(doc, 'Add to dashboard', {
          variant: 'primary',
          icon: 'plus',
          action: 'host-add-instance',
          disabled: snap.offline,
          onAction: async () => {
            await runner.run(`add:${cls.class.id}`, `Adding ${cls.class.title}\u2026`, async () => {
              const created = await hub.api.createInstance({
                class_id: cls.class.id,
                workspace_id: DEFAULT_WORKSPACE_ID,
                surface: 'grid',
                order: snap.instances.length,
              }, ctx.signal);
              hub.upsertInstance(created);
              navigate({ view: 'views', tab: 'dashboard', view_id: created.instance.id });
              return { value: created, toast: { tone: 'ok', message: `Added ${cls.class.title} to dashboard` } };
            });
          },
        }));
      }
      if (inst && isLiveInstance(inst)) {
        acts.push(...buildPagePromotionButtons({
          doc, hub, signal: ctx.signal, instance: inst, cls,
          offline: snap.offline, onPromotedPage: Boolean(pageSlug),
          navigate, refreshPages,
        }));
        acts.push(mkButton(doc, 'Remove', {
          variant: 'ghost',
          icon: 'trash',
          action: 'host-remove-instance',
          disabled: snap.offline,
          onAction: async () => {
            const closed = await softCloseInstance(doc, hub, inst, label, ctx.signal, undefined, refreshPages);
            if (closed) closeDetail();
          },
        }));
      }
      acts.push(mkButton(doc, '', {
        variant: 'ghost',
        icon: 'x',
        iconOnly: true,
        ariaLabel: 'Close view detail',
        action: 'close-detail',
        onAction: closeDetail,
      }));
      syncChildren(headActions, acts);

      const bNodes: HTMLElement[] = [];
      if (snap.offline) {
        bNodes.push(mkCallout(doc, 'warn', 'Offline · cached view', `Showing cached state. One-way actions are blocked (${ERR_OFFLINE_ONE_WAY}).`));
      }
      if (inst?.instance.migration_notice) {
        bNodes.push(mkCallout(doc, 'info', 'Parameter changes needed', inst.instance.migration_notice));
      }
      if (detached) {
        bNodes.push(mkCallout(doc, 'warn', detached.badge, 'This instance is frozen read-only with zero mutating commands.'));
      }
      banners.hidden = bNodes.length === 0;
      syncChildren(banners, bNodes);
    }

    const tabItems: TabItem[] = [{ id: 'preview', label: 'Preview' }];
    if (inst && !detached) tabItems.push({ id: 'configure', label: 'Configure' });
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
    if (activeTab === 'configure' && inst && !detached) renderConfig(inst, cls);
    if (activeTab === 'inspect' && cls) renderInspect(cls, inst, snap.offline);
  };

  const unsubParams = ctx.params.subscribe((p) => {
    const nextSlug = readPageSlug(p);
    const nextId = readViewId(p);
    const nextSec = readSection(p);
    if (nextId !== viewId || nextSlug !== pageSlug) {
      pageSlug = nextSlug;
      viewId = nextId;
      configSig = '';
      inspectSig = '';
      scroller.scrollTop = 0;
    }
    activeTab = nextSec;
    render();
  });
  const stopSnap = effect(() => {
    void hub.snapshot.value;
    render();
  });

  ctx.signal.addEventListener('abort', () => {
    unsubParams();
    stopSnap();
    detailAc?.abort();
    surface.dispose();
    page.remove();
  }, { once: true });
}
