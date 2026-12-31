// workbench.omnibox_bar — Tiny (< 12 KiB) boot-time omnibox dock stub & lazy `./omnibox` loader.
import { computed, effect, untrack } from '@imp/core/reactive';
import { type ImpIcon, defineIcon, hasIcon } from '@imp/components/icon';
import { type ImpOmnibox, type OmniboxProvider, type OmniboxTarget, type OmniboxTrigger, bindOmniboxHost, defineOmnibox } from '@imp/components/omnibox';
import { snapPageKey } from './offline_cache';
import { normalizeSpaceId } from './pages';
import type {
  MountedWorkbenchOmnibox,
  OmniboxAttachment,
  OmniboxAttachmentSource,
  OmniboxDraft,
  PrefetchNetworkEnv,
  WorkbenchOmniboxOptions,
  WorkbenchOmniboxTarget,
} from './omnibox';

export const DEFAULT_DRAFT_LIMIT = 64;
export const MAX_ATTACHMENT_BYTES = 8 * 1024 * 1024;
export const MAX_SOURCE_ATTACHMENT_BYTES = 2 * 1024 * 1024;
export const MAX_RECENT_ATTACHMENTS = 16;
export const RECENT_ATTACHMENTS_SNAP_KEY = snapPageKey('recent_attachments');
export const OMNI_PLACEHOLDER = 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
export const THREAD_PLACEHOLDER = 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
export const COMMANDS_PLACEHOLDER = 'Type / for commands or ? to jump\u2026';
export const PAGE_SEARCH_PROVIDER_ID = 'workbench.page-search' as const;
export const PAGE_TAGS_PROVIDER_ID = 'workbench.omnibox.tags' as const;

const fr = Object.freeze;
export const OMNI_TARGET: WorkbenchOmniboxTarget = fr({ kind: 'omni' });
export const EMPTY_DRAFT: OmniboxDraft = fr({
  text: '',
  attachments: fr([]),
  selectionStart: 0,
  selectionEnd: 0,
  updatedMs: 0,
});

export class AttachmentSourceError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly reason?: string;

  constructor(
    message: string,
    meta?: { readonly status?: number; readonly code?: string; readonly reason?: string },
  ) {
    super(message);
    this.name = 'AttachmentSourceError';
    this.status = meta?.status ?? 0;
    if (meta?.code) this.code = meta.code;
    if (meta?.reason) this.reason = meta.reason;
  }
}

export const draftBlobPinRef = (draftKey: string): string => `draft:${draftKey}`;

export function targetKey(target: WorkbenchOmniboxTarget): string {
  if (target.kind === 'task') return `task:${target.taskId}`;
  return target.kind === 'thread' ? `thread:${target.threadId}` : 'omni';
}

export const PRIMARY_SPACE_ID = 'default';

export function scopeDraftKey(storeId: string | undefined | null, rawKey: string, primaryStoreId: string = PRIMARY_SPACE_ID): string {
  const sid = normalizeSpaceId(storeId ?? '');
  const prim = normalizeSpaceId(primaryStoreId) || PRIMARY_SPACE_ID;
  if (!sid || sid === prim) return rawKey;
  if (rawKey.startsWith(`space:${sid}:`)) return rawKey;
  const base = rawKey.startsWith('space:') ? parseSpaceDraftKey(rawKey, prim).rawKey : rawKey;
  return `space:${sid}:${base}`;
}

export function parseSpaceDraftKey(
  draftKey: string,
  primaryStoreId: string = PRIMARY_SPACE_ID,
): { readonly storeId: string; readonly rawKey: string; readonly isScoped: boolean } {
  const prim = normalizeSpaceId(primaryStoreId) || PRIMARY_SPACE_ID;
  if (draftKey.startsWith('space:')) {
    const rest = draftKey.slice(6);
    const idx = rest.indexOf(':');
    if (idx > 0) {
      const sid = normalizeSpaceId(rest.slice(0, idx));
      const rawKey = rest.slice(idx + 1);
      if (sid && rawKey) return fr({ storeId: sid, rawKey, isScoped: true });
    }
  }
  return fr({ storeId: prim, rawKey: draftKey, isScoped: false });
}

