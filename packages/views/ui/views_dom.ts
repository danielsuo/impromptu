// packages/views/ui/views_dom.ts — Keyed DOM reconciliation, preserveDom guard, @imp/components, and views.op helpers.
// Zero unsafe HTML sinks, zero inline styles, zero cross-plugin imports.

import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ButtonVariant, type ImpButton, defineButton } from '@imp/components/button';
import { defineCallout } from '@imp/components/callout';
import type { ImpCheckbox } from '@imp/components/checkbox';
import { moveChild } from '@imp/components/element';
import { type IconName, RTL_FLIP_ICONS, defineIcon, hasIcon, renderIconSvg } from '@imp/components/icon';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpPopover } from '@imp/components/popover';
import '@imp/components/popover';
import { anchorCollapsedStickyHeader } from '@imp/components/section';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, type StateCardKind, defineStateCard } from '@imp/components/state_card';
import { defineTabs } from '@imp/components/tabs';
import type { ImpTextarea } from '@imp/components/textarea';
import type { ImpMarkdown } from '@imp/components/markdown';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast';
import { type Dispatcher, createDispatcher, mintClientOpId } from '@imp/core/dispatch';
import { createConfirmSeal, defaultUndoStack } from '@imp/core/doors';
import { isEditableElement } from '@imp/core/focus';
import {
  isPlainObject,
  isProtoKey,
  type NavPinUndo,
  type NodeQuerySpec,
  type QueryResult,
  type ReadonlySignal,
  type TableQuerySpec,
  type UiDocument,
  type UiPatch,
  type UiState,
} from '@imp/core/mount';
import { getDefaultImpClient } from '@imp/core/host/client';
import { effect, untrack } from '@imp/core/reactive';
import { type CommitBadge, type OpProbeResult, type OutboxActionExecutor, type OutboxEntry, type TransportCommitResult, collectParkedOpIds } from '@imp/core/state';
import type { ViewsHub } from './views_api.js';
import type { ViewClassRecord, ViewsDegradedStore } from './views_types.js';
import {
  ERR_OFFLINE, ERR_OFFLINE_ONE_WAY, ERR_TAINT_BLOCKED, ViewsApiError, formatErrorMessage, isAbortError, isLiveInstance,
  isProjectedPageInstance, isViewConflictError, parseViewsOp, viewErrorStatus, viewsTempId,
} from './views_model.js';
import {
  type JsonValue, type PageNavMode, type ViewClassGetResp, type ViewInstanceCreateReq, type ViewInstanceDeleteReq,
  type ViewInstanceMoveReq, type ViewInstanceRecord, type ViewRenderReq, type ViewRenderResp, type ViewsDirectStoreOptions, type ViewsHttpClient, type ViewsOpKind,
  type ViewsOutboxState, type ViewsWidgetHost,
  CACHEABLE_SOURCES, execDirectViewsOp, isClassRenderCacheable, isDirectStoreMode, nonCacheableRenders, resolveDirectTransport, v1Path,
} from './views_types.js';

export async function probeDirectOp(
  client: ViewsHttpClient,
  sid: string,
  opId: string,
  sig: AbortSignal,
  host?: ViewsDirectStoreOptions,
): Promise<OpProbeResult | null> {
  const tr = resolveDirectTransport(host);
  if (tr?.probeOp) return tr.probeOp(sid, opId, sig).catch(() => null);
  try {
    const r = await client.fetch(v1Path(client, sid, `ops/${encodeURIComponent(opId)}`, host), { signal: sig });
    if (r.status === 404) return { status: 'not_found', committed: false };
    const raw = await r.json().catch(() => null);
    if (r.status === 409 && isPlainObject(raw) && raw['code'] === 'E_OP_UNKNOWN') {
      return { status: 'unknown', committed: false, code: 'E_OP_UNKNOWN', ...(typeof raw['error'] === 'string' && { error: raw['error'] }) };
    }
    if (!r.ok || !isPlainObject(raw)) return null;
    const rec = isPlainObject(raw['record']) ? raw['record'] : raw;
    const st = rec['status'] === 'pending' || rec['status'] === 'committed' || rec['status'] === 'rejected' ? rec['status'] : 'unknown';
    return {
      status: st,
      committed: st === 'committed',
      ...(typeof rec['seq'] === 'number' && { headSeq: rec['seq'] }),
      ...(typeof rec['head_seq'] === 'number' && { headSeq: rec['head_seq'] }),
      ...(typeof rec['boot_id'] === 'string' && { bootId: rec['boot_id'] }),
      ...(typeof rec['code'] === 'string' && { code: rec['code'] }),
      ...(typeof rec['error'] === 'string' && { error: rec['error'] }),
      ...(rec['outcome'] !== undefined && { outcome: rec['outcome'] as JsonValue }),
    };
  } catch {
    return null;
  }
}

const keySeg = (k: string, pfx: string): string => {
  if (!k.startsWith(pfx)) return '';
  const i = k.indexOf(':', pfx.length);
  return i > pfx.length ? k.slice(pfx.length, i) : '';
};

