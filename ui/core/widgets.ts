// Two-tier WidgetTrust ('first-party' | 'sandboxed') registry & lifecycle host (ui/SPEC.md §8.1).

import { type CommandSpec, type DispatchResult, type Dispatcher, type JsonSchema, defaultDispatcher, validateJsonSchema } from './dispatch';
import { type CapabilityManifest, clampTaintedManifest } from './doors';
import { resolvePaneId } from './focus';
import type { ReadonlySignal, SubscribableSignal } from './key';
import {
  type ChromeSummarySnapshot, type JsonObject, type PluginSyncStatus, type PluginUiState,
  type UiDocument, type UiState, checkCapabilities, checkManifestCeiling, freezeManifest, guardState, hasProtoKey,
  intersectManifests, isPlainObject, isProtoKey, isValidCapability, isValidManifest, mountDocument, sanitizeRecord, validateKeys,
} from './mount';
import type { SyncDeltaOp } from './state';
import type { WebMcpRegistry } from './webmcp/registry';

export type { ChromeSummarySnapshot, PluginSyncStatus, PluginUiState };
export interface ScopedDeltaFilter { readonly prefixes?: readonly string[]; readonly excludePrefixes?: readonly string[]; readonly tags?: readonly string[]; readonly excludeTags?: readonly string[]; readonly tables?: readonly string[]; readonly edgeKinds?: readonly string[]; readonly eventKinds?: readonly string[]; readonly includeResync?: boolean; }
export type ScopedDeltaOp = SyncDeltaOp;
export type ScopedDeltaEvent = { readonly kind: 'delta'; readonly storeId: string; readonly ops: readonly ScopedDeltaOp[] } | { readonly kind: 'resync'; readonly storeId: string; readonly reason: string };
export type SubscribeScopedDelta = (filter: ScopedDeltaFilter, listener: (ev: ScopedDeltaEvent) => void, signal?: AbortSignal) => () => void;

export type WidgetTrust = 'first-party' | 'sandboxed';
export type WidgetMode = 'spec' | 'module' | 'frame';
export type WidgetErrorCode =
  | 'E_INVALID_MANIFEST' | 'E_UNKNOWN_KEY' | 'E_PROTO_KEY' | 'E_TRUST_DENIED' | 'E_CAPABILITY_DENIED'
  | 'E_TAINT_BLOCKED' | 'E_DUPLICATE_WIDGET' | 'E_UNKNOWN_WIDGET' | 'E_INVALID_PARAMS' | 'E_NO_FRAME_HOST' | 'E_MOUNT_FAILED';