export function formatThreadShortId(threadId: string): string {
  const raw = threadId.trim();
  const prefixed = /^(?:msg|post|thread|node)[-_]([a-z0-9]+)$/i.exec(raw);
  if (prefixed?.[1]) return prefixed[1].replace(/^0+(?=\d)/, '') || prefixed[1];
  return raw.length > 10 ? raw.slice(-8) : raw;
}

export function resolveOmniboxTarget(
  threadParam: string,
  chipDismissedToOmni: boolean,
  taskParam = '',
  taskThreadId: string | null = null,
): WorkbenchOmniboxTarget {
  if (chipDismissedToOmni) return OMNI_TARGET;
  const taskId = taskParam.trim();
  if (taskId.length > 0) {
    const ct = typeof taskThreadId === 'string' ? taskThreadId.trim() : '';
    return fr({ kind: 'task', taskId, threadId: ct || null, shortId: formatThreadShortId(taskId) });
  }
  const tid = threadParam.trim();
  return tid.length > 0 ? fr({ kind: 'thread', threadId: tid, shortId: formatThreadShortId(tid) }) : OMNI_TARGET;
}

export function formatOmniboxDestination(
  t: WorkbenchOmniboxTarget,
  ch: string,
  taskLabel = '',
  prefill = '',
): string {
  if (t.kind === 'task') return `Reply to ${taskLabel || t.shortId + (t.threadId ? ' \u00b7 thread' : '')}`;
  if (t.kind === 'thread') return `Reply to thread #${t.shortId}`;
  const ag = /^(@\S+)\s*$/.exec(prefill)?.[1];
  return `Message ${ag ? `${ag} in ` : ''}#${ch}`;
}

export const resolveOmniboxTargetPill = (
  t: WorkbenchOmniboxTarget,
  ch: string,
  label: string,
  showOmni: boolean,
): OmniboxTarget | null =>
  t.kind === 'task'
    ? { id: `task:${t.taskId}`, label, clearable: true }
    : t.kind === 'omni' && showOmni
      ? { id: `dest:${ch}`, label, clearable: false }
      : null;

export function canPrefetchRecentAttachments(env: PrefetchNetworkEnv = {}): boolean {
  if (env.online === false || env.hidden === true || env.navigator?.onLine === false) return false;
  const c = env.navigator?.connection;
  return !(c && (c.saveData === true || c.type === 'none' || c.effectiveType === 'slow-2g' || c.effectiveType === '2g'));
}

const trimStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

export function parseAttachmentSourceDescriptor(raw: unknown): OmniboxAttachmentSource | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  const plugin = trimStr(r['plugin']), id = trimStr(r['id']), label = trimStr(r['label']);
  const browse = r['browse'] !== false, upload = r['upload'] === true;
  if (!plugin || !id || !label || (!browse && !upload)) return null;
  const description = trimStr(r['description']), group = trimStr(r['group']), accept = trimStr(r['accept']);
  const mb = r['maxBytes'], ord = r['order'];
  return fr({
    key: `${plugin}:${id}`, plugin, id, label,
    ...(description && { description }),
    icon: trimStr(r['icon']) || 'file',
    ...(group && { group }),
    browse, upload,
    ...(accept && { accept }),
    maxBytes: typeof mb === 'number' && Number.isFinite(mb) && mb > 0
      ? Math.min(Math.floor(mb), MAX_SOURCE_ATTACHMENT_BYTES) : MAX_SOURCE_ATTACHMENT_BYTES,
    order: typeof ord === 'number' && Number.isFinite(ord) ? ord : 100,
  });
}

const cmp = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);