export function isRenderEntryCacheable(
  key: string,
  res: unknown,
  classes: readonly ViewClassRecord[],
  instances: readonly ViewInstanceRecord[],
  details: Readonly<Record<string, ViewClassGetResp>>,
  req?: ViewRenderReq,
): boolean {
  if (!isPlainObject(res) || nonCacheableRenders.has(res)) return false;
  if (res['paradigm'] === 'imp.frame@1' || res['tainted'] === true || res['frozen'] === true) return false;
  const doc = isPlainObject(res['ui_document']) ? res['ui_document'] : null;
  if (doc) {
    if (isPlainObject(doc['capabilities']) && doc['capabilities']['tainted'] === true) return false;
    if (doc['queries'] !== undefined) {
      if (!isPlainObject(doc['queries'])) return false;
      for (const q of Object.values(doc['queries'])) {
        if (!isPlainObject(q) || typeof q['kind'] !== 'string' || !CACHEABLE_SOURCES.has(q['kind'])) return false;
      }
    }
  }
  const iid = req?.instance_id || keySeg(key, 'i:');
  const inst = iid ? instances.find((r) => r.instance.id === iid)?.instance : undefined;
  if (inst?.detached_snapshot) return false;
  const cid = req?.class_id || inst?.class_id || keySeg(key, 'c:');
  const cr = cid ? classes.find((r) => r.class.id === cid || r.class.slug === cid) : undefined;
  const dr = cid ? details[cid]?.record : undefined;
  if (cr && dr) {
    if (dr.node_version > cr.node_version) return isClassRenderCacheable(dr.class);
    if (cr.node_version > dr.node_version) return isClassRenderCacheable(cr.class);
    return isClassRenderCacheable(cr.class) && isClassRenderCacheable(dr.class);
  }
  return isClassRenderCacheable(cr?.class ?? dr?.class);
}

export function filterCacheableRendered(
  rendered: Readonly<Record<string, ViewRenderResp>>,
  classes: readonly ViewClassRecord[],
  instances: readonly ViewInstanceRecord[],
  details: Readonly<Record<string, ViewClassGetResp>>,
): Record<string, ViewRenderResp> {
  const out: Record<string, ViewRenderResp> = {};
  for (const [k, v] of Object.entries(rendered)) {
    if (isRenderEntryCacheable(k, v, classes, instances, details)) out[k] = v;
  }
  return out;
}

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

export function syncCommitBadge(b: ImpBadge, badge: CommitBadge | null): void {
  b.hidden = !badge;
  if (!badge) { setAttr(b, 'data-commit-state', null); return; }
  setAttr(b, 'tone', badge.tone);
  setAttr(b, 'variant', badge.state === 'review' ? 'soft' : 'outline');
  setAttr(b, 'data-commit-state', badge.state);
  setText(b, badge.label);
}

/** Watches one or more queued `views.op` entries and morphs the working toast on commit, queue/stall, conflict, or failure. */
export function watchViewsOp(opts: {
  readonly outbox: ViewsOutboxState;
  readonly opId: string;
  readonly opIds?: readonly string[];
  readonly toasts: ReturnType<typeof createWorkingToasts>;
  readonly wt: ReturnType<ReturnType<typeof createWorkingToasts>['open']>;
  readonly signal: AbortSignal;
  readonly isOffline: () => boolean;
  readonly done: ToastOptions;
  readonly queuedMessage?: string;
  readonly onAcked?: () => void;
  readonly onParked?: () => void;
  readonly onCancelled?: () => void;
  readonly onConflict?: (msg: string, opId: string) => void;
  readonly onFailed?: (msg: string, opId: string) => void;
}): () => void {
  const { outbox, toasts, signal, done } = opts;
  const ids = opts.opIds?.length ? opts.opIds : [opts.opId], doneSet = getObMaps(outbox).done, sawSent = new Set<string>();
  let active = opts.wt, parkedDone = false, ended = false;
  let stop: (() => void) | null = null;
  const take = () => { const c = active; active = null; return c; };
  const finish = () => { ended = true; stop?.(); };
  stop = effect(() => {
    const list = outbox.outbox.value;
    void outbox.sync.value;
    const off = opts.isOffline();
    if (ended) return;
    if (signal.aborted) { toasts.dismiss(take()); finish(); return; }
    const hits = ids.map((id) => list.find((e) => e.clientOpId === id));
    for (const h of hits) if (h && (h.status === 'inflight' || h.attempts > 0 || h.needsProbe)) sawSent.add(h.clientOpId);
    const bad = hits.find((h) => h?.status === 'conflict') ?? hits.find((h) => h?.status === 'failed' || h?.status === 'unknown');
    if (bad) {
      finish();
      untrack(() => {
        const isCf = bad.status === 'conflict';
        const msg = (isCf ? bad.conflict?.reason : undefined) || bad.error?.message || (isCf ? 'Conflict — needs review' : 'Needs review');
        toasts.settle(take(), { tone: bad.status === 'failed' ? 'danger' : 'warn', message: msg, durationMs: 5000 });
        (isCf ? opts.onConflict : opts.onFailed)?.(msg, bad.clientOpId);
      });
      return;
    }
    const pend = hits.filter((h): h is OutboxEntry => h?.status === 'queued' || h?.status === 'inflight');
    if (pend.length) {
      if (!parkedDone && pend.every((h) => h.status === 'queued')) {
        const parked = off ? null : collectParkedOpIds(list);
        if (off || pend.some((h) => parked!.has(h.clientOpId))) {
          parkedDone = true;
          untrack(() => {
            const msg = opts.queuedMessage ?? (done.message ? `${done.message} (queued)` : 'Queued');
            toasts.settle(take(), { ...done, tone: 'neutral', message: msg, durationMs: done.undo ? 10_000 : 3500 });
            opts.onParked?.();
          });
        }
      }
      return;
    }
    finish();
    untrack(() => {
      if (ids.every((id, i) => hits[i]?.status === 'acked' || doneSet.has(id) || (sawSent.has(id) && !off))) {
        const c = take();
        if (c) toasts.settle(c, done);
        opts.onAcked?.();
      } else {
        toasts.dismiss(take());
        opts.onCancelled?.();
      }
    });
  }, { signal, lane: 'P0' });
  if (ended) stop();
  return finish;
}