export class WidgetError extends Error {
  readonly code: WidgetErrorCode;
  constructor(code: WidgetErrorCode, msg: string = code) { super(msg); this.code = code; }
}
export interface BoundaryOwner { readonly id: string; onError(err: unknown): void; }
export interface ResolvedTheme { readonly id: string; readonly scheme: 'light' | 'dark'; readonly contrast: 'normal' | 'more'; readonly density: number; readonly textScale: number; readonly motionScale: number; readonly reducedMotion: boolean; readonly forcedColors: boolean; }
export interface WidgetManifest {
  readonly schemaVersion: 1; readonly kind: string; readonly title: string;
  readonly description?: string; readonly icon?: string; readonly mode: WidgetMode;
  readonly entry?: string; readonly spec?: UiDocument; readonly capabilities: CapabilityManifest;
  readonly paramsSchema?: JsonSchema; readonly slot?: string; readonly order?: number;
}
export interface WidgetContext {
  readonly paneId: string; readonly params: SubscribableSignal<JsonObject>; readonly state: PluginUiState;
  readonly theme: ReadonlySignal<ResolvedTheme>; readonly owner: BoundaryOwner; readonly signal: AbortSignal;
  readonly chromeSummary?: ReadonlySignal<ChromeSummarySnapshot | null>; readonly subscribeScopedDelta?: SubscribeScopedDelta;
  registerCommand<A = Record<string, unknown>, R = unknown>(spec: CommandSpec<A, R>): void;
  dispatch<R = unknown>(command: string, args?: Record<string, unknown>): Promise<DispatchResult<R>>;
}
export type WidgetFactory = (root: HTMLElement, ctx: WidgetContext) => void | Promise<void>;
export interface SandboxFrameRequest {
  readonly paneId: string; readonly kind: string; readonly trust: WidgetTrust; readonly entry: string;
  readonly params: SubscribableSignal<JsonObject>; readonly state: PluginUiState;
  readonly theme: ReadonlySignal<ResolvedTheme>; readonly capabilities: () => CapabilityManifest;
  readonly owner: BoundaryOwner; readonly signal: AbortSignal;
  readonly dispatch: <R = unknown>(command: string, args?: Record<string, unknown>) => Promise<DispatchResult<R>>;
}
export type SandboxFrameFactory = (root: HTMLElement, req: SandboxFrameRequest) => void | Promise<void>;
export interface RegisterWidgetOptions {
  readonly trust: WidgetTrust; readonly factory?: WidgetFactory; readonly hostManifest?: CapabilityManifest;
  readonly allowFirstParty?: boolean; readonly slot?: string; readonly order?: number;
  readonly replace?: boolean; readonly signal?: AbortSignal;
}
export interface WidgetRecord { readonly manifest: WidgetManifest; readonly trust: WidgetTrust; readonly slot: string; readonly order: number; }
export interface MountWidgetRequest {
  readonly kind: string; readonly paneId: string; readonly root: HTMLElement; readonly signal: AbortSignal;
  readonly params?: JsonObject; readonly manifest?: CapabilityManifest; readonly tainted?: boolean;
  readonly onError?: (err: unknown, paneId: string, kind: string) => void;
}
export interface MountedWidget {
  readonly paneId: string; readonly kind: string; readonly trust: WidgetTrust; readonly mode: WidgetMode;
  capabilities(): CapabilityManifest; isTainted(): boolean; setTainted(tainted: boolean): void;
  setParams(next: JsonObject): void; reload(): Promise<void>; unmount(): void;
}
export interface WidgetRegistryOptions {
  readonly state: UiState; readonly theme: ReadonlySignal<ResolvedTheme>;
  readonly dispatcher?: Dispatcher; readonly webmcp?: WebMcpRegistry;
  readonly frameFactory?: SandboxFrameFactory; readonly allowFirstParty?: boolean;
  readonly isSurfaceTainted?: (el: Element | null) => boolean; readonly onError?: (err: unknown, paneId: string, kind: string) => void;
  readonly chromeSummary?: ReadonlySignal<ChromeSummarySnapshot | null>; readonly subscribeScopedDelta?: SubscribeScopedDelta;
}
export interface WidgetRegistry {
  register(manifest: WidgetManifest, opts: RegisterWidgetOptions): void;
  unregister(kind: string): boolean; has(kind: string): boolean;
  get(kind: string): WidgetRecord | undefined; list(slot?: string): readonly WidgetRecord[];
  mount(req: MountWidgetRequest): Promise<MountedWidget>; reload(kind: string): Promise<number>;
}

const own = Object.hasOwn;
const MK = new Set('schemaVersion kind title description icon mode entry spec capabilities paramsSchema slot order'.split(' '));
const CK = new Set('capabilities reads writes tainted'.split(' '));
const okEntry = (s: unknown): s is string =>
  typeof s === 'string' && s.length > 0 && s.length <= 256 && !/[\x00-\x1f\x7f\\]/.test(s) &&
  !s.startsWith('/') && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s) && s.split('/').every((p) => Boolean(p) && p !== '.' && p !== '..' && !isProtoKey(p));