export function mergeAttachmentSources(
  manifestSources: readonly OmniboxAttachmentSource[],
  pluginSources: readonly OmniboxAttachmentSource[],
  disabledPlugins: readonly string[],
): readonly OmniboxAttachmentSource[] {
  const off = new Set(disabledPlugins.map((s) => s.trim()).filter(Boolean));
  const byKey = new Map<string, OmniboxAttachmentSource>();
  const add = (s: OmniboxAttachmentSource, over: boolean): void => {
    if (!s.plugin || !s.id || !s.label || off.has(s.plugin) || (s.group && off.has(s.group))) return;
    const key = `${s.plugin}:${s.id}`;
    if (over || !byKey.has(key)) byKey.set(key, s.key === key ? s : fr({ ...s, key }));
  };
  for (const s of manifestSources) add(s, false);
  for (const s of pluginSources) add(s, true);
  return fr([...byKey.values()].sort((a, b) =>
    (a.order ?? 100) - (b.order ?? 100)
    || cmp(a.label.toLowerCase(), b.label.toLowerCase())
    || cmp(a.plugin, b.plugin)
    || cmp(a.id, b.id)));
}

type FullOmnibox = typeof import('./omnibox');
export type LazyOmniboxModule = Pick<
  FullOmnibox,
  | 'mountWorkbenchOmnibox'
  | 'createWorkbenchPageSearch'
  | 'revealPageSearchTarget'
  | 'createDraftStore'
  | 'createBrowserDraftPersistence'
  | 'createBlobUploadExecutor'
  | 'createReplySendExecutor'
  | 'createConcurrencyLimiter'
  | 'classifyAttachmentPreviewKind'
  | 'isRetryableUploadError'
  | 'countOmniboxDrafts'
  | 'isVisibleOmniboxDraft'
  | 'normalizeDraftOrigin'
  | 'parseRecentAttachment'
  | 'mergeRecentAttachments'
  | 'stageDraftAttachment'
  | 'removeStagedDraftAttachment'
  | 'releaseDraftAttachmentPins'
  | 'prepareStagedAttachmentsForSend'
  | 'listAttachmentSourceItemsHttp'
  | 'attachSourceItemHttp'
  | 'uploadSourceAttachmentHttp'
  | 'uploadBlobHttp'
  | 'fetchRecentAttachmentsHttp'
  | 'checkBlobExistsHttp'
  | 'verifyRecentAttachmentLazy'
  | 'acquireAttachmentPreviewLazy'
  | 'parseRecentPayloadLazy'
  | 'persistRecentAttachmentsLazy'
  | 'mergeRecentsWithCacheLazy'
>;

let loadedMod: LazyOmniboxModule | null = null;
let loadingMod: Promise<LazyOmniboxModule> | null = null;

export function registerOmniboxModule(mod: LazyOmniboxModule): void {
  loadedMod = mod;
}

export function getLoadedOmniboxModule(): LazyOmniboxModule | null {
  return loadedMod;
}

export function loadOmniboxModule(): Promise<LazyOmniboxModule> {
  if (loadedMod) return Promise.resolve(loadedMod);
  if (!loadingMod) {
    const p = import('./omnibox').then(
      (m) => { loadedMod = m; return m; },
      (e: unknown) => { if (loadingMod === p) loadingMod = null; throw e; },
    );
    loadingMod = p;
  }
  return loadingMod;
}