/** Awaits a queued `views.op` commit (or offline/parked state when `resolveOnParked` is true), rejecting on conflict/failure/cancel. */
export function awaitViewsOp(
  hub: ViewsHub,
  op: OutboxEntry | null,
  sig: AbortSignal,
  resolveOnParked: boolean,
): Promise<'acked' | 'queued' | 'aborted'> {
  const ob = hub.outbox;
  if (!ob || !op) return Promise.resolve('acked');
  if (sig.aborted) return Promise.resolve('aborted');
  const id = op.clientOpId, doneSet = getObMaps(ob).done;
  return new Promise((resolve, reject) => {
    let sawSent = false, ended = false, stop: (() => void) | null = null;
    const end = (): void => { ended = true; sig.removeEventListener('abort', onAbort); stop?.(); };
    const onAbort = (): void => { if (!ended) { end(); resolve('aborted'); } };
    sig.addEventListener('abort', onAbort, { once: true });
    stop = effect(() => {
      const list = ob.outbox.value;
      void ob.sync.value;
      const off = hub.isOffline();
      if (ended) return;
      const hit = list.find((e) => e.clientOpId === id);
      if (hit && (hit.status === 'inflight' || hit.attempts > 0 || hit.needsProbe)) sawSent = true;
      if (hit && (hit.status === 'queued' || hit.status === 'inflight')) {
        if (resolveOnParked && hit.status === 'queued' && (off || collectParkedOpIds(list).has(id))) {
          end(); resolve('queued');
        }
        return;
      }
      end();
      if (hit?.status === 'conflict') {
        reject(new ViewsApiError('E_CAS_CONFLICT', hit.conflict?.reason || hit.error?.message || 'Conflict — needs review'));
      } else if (hit?.status === 'failed' || hit?.status === 'unknown') {
        reject(new ViewsApiError(hit.status === 'unknown' ? 'E_OP_UNKNOWN' : 'E_VIEW_OP_FAILED', hit.error?.message || 'Needs review'));
      } else if (hit?.status === 'acked' || doneSet.has(id) || (sawSent && !off)) {
        resolve('acked');
      } else {
        reject(new ViewsApiError('E_CANCELLED', 'Cancelled'));
      }
    }, { signal: sig, lane: 'P0' });
    if (ended) stop();
  });
}

/** Drops candidate `dependsOn` entries that already reach `root` so coalesced moves stay acyclic. */
export function filterAcyclicDeps(list: readonly OutboxEntry[], root: string, deps: readonly string[]): string[] {
  const byId = new Map(list.map((e) => [e.clientOpId, e.dependsOn]));
  const hits = (id: string, seen = new Set<string>()): boolean =>
    id === root || (!seen.has(id) && (seen.add(id), (byId.get(id) ?? []).some((x) => hits(x, seen))));
  return deps.filter((d) => !hits(d));
}

/** Enqueues a reversible `views.op` with a 0 ms working toast and morphing settle/queued/conflict lifecycle. */
export async function queueViewsOp(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly pending: string;
  readonly enqueue: () => Promise<OutboxEntry | null>;
  readonly done: (op: OutboxEntry) => ToastOptions;
  readonly queuedMessage?: string;
  readonly toasts?: ReturnType<typeof createWorkingToasts>;
  readonly onAcked?: () => void;
  readonly onConflict?: (msg: string) => void;
  readonly onFailed?: (msg: string) => void;
}): Promise<OutboxEntry | null> {
  const { doc, hub, signal } = opts;
  const ob = hub.outbox;
  if (!ob || signal.aborted) return null;
  const toasts = opts.toasts ?? createWorkingToasts(doc, signal);
  const wt = toasts.open(opts.pending);
  try {
    const op = await opts.enqueue();
    if (!op || signal.aborted) { toasts.dismiss(wt); return null; }
    watchViewsOp({
      outbox: ob, opId: op.clientOpId, toasts, wt, signal, isOffline: hub.isOffline,
      done: opts.done(op),
      ...(opts.queuedMessage && { queuedMessage: opts.queuedMessage }),
      ...(opts.onAcked && { onAcked: opts.onAcked }),
      ...(opts.onConflict && { onConflict: opts.onConflict }),
      ...(opts.onFailed && { onFailed: opts.onFailed }),
    });
    return op;
  } catch (err) {
    if (signal.aborted || isAbortError(err) || viewErrorStatus(err) === 401) { toasts.dismiss(wt); return null; }
    const msg = formatErrorMessage(err);
    const tone = (err as { code?: string })?.code === ERR_TAINT_BLOCKED || isViewConflictError(err) ? 'warn' : 'danger';
    toasts.settle(wt, { tone, message: msg, durationMs: 5000 });
    opts.onFailed?.(msg);
    return null;
  }
}

export const isOfflineNow = (state: UiState, doc?: Document): boolean =>
  state.sync?.peek().phase === 'offline' || (doc?.defaultView?.navigator ?? globalThis.navigator)?.onLine === false;