export function validateWidgetManifest(raw: unknown, trust: WidgetTrust): { readonly ok: true; readonly manifest: WidgetManifest } | { readonly ok: false; readonly code: WidgetErrorCode; readonly message: string } {
  const no = (code: WidgetErrorCode) => ({ ok: false as const, code, message: code });
  if (trust !== 'first-party' && trust !== 'sandboxed') return no('E_TRUST_DENIED');
  if (!isPlainObject(raw)) return no('E_INVALID_MANIFEST');
  const mk = validateKeys(raw, MK); if (mk) return no(mk);
  const [m, cm] = [raw['mode'], raw['capabilities']];
  if (raw['schemaVersion'] !== 1 || typeof raw['kind'] !== 'string' || !/^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$/.test(raw['kind']) || isProtoKey(raw['kind']) ||
      typeof raw['title'] !== 'string' || !raw['title'].trim() || /[\x00-\x1f\x7f]/.test(raw['title']) || (m !== 'spec' && m !== 'module' && m !== 'frame')) return no('E_INVALID_MANIFEST');
  if (trust === 'sandboxed' && m === 'module') return no('E_TRUST_DENIED');
  if ((m === 'frame' ? !okEntry(raw['entry']) : raw['entry'] !== undefined && !okEntry(raw['entry'])) || (m === 'spec' && !isPlainObject(raw['spec'])) ||
      (raw['order'] !== undefined && (typeof raw['order'] !== 'number' || !Number.isFinite(raw['order']))) ||
      (raw['slot'] !== undefined && (typeof raw['slot'] !== 'string' || !raw['slot'] || isProtoKey(raw['slot']))) || !isPlainObject(cm) || !Array.isArray(cm['capabilities'])) return no('E_INVALID_MANIFEST');
  if (raw['paramsSchema'] !== undefined && hasProtoKey(raw['paramsSchema'])) return no('E_PROTO_KEY');
  const ck = validateKeys(cm, CK); if (ck) return no(ck);
  if (cm['capabilities'].some((c) => !isValidCapability(c) || (trust === 'sandboxed' && (/^(?:agent\.spawn|shell|plugin\.action)$|:\*$/.test(c) || (c === 'state.read' && !Array.isArray(cm['reads'])) || (c === 'state.write' && !Array.isArray(cm['writes'])))))) return no('E_CAPABILITY_DENIED');
  for (const k of ['reads', 'writes'] as const) if (cm[k] !== undefined) {
    if (!Array.isArray(cm[k]) || !cm[k].every((s) => typeof s === 'string' && Boolean(s) && !isProtoKey(s))) return no('E_INVALID_MANIFEST');
    if (trust === 'sandboxed' && (cm[k].some((s) => s === '*' || s.endsWith(':*')) || (cm['capabilities'].includes(k === 'reads' ? 'state.read' : 'state.write') && !cm[k].length))) return no('E_CAPABILITY_DENIED');
  }
  if (cm['tainted'] !== undefined && typeof cm['tainted'] !== 'boolean') return no('E_INVALID_MANIFEST');
  const b = cm as unknown as CapabilityManifest;
  return { ok: true, manifest: Object.freeze({ ...(raw as unknown as WidgetManifest), capabilities: freezeManifest(b) }) };
}

export const wrapCapabilityState = (raw: UiState, caps: () => CapabilityManifest, ns: string): PluginUiState =>
  guardState(raw, caps, `widget:${ns}`, (c) => { throw new WidgetError(c, ns); });