export function mountLazyWorkbenchOmnibox(hostEl: HTMLElement, opts: WorkbenchOmniboxOptions): MountedWorkbenchOmnibox {
  if (loadedMod) return loadedMod.mountWorkbenchOmnibox(hostEl, opts);
  defineOmnibox();
  defineIcon();
  const doc = hostEl.ownerDocument;
  const target = computed(() =>
    opts.composer && !opts.composer.value && !opts.composerPending?.value
      ? OMNI_TARGET
      : resolveOmniboxTarget(opts.thread.value, opts.chipDismissed.value, opts.task?.value ?? '', opts.taskThreadId?.value ?? null),
  );
  const wrap = doc.createElement('div'), ds = wrap.dataset;
  const setDs = (k: string, v?: string | null): void => { if (v) ds[k] = v; else delete ds[k]; };
  wrap.className = 'imp-wb-omnibox';
  ds['widget'] = 'workbench.omnibox';
  const box = doc.createElement('imp-omnibox') as ImpOmnibox;
  box.id = 'workbench-omnibox';
  box.mode = 'dock';
  box.dataset['preserveDraft'] = 'true';
  box.value = '';
  box.setAttribute('aria-label', 'Omnibox');
  wrap.append(box);
  hostEl.replaceChildren(wrap);

  const stubAc = new AbortController(), sig = stubAc.signal;
  if (opts.signal.aborted) stubAc.abort();
  else {
    opts.signal.addEventListener('abort', () => stubAc.abort(), { once: true, signal: sig });
    bindOmniboxHost({ dispatcher: opts.dispatcher, keyEngine: opts.keyEngine, state: opts.state, signal: sig });
  }
  let real: MountedWorkbenchOmnibox | null = null;
  let upgrading: Promise<MountedWorkbenchOmnibox | null> | null = null;
  let wantPrefetch = false, wantAttachClick = false;
  let pendSub: { id?: string; value?: string; sourceView?: string; goFallback?: boolean } | null = null;
  const pendFiles: File[] = [];
  const queue: Array<(m: MountedWorkbenchOmnibox) => void> = [];

  const bar = box.querySelector<HTMLElement>('[data-part="bar"]');
  const inpEl = bar?.querySelector<HTMLElement>('[data-part="input"]') ?? null;
  let attachBtn: HTMLButtonElement | null = null;
  if (bar && inpEl && inpEl.parentElement === bar && opts.attachmentSources) {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-wb-attach-btn';
    btn.dataset['part'] = 'attach';
    for (const [k, v] of [['label', 'Attach file or source'], ['haspopup', 'dialog'], ['expanded', 'false'], ['controls', 'workbench-omnibox-attach-picker']] as const) btn.setAttribute(`aria-${k}`, v);
    btn.title = 'Attach';
    btn.hidden = true;
    const ic = doc.createElement('imp-icon') as ImpIcon;
    ic.name = hasIcon('paperclip') ? 'paperclip' : 'file';
    ic.size = 'md';
    btn.appendChild(ic);
    bar.insertBefore(btn, inpEl);
    attachBtn = btn;
    btn.addEventListener('pointerenter', () => { void ensure(); }, { signal: sig, passive: true });
    btn.addEventListener('click', (e) => {
      e.preventDefault();
      e.stopPropagation();
      wantAttachClick = true;
      void ensure();
    }, { signal: sig });
  }

  const upgrade = (mod: LazyOmniboxModule): MountedWorkbenchOmnibox | null => {
    if (real || opts.signal.aborted) return real;
    const files = pendFiles.splice(0);
    stubAc.abort();
    real = mod.mountWorkbenchOmnibox(hostEl, { ...opts, existing: { wrap, box, ...(files.length ? { files } : {}) } });
    for (const fn of queue.splice(0)) fn(real);
    if (wantPrefetch) { wantPrefetch = false; real.prefetchAttachmentRecents(); }
    if (wantAttachClick) { wantAttachClick = false; attachBtn?.click(); }
    if (pendSub) {
      const detail = pendSub;
      pendSub = null;
      if (box.dispatchEvent(new CustomEvent('imp-action', { bubbles: true, composed: true, cancelable: true, detail }))) {
        box.value = '';
      }
    }
    return real;
  };
  const ensure = (): Promise<MountedWorkbenchOmnibox | null> => {
    if (real) return Promise.resolve(real);
    if (opts.signal.aborted) return Promise.resolve(null);
    if (!upgrading) {
      const p = loadOmniboxModule().then(upgrade, (e: unknown) => {
        pendSub = null;
        pendFiles.length = 0;
        if (upgrading === p) upgrading = null;
        throw e;
      });
      upgrading = p;
    }
    return upgrading.catch(() => null);
  };

  const mkP = (n: string, tr: OmniboxTrigger): OmniboxProvider => {
    const id = `workbench.omnibox.${n}`;
    const s: OmniboxProvider = { id, triggers: [tr], query: (c) => ensure().then((r) => (r ? box.providers.find((p) => p.id === id && p !== s)?.query(c) ?? [] : [])) };
    return s;
  };
  const stubs = [mkP('slash', '/'), mkP('mentions', '@')];
  let lastExtra: readonly OmniboxProvider[] | null = null;
  let lastCmd: boolean | null = null;
  const stopTarget = effect(() => {
    const t = target.value, ok = opts.omniDraftKey?.value || 'omni';
    const comp = opts.composer ? opts.composer.value : undefined;
    const pend = opts.composer !== undefined && comp === null && !!opts.composerPending?.value;
    const prefill = opts.contextPrefill?.value ?? '', outLen = opts.state.outbox.value.length;
    const ch = opts.defaultChannel?.value || 'main', tl = opts.taskLabel?.value ?? '';
    const drw = !!opts.drawerOpen?.value, vw = opts.view.value;
    const srcs = opts.attachmentSources?.value ?? [], extra = opts.extraProviders?.value ?? [];
    untrack(() => {
      const cmdOnly = opts.composer !== undefined && comp === null && !pend;
      if (lastExtra !== extra || lastCmd !== cmdOnly) { lastExtra = extra; lastCmd = cmdOnly; box.providers = [...(cmdOnly ? [stubs[0]!] : stubs), ...extra]; }
      const dest = cmdOnly ? '' : formatOmniboxDestination(t, ch, tl, prefill);
      const showOmni = drw && (!comp?.targetPageId || vw !== comp.targetPageId);
      const pv = box.value;
      box.target = cmdOnly ? null : resolveOmniboxTargetPill(t, ch, dest, showOmni);
      if (box.value !== pv) box.value = pv;
      setDs('targetDestination', dest || null);
      if (!box.dataset['pageSearch']) box.setAttribute('aria-label', dest ? `Omnibox \u2014 ${dest}` : 'Omnibox');
      ds['composerMode'] = cmdOnly ? 'commands' : 'compose';
      setDs('composerPending', pend ? 'true' : null);
      if (cmdOnly) box.dataset['bareQuery'] = 'true'; else delete box.dataset['bareQuery'];
      const ph = cmdOnly
        ? COMMANDS_PLACEHOLDER
        : (t.kind === 'thread' || t.kind === 'task'
          ? (comp?.detailPlaceholder || THREAD_PLACEHOLDER)
          : (comp?.placeholder || OMNI_PLACEHOLDER));
      if (box.placeholder !== ph) box.placeholder = ph;
      ds['targetKind'] = t.kind;
      ds['targetKey'] = t.kind === 'omni' ? ok : targetKey(t);
      setDs('targetTask', t.kind === 'task' ? t.taskId : null);
      setDs('targetThread', t.kind === 'task' ? t.threadId : null);
      if (attachBtn) {
        const hasAny = srcs.length > 0;
        attachBtn.hidden = !hasAny;
        if (hasAny) {
          const lbl = srcs.length === 1 ? `Attach ${srcs[0]!.label.toLowerCase()}` : 'Attach';
          attachBtn.setAttribute('aria-label', lbl);
          attachBtn.title = lbl;
        }
      }
      if (prefill.length > 0 || outLen > 0) void ensure();
    });
  });
  sig.addEventListener('abort', () => { stopTarget(); pendFiles.length = 0; }, { once: true });

  for (const ev of ['focusin', 'pointerdown', 'keydown', 'input', 'imp-input', 'imp-open-change', 'paste', 'dragenter'] as const) {
    wrap.addEventListener(ev, () => { void ensure(); }, { signal: sig, capture: true, passive: true });
  }
  const canDrop = (): boolean => {
    const c = opts.composer?.peek();
    return Boolean(c ? c.supportsAttachments !== false : opts.composer && opts.composerPending?.peek());
  };
  wrap.addEventListener('dragover', (e: DragEvent) => {
    if (canDrop() && e.dataTransfer?.types.includes('Files')) { e.preventDefault(); void ensure(); }
  }, { signal: sig });
  wrap.addEventListener('drop', (e: DragEvent) => {
    const fs = canDrop() ? e.dataTransfer?.files : null;
    if (fs && fs.length > 0) {
      e.preventDefault();
      pendFiles.push(...Array.from(fs));
      void ensure();
    }
  }, { signal: sig });
  box.addEventListener('imp-action', (e) => {
    const d = (e as CustomEvent<{ id?: string; value?: string; goFallback?: boolean }>).detail;
    if (d?.id === 'clear-target') { e.preventDefault(); if (target.peek().kind !== 'omni') opts.chipDismissed.value = true; return; }
    if (d?.id !== 'submit') return;
    e.preventDefault();
    pendSub = { ...d, sourceView: opts.view.peek() };
    if (opts.composerPending?.peek()) void opts.ensureComposer?.();
    void ensure();
  }, { signal: sig });

  const curKey = (): string => {
    const t = target.peek();
    return t.kind === 'omni' ? (opts.omniDraftKey?.peek() || 'omni') : targetKey(t);
  };
  const defer = (fn: (m: MountedWorkbenchOmnibox) => void, kick = false): void => {
    if (kick && opts.composerPending?.peek()) void opts.ensureComposer?.();
    if (real) fn(real); else { queue.push(fn); void ensure(); }
  };
  return {
    target,
    element: box,
    focus: (sel) => {
      if (real) { real.focus(sel); return; }
      const inp = box.inputElement;
      const was = Boolean(inp && doc.activeElement === inp);
      const v0 = box.value ?? '';
      inp?.focus({ preventScroll: true });
      defer((m) => m.focus(Boolean((sel ?? true) && was && (box.value ?? '') === v0)), true);
    },
    restoreTransientDraft: () => { real?.restoreTransientDraft(); },
    insertMention: (h) => defer((m) => m.insertMention(h), true),
    getMentionFilter: () => (real ? real.getMentionFilter() : 'all'),
    setMentionFilter: (f) => defer((m) => m.setMentionFilter(f)),
    restoreDraft: (t, b, a: readonly OmniboxAttachment[], c?: string) => defer((m) => m.restoreDraft(t, b, a, c), true),
    getDraftValue: () => real ? real.getDraftValue() : (box.value ?? ''),
    getActiveDraftKey: () => real ? real.getActiveDraftKey() : curKey(),
    flushActiveDraft: () => { real?.flushActiveDraft(); },
    activateDraft: (k, f) => defer((m) => m.activateDraft(k, f), true),
    clearDraftOverride: () => { real?.clearDraftOverride(); },
    resetActiveDraft: (k) => { if (real) real.resetActiveDraft(k); else if (k === undefined || k === curKey()) { pendSub = null; pendFiles.length = 0; box.value = ''; } },
    isKeyFocused: (k) => real ? real.isKeyFocused(k) : (curKey() === k && Boolean(box.inputElement && doc.activeElement === box.inputElement)),
    syncRemoteDraft: (k) => defer((m) => m.syncRemoteDraft(k)),
    prefetchAttachmentRecents: () => { if (real) real.prefetchAttachmentRecents(); else wantPrefetch = true; },
    releaseWarmAttachmentPreviews: () => { real?.releaseWarmAttachmentPreviews(); },
    resetAttachmentRecents: () => { wantPrefetch = false; real?.resetAttachmentRecents(); },
  };
}