export interface ViewsOpListener {
  onCommitted(storeId: string, entry: OutboxEntry, op: ReturnType<typeof parseViewsOp>, body: Record<string, unknown>): void;
  onConflict(storeId: string, entry: OutboxEntry): void;
}
const outboxMaps = new WeakMap<object, { readonly ids: Map<string, string>; readonly vers: Map<string, number>; readonly done: Set<string> }>();
export const opListeners = new Set<ViewsOpListener>();
export const getObMaps = (st: object | null) => {
  if (!st) return { ids: new Map<string, string>(), vers: new Map<string, number>(), done: new Set<string>() };
  let m = outboxMaps.get(st);
  if (!m) outboxMaps.set(st, m = { ids: new Map(), vers: new Map(), done: new Set() });
  return m;
};

export function resolveViewsOutbox(state: UiState | undefined, host?: ViewsWidgetHost): ViewsOutboxState | null {
  for (const cand of [host?.state, state]) {
    const r = cand as unknown as Record<string, unknown> | undefined;
    if (r && typeof r['enqueue'] === 'function' && isPlainObject(r['outbox']) && typeof r['outbox']['peek'] === 'function' && isPlainObject(r['sync']) && typeof r['sync']['peek'] === 'function') {
      return cand as unknown as ViewsOutboxState;
    }
  }
  return null;
}

const enc = encodeURIComponent;
const storeUrl = (path: string, storeId: string): string =>
  storeId && storeId !== 'default' ? `${path}?store_id=${enc(storeId)}` : path;
const viewsOpPath = (op: ViewsOpKind, id: string): string => {
  const [g, a] = op.split('.') as [string, string];
  const seg = ({ inst: 'instances', ann: 'annotations', sf: 'saved-filters' } as Record<string, string>)[g] ?? 'records';
  return a === 'create' || a === 'save' ? `/api/views/${seg}` : `/api/views/${seg}/${enc(id)}${a === 'update' ? '' : `/${a}`}`;
};
const extractCreatedInstId = (raw: unknown): string => {
  if (!isPlainObject(raw)) return '';
  if (Array.isArray(raw['nodes'])) {
    for (const n of raw['nodes']) {
      if (isPlainObject(n) && typeof n['id'] === 'string' && n['id'].startsWith('vi_')) return n['id'];
    }
  }
  const i = isPlainObject(raw['instance']) ? raw['instance'] : isPlainObject(raw['record']) && isPlainObject(raw['record']['instance']) ? raw['record']['instance'] : null;
  return typeof i?.['id'] === 'string' ? i['id'] : (typeof raw['instance_id'] === 'string' ? raw['instance_id'] : '');
};

async function resolveChainedId(client: ViewsHttpClient, sid: string, id: string, op: string | undefined, m: Map<string, string>, sig: AbortSignal, host?: ViewsWidgetHost): Promise<string> {
  const hit = m.get(id);
  if (hit || !op || !id.startsWith('vi_pending_')) return hit ?? id;
  if (isDirectStoreMode(client, host)) {
    const probed = await probeDirectOp(client, sid, op, sig, host);
    const real = probed?.outcome ? extractCreatedInstId(probed.outcome) : '';
    if (real) { m.set(id, real); return real; }
    return id;
  }
  try {
    const r = await client.fetch(storeUrl(`/api/ops/${enc(op)}`, sid), { signal: sig });
    const real = r.ok ? extractCreatedInstId(((await r.json().catch(() => null)) as Record<string, unknown> | null)?.['outcome']) : '';
    if (real) { m.set(id, real); return real; }
  } catch { /* fallback */ }
  return id;
}