export function createWidgetRegistry(opts: WidgetRegistryOptions): WidgetRegistry {
  const disp = opts.dispatcher ?? defaultDispatcher;
  const defs: Record<string, WidgetRecord & { readonly factory?: WidgetFactory }> = Object.create(null);
  const live = new Set<{ kind: string; reload(): Promise<void>; unmount(): void }>();
  const chk = (m: WidgetManifest, p?: JsonObject): JsonObject => {
    const c = sanitizeRecord(p); if (!c) throw new WidgetError('E_INVALID_PARAMS', m.kind);
    if (m.paramsSchema) { const e = validateJsonSchema(m.paramsSchema, c); if (e) throw new WidgetError('E_INVALID_PARAMS', e); }
    return Object.freeze(c) as JsonObject;
  };
  const pub = ({ factory: _, ...r }: WidgetRecord & { readonly factory?: WidgetFactory }): WidgetRecord => r;
  return {
    register(manifest, ro) {
      if (ro.signal?.aborted) return;
      if (ro.trust === 'first-party' && (ro.allowFirstParty ?? opts.allowFirstParty) === false) throw new WidgetError('E_CAPABILITY_DENIED', isPlainObject(manifest) && typeof manifest.kind === 'string' ? manifest.kind : 'first-party');
      const v = validateWidgetManifest(manifest, ro.trust); if (!v.ok) throw new WidgetError(v.code, v.message);
      let m = v.manifest;
      if (m.mode === 'module' && typeof ro.factory !== 'function') throw new WidgetError('E_INVALID_MANIFEST', m.kind);
      if (ro.hostManifest !== undefined) {
        if (!isValidManifest(ro.hostManifest)) throw new WidgetError('E_INVALID_MANIFEST', m.kind);
        const ce = checkManifestCeiling(ro.hostManifest, m.capabilities);
        if (ce) throw new WidgetError(ce, m.kind);
        m = Object.freeze({ ...m, capabilities: intersectManifests(ro.hostManifest, m.capabilities) });
      }
      if (own(defs, m.kind)) {
        if (!ro.replace) throw new WidgetError('E_DUPLICATE_WIDGET', m.kind);
        if (defs[m.kind]!.trust === 'first-party' && ro.trust !== 'first-party') throw new WidgetError('E_TRUST_DENIED', m.kind);
      }
      const slot = ro.slot ?? m.slot ?? 'main';
      if (typeof slot !== 'string' || !slot || isProtoKey(slot)) throw new WidgetError(typeof slot === 'string' && isProtoKey(slot) ? 'E_PROTO_KEY' : 'E_INVALID_MANIFEST');
      const d = { manifest: m, trust: ro.trust, slot, order: ro.order ?? m.order ?? 0, ...(ro.factory ? { factory: ro.factory } : {}) };
      defs[m.kind] = d;
      ro.signal?.addEventListener('abort', () => {
        if (defs[m.kind] !== d) return;
        delete defs[m.kind];
        for (const h of [...live]) if (h.kind === m.kind) h.unmount();
      }, { once: true });
    },
    unregister(k) { if (isProtoKey(k) || !own(defs, k)) return false; delete defs[k]; for (const h of [...live]) if (h.kind === k) h.unmount(); return true; },
    has: (k) => !isProtoKey(k) && own(defs, k),
    get: (k) => (!isProtoKey(k) && own(defs, k) ? pub(defs[k]!) : undefined),
    list: (slot) => Object.keys(defs).map((k) => defs[k]!).filter((d) => slot === undefined || d.slot === slot).sort((a, b) => a.order - b.order || (a.manifest.kind < b.manifest.kind ? -1 : a.manifest.kind > b.manifest.kind ? 1 : 0)).map(pub),
    async mount(req) {
      if (typeof req.kind !== 'string' || isProtoKey(req.kind) || !own(defs, req.kind)) throw new WidgetError('E_UNKNOWN_WIDGET', typeof req.kind === 'string' ? req.kind : '');
      if (req.manifest !== undefined && !isValidManifest(req.manifest)) throw new WidgetError('E_INVALID_MANIFEST', req.kind);
      if (req.signal.aborted) throw new WidgetError('E_MOUNT_FAILED', 'aborted');
      const pinT = Boolean(req.tainted);
      let [d, prm, tf, ac] = [defs[req.kind]!, chk(defs[req.kind]!.manifest, req.params), pinT, new AbortController()];
      const ps = new Set<(v: JsonObject) => void>();
      const params: SubscribableSignal<JsonObject> = { get value() { return prm; }, peek: () => prm, subscribe: (f) => (ps.add(f), () => { ps.delete(f); }) };
      const isTainted = (): boolean => Boolean(tf || pinT || d.manifest.capabilities.tainted || req.manifest?.tainted || opts.isSurfaceTainted?.(req.root));
      const caps = (): CapabilityManifest => { const e = req.manifest ? intersectManifests(req.manifest, d.manifest.capabilities) : d.manifest.capabilities; return isTainted() ? freezeManifest(clampTaintedManifest({ ...e, tainted: true })) : e; };
      const mark = (): void => { if (tf || pinT || d.manifest.capabilities.tainted || req.manifest?.tainted) req.root.setAttribute('data-tainted', 'true'); else req.root.removeAttribute('data-tainted'); opts.webmcp?.refresh(); };
      const wipe = (): void => { ps.clear(); ac.abort(); req.root.replaceChildren(); opts.webmcp?.refresh(); };
      const boot = async (): Promise<void> => {
        if (!own(defs, req.kind)) throw new WidgetError('E_UNKNOWN_WIDGET', req.kind);
        d = defs[req.kind]!; prm = chk(d.manifest, prm); const cur = (ac = new AbortController());
        const up = (): void => cur.abort();
        if (req.signal.aborted) cur.abort(); else req.signal.addEventListener('abort', up, { once: true });
        req.root.setAttribute('data-widget', req.kind); req.root.setAttribute('data-pane-id', req.paneId); mark();
        const src = d.trust === 'sandboxed' || d.manifest.mode === 'frame' ? 'frame' : 'mount';
        const owner: BoundaryOwner = { id: `${req.paneId}:${req.kind}`, onError(e) { if (ac === cur) wipe(); (req.onError ?? opts.onError)?.(e, req.paneId, req.kind); } };
        const dispatch = <R = unknown>(c: string, a?: Record<string, unknown>): Promise<DispatchResult<R>> => disp.dispatch<R>(c, a, { source: src, actorLabel: req.paneId, target: req.root, paneId: resolvePaneId(req.root) ?? req.paneId, manifest: caps(), signal: cur.signal });
        const state = wrapCapabilityState(opts.state, caps, req.kind);
        try {
          if (d.manifest.mode === 'frame') { if (!opts.frameFactory) throw new WidgetError('E_NO_FRAME_HOST', req.kind); await opts.frameFactory(req.root, { paneId: req.paneId, kind: req.kind, trust: d.trust, entry: d.manifest.entry!, params, state, theme: opts.theme, capabilities: caps, owner, signal: cur.signal, dispatch }); }
          else if (d.manifest.mode === 'spec') { const sDisp: Dispatcher = { ...disp, dispatch: (c, a, x) => disp.dispatch(c, a, { ...x, source: src, actorLabel: req.paneId, paneId: resolvePaneId(req.root) ?? req.paneId, manifest: intersectManifests(caps(), x?.manifest) }) }; const r = mountDocument(req.root, d.manifest.spec!, { state, manifest: caps(), scopeId: req.paneId, mode: 'widget', signal: cur.signal, dispatcher: sDisp, ...(opts.webmcp ? { webmcp: opts.webmcp } : {}) }); if (!r.ok) { const c = r.diagnostics[0]!.code; throw new WidgetError(c === 'E_TAINT_BLOCKED' || c === 'E_CAPABILITY_DENIED' ? c : 'E_MOUNT_FAILED', c); } }
          else await d.factory!(req.root, { paneId: req.paneId, params, state, theme: opts.theme, owner, signal: cur.signal, dispatch, ...(opts.chromeSummary ? { chromeSummary: opts.chromeSummary } : {}), ...(opts.subscribeScopedDelta ? { subscribeScopedDelta: (f, fn, s) => { const ce = checkCapabilities(caps(), ['state.read'], 'read'); if (ce) throw new WidgetError(ce, req.kind); return cur.signal.aborted || s?.aborted ? () => {} : opts.subscribeScopedDelta!(f, fn, s ? AbortSignal.any([cur.signal, s]) : cur.signal); } } : {}), registerCommand(sp) { const ce = checkCapabilities(caps(), sp.capabilities, sp.door); if (ce) throw new WidgetError(ce, sp.id); if (opts.webmcp) opts.webmcp.registerCommand(sp, { scope: req.root, signal: cur.signal }); else disp.registerCommand(req.root, sp, cur.signal); } });
        } catch (e) { req.signal.removeEventListener('abort', up); if (ac === cur) wipe(); (req.onError ?? opts.onError)?.(e, req.paneId, req.kind); throw e instanceof WidgetError ? e : new WidgetError('E_MOUNT_FAILED', e instanceof Error ? e.message : String(e)); }
        if (cur.signal.aborted) { req.signal.removeEventListener('abort', up); if (ac === cur) wipe(); }
        else cur.signal.addEventListener('abort', () => req.signal.removeEventListener('abort', up), { once: true });
      };
      await boot();
      const unmount = (): void => { if (!live.delete(sl)) return; wipe(); req.root.removeAttribute('data-widget'); req.root.removeAttribute('data-tainted'); req.signal.removeEventListener('abort', unmount); };
      const reload = async (): Promise<void> => { if (!live.has(sl) || req.signal.aborted) return; wipe(); await boot(); };
      const sl = { kind: req.kind, reload, unmount }; live.add(sl);
      if (req.signal.aborted) unmount(); else req.signal.addEventListener('abort', unmount, { once: true });
      return { paneId: req.paneId, kind: req.kind, get trust() { return d.trust; }, get mode() { return d.manifest.mode; }, capabilities: caps, isTainted, setTainted(v) { tf = Boolean(v || pinT); mark(); }, setParams(n) { prm = chk(d.manifest, n); for (const f of [...ps]) f(prm); }, reload, unmount };
    },
    async reload(k) { const xs = isProtoKey(k) ? [] : [...live].filter((h) => h.kind === k); for (const h of xs) await h.reload(); return xs.length; },
  };
}