/** Outbox executor for `'views.op'` (wired lazily from `index.ts` and `views_api.ts`). */
export const execViewsOp = async (
  host: ViewsWidgetHost | undefined,
  entry: OutboxEntry,
  ctx: Parameters<OutboxActionExecutor>[1],
): Promise<TransportCommitResult> => {
  const st = resolveViewsOutbox(host?.state, host);
  if (st && isOfflineNow(st as unknown as UiState, host?.document)) return { ok: false, kind: 'network', message: 'Offline', sent: false };
  const p = parseViewsOp(entry);
  if (!p) return { ok: false, kind: 'validation', message: 'Invalid views.op payload', sent: false };
  const client = host?.client ?? getDefaultImpClient(), { ids: idMap, vers: verMap, done: doneSet } = getObMaps(st);
  const directMode = isDirectStoreMode(client, host);
  const sub = (id: string) => resolveChainedId(client, ctx.storeId, id, p.chainFromOp, idMap, ctx.signal, host);
  const tid = await sub(p.targetId), body: Record<string, JsonValue> = { ...p.body };
  if (p.op.startsWith('inst.') && p.op !== 'inst.create') {
    body['instance_id'] = tid;
    if (tid !== p.targetId && body['expected_version'] === 0) delete body['expected_version'];
    const kv = entry.dependsOn.length ? verMap.get(tid) : undefined;
    if (kv !== undefined && typeof body['expected_version'] === 'number' && kv > body['expected_version']) body['expected_version'] = kv;
  } else for (const k of ['instance_id', 'clone_from_instance_id']) {
    const v = body[k];
    if (typeof v === 'string' && v.startsWith('vi_pending_')) body[k] = await sub(v);
  }
  if (directMode) {
    const { result, payload: res } = await execDirectViewsOp({
      client, storeId: ctx.storeId, signal: ctx.signal, clientOpId: entry.clientOpId, createdAt: entry.createdAt, host,
      mkErr: (code, msg, status) => Object.assign(new ViewsApiError(code, msg), status ? { status } : {}),
    }, p.op, tid, body);
    if (result.ok) {
      if (doneSet.size > 256) doneSet.clear();
      doneSet.add(entry.clientOpId);
      if (p.op.startsWith('inst.')) {
        const real = p.op === 'inst.create' ? extractCreatedInstId(res) : tid, rec = isPlainObject(res['record']) ? res['record'] : res;
        if (p.op === 'inst.create' && real && real !== p.targetId) idMap.set(p.targetId, real);
        if (real && typeof rec['node_version'] === 'number') verMap.set(real, rec['node_version']);
      }
      if (!ctx.signal.aborted) for (const l of [...opListeners]) l.onCommitted(ctx.storeId, entry, p, res);
    } else if (result.kind === 'precondition' && !ctx.signal.aborted) {
      for (const l of [...opListeners]) l.onConflict(ctx.storeId, entry);
    }
    return result;
  }
  let resp: Response;
  try {
    resp = await client.fetch(storeUrl(viewsOpPath(p.op, tid), ctx.storeId), {
      method: 'POST', headers: { 'content-type': 'application/json', 'Idempotency-Key': entry.clientOpId },
      body: JSON.stringify(body), signal: ctx.signal,
    });
  } catch (err) { return { ok: false, kind: 'network', message: formatErrorMessage(err), sent: true }; }
  const raw = await resp.json().catch(() => ({})), res = isPlainObject(raw) ? raw : {};
  if (ctx.signal.aborted || resp.status === 202) return { ok: false, kind: 'network', message: String(res['error'] || 'Pending'), sent: true };
  if (resp.ok) {
    if (doneSet.size > 256) doneSet.clear();
    doneSet.add(entry.clientOpId);
    if (p.op.startsWith('inst.')) {
      const real = p.op === 'inst.create' ? extractCreatedInstId(res) : tid, rec = isPlainObject(res['record']) ? res['record'] : res;
      if (p.op === 'inst.create' && real && real !== p.targetId) idMap.set(p.targetId, real);
      if (real && typeof rec['node_version'] === 'number') verMap.set(real, rec['node_version']);
    }
    for (const l of [...opListeners]) l.onCommitted(ctx.storeId, entry, p, res);
    return { ok: true, headSeq: typeof res['seq'] === 'number' ? res['seq'] : 0, clientOpId: entry.clientOpId, ...(typeof res['deduped'] === 'boolean' && { deduped: res['deduped'] }) };
  }
  const msg = typeof res['error'] === 'string' && res['error'].trim() ? res['error'].trim() : `Views HTTP ${resp.status}`;
  const code = typeof res['code'] === 'string' ? res['code'] : undefined, base = { ok: false as const, ...(code && { code }), message: msg, sent: true };
  if (resp.status === 409) {
    if (code === 'E_OP_UNKNOWN') return { ...base, kind: 'unknown' };
    if (code === 'E_IDEMPOTENCY_MISMATCH') return { ...base, kind: 'idempotency' };
    const mVer = typeof res['server_version'] === 'number' ? res['server_version'] : Number(/\bgot (\d+)/.exec(msg)?.[1] ?? 0);
    for (const l of [...opListeners]) l.onConflict(ctx.storeId, entry);
    return { ...base, kind: 'precondition', code: 'E_CAS_CONFLICT', serverVersion: Number.isFinite(mVer) ? mVer : 0 };
  }
  const kind = resp.status === 401 ? 'auth_required' : code === 'E_OP_UNKNOWN' ? 'unknown' : resp.status === 403 ? 'permission' : resp.status === 400 || resp.status === 404 || resp.status === 422 ? 'validation' : 'network';
  const ra = kind === 'network' ? resp.headers?.get?.('retry-after') : null;
  const ms = ra ? Math.min(300_000, Math.max(250, Math.trunc(Number(ra) * 1000) || 0)) : 0;
  return { ...base, kind, ...(ms > 0 && { retryAfterMs: ms }) };
};

const OFFLINE_NAV_MSG = 'Unavailable offline. Reconnect to update page navigation.';

/** Promotes a Store-backed View Class (or reuses its live page instance) to `page_nav = "primary"` and returns its Undo. */
export async function promoteViewToNav(
  hub: ViewsHub,
  host: ViewsWidgetHost | undefined,
  opts: { readonly classId: string; readonly pageSlug: string; readonly workbenchId: string },
  sig: AbortSignal,
): Promise<NavPinUndo> {
  if (!hub.outbox && hub.isOffline()) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
  const existing = hub.snapshot.peek().instances.find((r) =>
    isLiveInstance(r) && !isProjectedPageInstance(r) && !r.instance.detached_snapshot
    && r.instance.class_id === opts.classId && r.instance.surface === 'page'
    && r.instance.placement.page_slug === opts.pageSlug);
  const latestOf = (rec: ViewInstanceRecord): ViewInstanceRecord => {
    const rid = hub.resolveInstanceId(rec.instance.id);
    return hub.snapshot.peek().instances.find((r) => r.instance.id === rid || r.instance.id === rec.instance.id) ?? rec;
  };
  const syncPages = async (s: AbortSignal): Promise<void> => {
    if (s.aborted || (hub.outbox && hub.isOffline())) return;
    await host?.refreshPages?.();
  };
  const runOrThrow = async <T>(fn: () => Promise<T>): Promise<T> => {
    try { return await fn(); } catch (err) { if (isViewConflictError(err)) void hub.refresh({ force: true }); throw err; }
  };
  if (existing) {
    const prevNav: PageNavMode = existing.instance.placement.page_nav ?? 'none';
    let cur = existing, op: OutboxEntry | null = null;
    if (prevNav === 'none') {
      const req: ViewInstanceMoveReq = { instance_id: existing.instance.id, expected_version: existing.node_version, surface: 'page', page_slug: opts.pageSlug, page_nav: 'primary' };
      if (hub.outbox) {
        op = await hub.enqueueMove(req, `Pin ${opts.pageSlug} to nav`);
        if (await awaitViewsOp(hub, op, sig, false) !== 'acked') return async () => {};
      } else { cur = (await runOrThrow(() => hub.api.moveInstance(req, sig))).record; hub.upsertInstance(cur); }
    } else if (hub.outbox) {
      const sid = hub.getStoreId(), rid = hub.resolveInstanceId(existing.instance.id);
      const pend = [...hub.outbox.outbox.peek()].reverse().find((e) => {
        if (e.storeId !== sid || (e.status !== 'queued' && e.status !== 'inflight')) return false;
        const p = parseViewsOp(e);
        return Boolean(p && (p.targetId === existing.instance.id || hub.resolveInstanceId(p.targetId) === rid));
      });
      if (pend && await awaitViewsOp(hub, pend, sig, false) !== 'acked') return async () => {};
    }
    await syncPages(sig);
    return async (usig) => {
      if (prevNav !== 'none') return;
      if (op && await hub.cancelPendingOp(op.clientOpId, false)) { await syncPages(usig); return; }
      if (!hub.outbox && hub.isOffline()) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
      const l = latestOf(cur);
      const req: ViewInstanceMoveReq = { instance_id: l.instance.id, expected_version: l.node_version, surface: 'page', page_slug: opts.pageSlug, page_nav: prevNav };
      if (hub.outbox) {
        const uOp = await hub.enqueueMove(req, `Unpin ${opts.pageSlug}`);
        if (await awaitViewsOp(hub, uOp, usig, true) !== 'acked') return;
      } else hub.upsertInstance((await hub.api.moveInstance(req, usig)).record);
      await syncPages(usig);
    };
  }
  const order = hub.snapshot.peek().instances.filter(isLiveInstance).length;
  const req: ViewInstanceCreateReq = {
    class_id: opts.classId, workbench_id: opts.workbenchId, surface: 'page',
    page_slug: opts.pageSlug, page_nav: 'primary', order,
  };
  let created: ViewInstanceRecord, op: OutboxEntry | null = null;
  if (hub.outbox) {
    const opId = mintClientOpId(), cls = hub.snapshot.peek().classes.find((c) => c.class.id === opts.classId);
    created = {
      node_version: 0, owner: '', updated_at_ms: Date.now(),
      instance: {
        id: viewsTempId('vi_pending_', opId), class_id: opts.classId, upgrade_policy: 'follow_latest',
        param_values: {}, filter_state: {}, surface: 'page', lifecycle: 'constructing',
        placement: { workbench_id: opts.workbenchId, order, page_slug: opts.pageSlug, page_nav: 'primary', size_slot: cls?.class.default_size_slot ?? 'md', pinned: true },
      },
    };
    op = await hub.enqueueCreate(req, created, `Pin ${opts.pageSlug} to nav`, opId);
    if (await awaitViewsOp(hub, op, sig, false) !== 'acked') return async () => {};
  } else {
    created = await runOrThrow(() => hub.api.createInstance(req, sig));
    hub.upsertInstance(created);
  }
  const undo: NavPinUndo = async (usig) => {
    if (op && await hub.cancelPendingOp(op.clientOpId, true)) { await syncPages(usig); return; }
    if (!hub.outbox && hub.isOffline()) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
    const l = latestOf(created);
    if (l.instance.lifecycle === 'closed') return;
    const dReq: ViewInstanceDeleteReq = { instance_id: l.instance.id, expected_version: l.node_version, force_close: true };
    if (hub.outbox) {
      const uOp = await hub.enqueueDelete(dReq, l, `Unpin ${opts.pageSlug}`);
      if (await awaitViewsOp(hub, uOp, usig, true) !== 'acked') return;
    } else {
      const del = await hub.api.deleteInstance(dReq, usig);
      hub.upsertInstance(del.record);
      if (del.record.instance.lifecycle === 'closed') hub.purgeDeletedArtifacts?.({ instanceIds: [del.record.instance.id] });
    }
    await syncPages(usig);
  };
  try { await syncPages(sig); } catch (err) {
    if (!sig.aborted) { try { await undo(sig); } catch { /* rollback */ } }
    throw err;
  }
  return undo;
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
  d.dataset['impStickySection'] = '1';
  const sum = el(doc, 'summary', 'imp-section-sticky-head', label);
  sum.dataset['impStickyHead'] = '1';
  sum.dataset['impStickyCollapsed'] = open ? 'false' : 'true';
  d.addEventListener('toggle', () => {
    if (!d.open) anchorCollapsedStickyHeader(sum);
    sum.dataset['impStickyCollapsed'] = d.open ? 'false' : 'true';
    d.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: d.open } }));
  });
  d.append(sum, ...kids);
  return d;
}

/** Opts mounted declarative `<imp-section>`s into sticky headers on scrollable `views.host`/`views.page` surfaces. */
export function enableDocStickySections(box: HTMLElement): void {
  if (box.dataset?.['vwStickyDocs'] !== 'true') return;
  let changed = false;
  for (const s of box.querySelectorAll<HTMLElement>('imp-section')) {
    if (s.getAttribute('sticky') !== 'false' && !s.hasAttribute('sticky')) {
      s.setAttribute('sticky', '');
      changed = true;
    }
  }
  if (changed && typeof CustomEvent === 'function' && typeof box.dispatchEvent === 'function') {
    box.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: true } }));
  }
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

const SCALAR_DISPLAY_PROPS = new Set(['title', 'subtitle', 'text', 'label', 'badge', 'markdown', 'value']);
const ROW_REF_RE = /^(?:item|form\.selected|(?:form\.src_[^.]+|query\.[^.]+)\.\d+)\.(.+)$/;

/** Unwraps a single-key serde `Custom(String)` variant (`{ custom: "..." }`) to its string label. */
export const unwrapCustomVariant = (v: unknown): string | undefined =>
  isPlainObject(v) && Object.getOwnPropertyNames(v).length === 1 && Object.hasOwn(v, 'custom') && typeof v['custom'] === 'string'
    ? v['custom']
    : undefined;

export const hasSnapshotFormSources = (doc: UiDocument): boolean =>
  Object.keys(doc.form ?? {}).some((k) => k.startsWith('src_') && !isProtoKey(k));

/** Collects row-relative scalar display paths safe for `{ custom: string }` unwrapping. */
export function collectCustomDisplayPaths(doc: UiDocument): readonly string[] {
  const cands = new Set<string>(), keepParents = new Set<string>(['body']), keepSub = new Set<string>();
  let keepAll = false;
  const addParents = (p: string): void => {
    for (let i = p.indexOf('.'); i > 0; i = p.indexOf('.', i + 1)) keepParents.add(p.slice(0, i));
  };
  const scanRefs = (v: unknown, lock: boolean, scalar = false, d = 0): void => {
    if (d > 20) return;
    if (Array.isArray(v)) { for (const x of v) scanRefs(x, lock, false, d + 1); return; }
    if (!isPlainObject(v)) return;
    const ref = v['$ref'];
    if (typeof ref === 'string') {
      if (lock && (ref === 'item' || ref === 'form.selected')) { keepAll = true; return; }
      const p = ROW_REF_RE.exec(ref)?.[1];
      if (p) {
        addParents(p);
        if (lock) keepSub.add(p);
        else if (scalar && v['format'] === undefined) cands.add(p);
      }
    }
    const childLock = lock || v['$fn'] === 'get';
    for (const x of Object.values(v)) scanRefs(x, childLock, false, d + 1);
  };
  const walk = (n: unknown, d = 0): void => {
    if (!isPlainObject(n) || d > 20) return;
    const props = n['props'];
    if (isPlainObject(props)) {
      if (n['tag'] === 'imp-table' && Array.isArray(props['columns'])) {
        for (const col of props['columns']) {
          if (!isPlainObject(col)) continue;
          const f = typeof col['field'] === 'string' ? col['field'] : typeof col['id'] === 'string' ? col['id'] : '';
          if (!f) continue;
          addParents(f);
          if (col['editable'] === true) keepSub.add(f);
          else if (col['format'] === undefined) cands.add(f);
        }
      }
      for (const [k, v] of Object.entries(props)) scanRefs(v, false, SCALAR_DISPLAY_PROPS.has(k));
    }
    scanRefs(n['when'], true);
    scanRefs(n['on'], true);
    if (isPlainObject(n['each'])) walk(n['each']['template'], d + 1);
    if (Array.isArray(n['children'])) for (const c of n['children']) walk(c, d + 1);
  };
  if (Array.isArray(doc.commands)) for (const c of doc.commands) if (isPlainObject(c)) scanRefs(c['op'], true);
  walk(doc.root);
  if (Array.isArray(doc.nodes)) for (const n of doc.nodes) walk(n);
  if (keepAll || !cands.size) return [];
  const out: string[] = [];
  for (const p of cands) {
    if (keepParents.has(p) || keepSub.has(p)) continue;
    const segs = p.split('.');
    if (segs.some((s) => !s || isProtoKey(s))) continue;
    let locked = false;
    for (let i = p.indexOf('.'); i > 0; i = p.indexOf('.', i + 1)) {
      if (keepSub.has(p.slice(0, i))) { locked = true; break; }
    }
    if (!locked) out.push(p);
  }
  return out;
}

const clonePlain = (o: Record<string, unknown>): Record<string, unknown> =>
  Object.assign(Object.getPrototypeOf(o) === null ? Object.create(null) : {}, o) as Record<string, unknown>;

function unwrapAtSegs(obj: Record<string, unknown>, segs: readonly string[], i: number): Record<string, unknown> {
  const k = segs[i]!;
  if (!k || isProtoKey(k) || !Object.hasOwn(obj, k)) return obj;
  const cur = obj[k];
  const next = i + 1 === segs.length
    ? unwrapCustomVariant(cur)
    : isPlainObject(cur) ? unwrapAtSegs(cur, segs, i + 1) : undefined;
  if (next === undefined || next === cur) return obj;
  const copy = clonePlain(obj);
  copy[k] = next;
  return copy;
}

function normalizeCustomRows<T>(rows: readonly T[], paths: readonly string[]): readonly T[] {
  if (!paths.length || !rows.length) return rows;
  const split = paths.map((p) => p.split('.'));
  let out: T[] | null = null;
  for (let i = 0; i < rows.length; i++) {
    const raw = rows[i]!;
    if (!isPlainObject(raw)) { if (out) out.push(raw); continue; }
    let cur: Record<string, unknown> = raw;
    for (let j = 0; j < paths.length; j++) {
      const p = paths[j]!, segs = split[j]!;
      cur = segs.length > 1 && Object.hasOwn(cur, p) ? unwrapAtSegs(cur, [p], 0) : unwrapAtSegs(cur, segs, 0);
    }
    if (cur !== raw) { out ??= rows.slice(0, i); out.push(cur as unknown as T); }
    else if (out) out.push(raw);
  }
  return out ?? rows;
}

/** Unwraps `{ custom: string }` at `paths` inside `form.src_*` snapshot rows (zero-copy when unchanged). */
export function normalizeDocCustomSnapshots(doc: UiDocument, paths: readonly string[]): UiDocument {
  if (!paths.length || !doc.form) return doc;
  let form: Record<string, NonNullable<UiDocument['form']>[string]> | null = null;
  for (const [k, f] of Object.entries(doc.form)) {
    if (!k.startsWith('src_') || isProtoKey(k) || !Array.isArray(f.default)) continue;
    const rows = normalizeCustomRows(f.default, paths);
    if (rows !== f.default) {
      form ??= { ...doc.form };
      form[k] = { ...f, default: rows as JsonValue };
    }
  }
  return form ? { ...doc, form } : doc;
}

const subQuery = (
  src: ReadonlySignal<QueryResult>, sig?: AbortSignal, paths?: readonly string[],
): ReadonlySignal<QueryResult> & { subscribe(fn: () => void): () => void } => {
  let lastIn: QueryResult | undefined, lastOut: QueryResult | undefined;
  const map = (r: QueryResult): QueryResult => {
    if (!paths?.length) return r;
    if (r === lastIn) return lastOut!;
    const items = normalizeCustomRows(r.items, paths);
    lastIn = r;
    return (lastOut = items === r.items ? r : { ...r, items });
  };
  return {
    get value() { return map(src.value); }, peek: () => map(src.peek()),
    subscribe(fn) {
      let first = true;
      const stop = effect(() => { void src.value; if (first) first = false; else fn(); });
      sig?.addEventListener('abort', stop, { once: true });
      return () => { sig?.removeEventListener('abort', stop); stop(); };
    },
  };
};

export function wrapInstanceUiState(
  raw: UiState, pfx: string, isOffline: () => boolean, displayPaths?: readonly string[],
): UiState {
  const ms = <S extends { readonly phase: string }>(s: S): S => (isOffline() && s.phase !== 'offline' ? { ...s, phase: 'offline' } : s);
  return Object.freeze<UiState>({
    ...raw,
    ...(raw.sync && { sync: { get value() { return ms(raw.sync!.value); }, peek: () => ms(raw.sync!.peek()) } }),
    ...(raw.query && { query: (s: NodeQuerySpec, o?: { readonly signal?: AbortSignal }) => subQuery(raw.query!(s, o), o?.signal, displayPaths) }),
    ...(raw.queryTable && { queryTable: (s: TableQuerySpec, o?: { readonly signal?: AbortSignal }) => subQuery(raw.queryTable!(s, o), o?.signal, displayPaths) }),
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
  enableDocStickySections(box);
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

function titleizeViewSpace(id: string): string {
  return id.split(/[-_]+/).filter(Boolean).map((p) => p.charAt(0).toUpperCase() + p.slice(1)).join(' ') || id;
}

export function scopedViewKey(storeId: string | undefined, classId: string): string {
  const sid = typeof storeId === 'string' ? storeId.trim() : '';
  return sid ? `${sid}\0${classId}` : classId;
}

export function attachViewSpaceBadge(
  doc: Document,
  rowEl: HTMLElement,
  rec: ViewClassRecord,
  activeSpaceId?: string,
): void {
  const prev = rowEl.querySelector<HTMLElement>('[data-space-badge="true"]');
  if (!rec.isShared && !rec.class.federated_store_badge) {
    prev?.remove();
    delete rowEl.dataset['storeId'];
    return;
  }
  const sid = rec.storeId?.trim() || 'shared';
  rowEl.dataset['storeId'] = sid;
  const label = rec.storeLabel?.trim() || titleizeViewSpace(sid);
  const active = (activeSpaceId ?? '').trim().toLowerCase();
  const b = mkBadge(doc, active === sid ? '👥' : `👥 ${label}`, rec.cached ? 'warn' : 'neutral', 'soft');
  b.className = 'imp-space-badge';
  b.dataset['spaceBadge'] = 'true';
  b.dataset['storeId'] = sid;
  b.setAttribute('aria-label', rec.cached ? `Shared space: ${label} (cached offline)` : `Shared space: ${label}`);
  b.title = rec.cached ? `${label} (cached)` : label;
  if (prev) {
    if (prev.textContent !== b.textContent || prev.getAttribute('tone') !== b.getAttribute('tone')) prev.replaceWith(b);
    return;
  }
  const actions = rowEl.querySelector('.vw-row-actions');
  if (actions) rowEl.insertBefore(b, actions);
  else rowEl.appendChild(b);
}

export function renderViewsDegradedBar(
  doc: Document,
  degradedStores: readonly ViewsDegradedStore[],
): HTMLElement | null {
  if (!degradedStores.length) return null;
  const bar = el(doc, 'div', 'vw-degraded-spaces imp-degraded-spaces');
  bar.dataset['part'] = 'degraded-spaces';
  bar.setAttribute('role', 'status');
  bar.textContent = degradedStores.map((d) => {
    const lbl = d.storeLabel || titleizeViewSpace(d.storeId);
    if (d.status === 'auth_expired') return `${lbl}: session expired`;
    if (d.status === 'revoked') return `${lbl}: access revoked`;
    if (d.status === 'schema_mismatch') return `${lbl}: update required`;
    return `${lbl} offline: showing cached items`;
  }).join(' · ');
  return bar;
}
