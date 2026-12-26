// <imp-frame> — blob-free HTTP-CSP opaque sandbox, private MessageChannel & SEP-1865 MCP Apps host (ui/SPEC.md).
import { type ImpClient, createImpClient, getDefaultImpClient } from '../core/host/client';
import { type DispatchResult, type Dispatcher, type JsonSchema, MAX_SCHEMA_DEPTH, defaultDispatcher, mintClientOpId, validateJsonSchema } from '../core/dispatch';
import { type Capability, type CapabilityManifest, type ConfirmIntent, type DoorClass, can, canRead, canWrite, isReadOnlyCapability, requestConfirm } from '../core/doors';
import { type DrivableHandle, type JsonObject, type JsonValue, MAX_STATE_BYTES, attachDrivable } from '../core/drivable';
import { cycleFocusRegion, ensureFocusVisible, isElementInert, isElementVisible, resolvePaneId } from '../core/focus';
import { type KeyPlatform, detectPlatform, eventToStroke, expandChord } from '../core/key';
import { checkCapabilities, freezeManifest, isPlainObject as isO, isProtoKey as isPK, isValidCapability as isVC, utf8 } from '../core/mount';
import { attachPress } from '../core/press';
import { ESCAPE_FOCUS_DIRS, FRAME_CHORDS, FRAME_READ_KINDS, type EscapeFocusDir, type FrameAvailability, type FrameBridgeMsg as CoreFrameBridgeMsg, type FrameChord, type FrameEndpoint, type FrameSelectionRef, type FrameStateMethod, bindFramePort, createFrameChannel } from '../core/transports/frame';
import type { InboundSyncEvent, SyncCursor, SyncDeltaOp, SyncTransport, TransportCommitRequest, TransportReadQuery } from '../core/transports/types';
import { type FrameToolSpec, MAX_FRAME_DIRECT_TOOLS, MAX_FRAME_TOOLS, type WebMcpRegistry, sanitizeToolDescription } from '../core/webmcp/registry';
import { type ResolvedTheme, THEME_TOKEN_NAMES, type ThemeTokenName, onThemeChange, resolveTheme } from '../theme/index';

export const IMP_FRAME_TAG = 'imp-frame', MCP_APPS_PROTOCOL_VERSION = '2026-01-26', MIN_FRAME_HEIGHT = 48, DEFAULT_FRAME_MAX_HEIGHT = 640, FRAME_RESIZE_INTERVAL_MS = 100;
let frz = Object.freeze, isA = Array.isArray, jS = JSON.stringify, mkS = (s: string) => new Set(s.split(' ')), U: undefined, fSeq = 0;
export const DEFAULT_FRAME_CAPABILITIES: CapabilityManifest = frz({ capabilities: frz<Capability[]>([]), tainted: true });
export type FrameProtocol = 'imp' | 'mcp-apps';
export type FrameStatus = 'empty' | 'loading' | 'connected' | 'ready' | 'fault';
export interface FrameProps {
  readonly title: string; readonly srcHtml?: string; readonly srcModule?: string; readonly srcUrl?: string;
  readonly protocol?: FrameProtocol; readonly capabilities?: CapabilityManifest; readonly maxHeight?: number | 'fill';
}
export interface ThemeBridgePayload {
  readonly id: string; readonly scheme: 'light' | 'dark'; readonly colorScheme: 'light' | 'dark'; readonly contrast: 'normal' | 'more';
  readonly density: number; readonly textScale: number; readonly motionScale: number; readonly reducedMotion: boolean;
  readonly forcedColors: boolean; readonly dir: 'ltr' | 'rtl'; readonly tokens: Readonly<Record<ThemeTokenName, string>>;
}
export interface FrameToolDecl {
  readonly name: string; readonly title?: string; readonly description: string; readonly door?: DoorClass; readonly capabilities?: readonly Capability[];
  readonly argsSchema?: JsonSchema; readonly inputSchema?: JsonSchema; readonly idempotent?: boolean; readonly readOnlyHint?: boolean; readonly destructiveHint?: boolean;
}
export interface FrameProjectedTool {
  readonly name: string; readonly rawName: string; readonly title: string; readonly description: string;
  readonly door: DoorClass; readonly capabilities: readonly Capability[]; readonly inputSchema: JsonSchema; readonly direct: boolean;
}
export type { FrameAvailability, FrameChord, FrameSelectionRef, FrameStateMethod };
/** Private MessageChannel (port1 <-> port2) messages after the single nonced frame.hello handshake (zero frame.confirm). */
export type FrameBridgeMsg = CoreFrameBridgeMsg<ThemeBridgePayload, FrameToolDecl>;
export interface FrameMintRequest { readonly title: string; readonly protocol: FrameProtocol; readonly srcHtml?: string; readonly srcModule?: string; readonly srcUrl?: string; }
export interface FrameMintResult { readonly url: string; readonly initNonce: string; }
export type FrameMinter = (req: FrameMintRequest, signal: AbortSignal) => Promise<FrameMintResult>;
export interface FrameLocalStore { get(key: string): JsonValue | undefined; set(key: string, value: JsonValue): void; }
export interface FrameErrorDetail { readonly frameId: string; readonly code: string; readonly detail: string; }
export interface FrameChordEventDetail { readonly frameId: string; readonly chord: FrameChord; readonly dir: EscapeFocusDir; }
export interface FrameHostBridge {
  readonly client?: ImpClient; readonly minter?: FrameMinter; readonly dispatcher?: Dispatcher; readonly webmcp?: WebMcpRegistry; readonly transport?: SyncTransport;
  readonly localState?: FrameLocalStore; readonly toolDoorFloor?: DoorClass | ((decl: FrameToolDecl) => DoorClass); readonly toolTimeoutMs?: number;
  readonly resolveUiUrl?: (uiUrl: string, signal: AbortSignal) => Promise<Pick<FrameMintRequest, 'srcHtml' | 'srcModule' | 'srcUrl'>>;
  readonly confirm?: (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>;
  readonly requestUserInteraction?: <T>(run: () => Promise<T>) => Promise<T>;
  readonly mcpCallTool?: (name: string, args: Record<string, unknown>, signal: AbortSignal) => Promise<unknown>;
  readonly canProbe?: (storeId: string, clientOpId: string) => boolean;
  readonly canSubscribe?: (cursor: SyncCursor) => boolean;
  readonly filterEvent?: (ev: InboundSyncEvent, cursor: SyncCursor) => InboundSyncEvent | null;
  readonly onOpen?: (intent: JsonObject, signal: AbortSignal) => Promise<unknown> | unknown;
  readonly onSelection?: (selection: readonly FrameSelectionRef[]) => Promise<void> | void;
  readonly platform?: KeyPlatform; readonly getEscapeChords?: () => readonly string[];
  readonly onEscapeChords?: (fn: (chords: readonly string[]) => void, signal: AbortSignal) => void;
}

let Host: typeof HTMLElement = globalThis.HTMLElement ?? (class {} as unknown as typeof HTMLElement),
  ST = mkS('object array string number integer boolean null'),
  SK = mkS('type description properties required enum items minimum maximum maxLength maxItems additionalProperties'),
  NO = mkS('PutNode PatchNode DeleteNode AddTags RemoveTags'), TO = mkS('TablePut TablePatch TableDelete'), ND = mkS('put_node patch_node delete_node set_tags'),
  DR: Readonly<Record<DoorClass, number>> = { read: 0, 'two-way': 1, 'one-way': 2 }, EMPTY: JsonSchema = frz({ type: 'object', additionalProperties: false }),
  FB: Readonly<Record<string, string>> = { '--imp-measure': '68ch', '--imp-border-width': '1px', '--imp-radius-sm': '6px', '--imp-radius-md': '8px', '--imp-radius-lg': '12px', '--imp-ease-standard': 'cubic-bezier(0.2, 0, 0, 1)', '--imp-ease-spring': 'cubic-bezier(0.32, 0.72, 0, 1)' },
  TAB = 'a[href],button,input:not([type="hidden"]),select,textarea,summary,[contenteditable]:not([contenteditable="false"]),[tabindex]',
  SA: Readonly<Record<string, '_sh' | '_sm' | '_su'>> = { 'src-html': '_sh', 'src-module': '_sm', 'src-url': '_su' },
  isN = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isB = (v: unknown): v is boolean => typeof v === 'boolean',
  isNE = (v: unknown): v is string => isS(v) && !!v,
  isSeq = (v: unknown): v is number => Number.isSafeInteger(v) && (v as number) >= 0,
  isPr = (v: unknown): v is FrameProtocol => v === 'imp' || v === 'mcp-apps',
  okSc = (s: unknown): s is string => isNE(s) && !isPK(s),
  okSt = (s: string, m: CapabilityManifest): boolean => !s.startsWith('local:') && canRead(s, m),
  hasRd = (m: CapabilityManifest): boolean => !!(m.reads?.some((s) => okSt(s, m)) || m.capabilities.some((c) => c.startsWith('state.read:') && okSt(c.slice(11), m))),
  okRs = (rs: readonly string[] | undefined, m: CapabilityManifest): boolean => rs ? !!rs.length && rs.every((s) => okSt(s, m)) : hasRd(m),
  isAct = (s: FrameStatus): boolean => s !== 'empty' && s !== 'fault',
  jLen = (v: unknown): number => utf8.encode(jS(v)).byteLength,
  maxD = (a: DoorClass, b: DoorClass): DoorClass => DR[a] >= DR[b] ? a : b,
  eMsg = (e: unknown, fb = 'Failed'): string => e instanceof Error ? e.message : fb,
  minH = (v: number): number => Math.max(48, Math.round(v)),
  toMh = (v: unknown): number | 'fill' => v === 'fill' ? 'fill' : isN(v) ? minH(v) : 640,
  subAc = (p: AbortSignal): AbortController => { let c = new AbortController(); p.addEventListener('abort', () => c.abort(), { once: true, signal: c.signal }); return c; },
  dropAc = (m: Map<string, AbortController>, k: string): boolean => { let c = m.get(k); return !!c && (m.delete(k), c.abort(), true); },
  foc = (el: HTMLElement): void => { el.focus({ preventScroll: true }); ensureFocusVisible(el); },
  okFn = (fn: () => boolean): boolean => { try { return fn() === true; } catch { return false; } },
  fail = (code: Extract<DispatchResult, { ok: false }>['code'], message: string): DispatchResult => ({ ok: false, code, message, clientOpId: mintClientOpId() }),
  clean = (s: string, n = 200): string =>
    s.replace(/[\x00-\x1f\x7f-\x9f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g, ' ')
      .replace(/!?\[([^\]]*)\](?:\([^)]*\)|\[[^\]]*\])/g, '$1').replace(/(?:https?|javascript|data|vbscript|blob|file|ui):[^\s)>]*/gi, '')
      .replace(/(^|\s)\/\/[^\s)>]*/g, '$1').replace(/\s+/g, ' ').trim().slice(0, n),
  ctEq = (a: string, b: string): boolean => {
    if (a.length !== b.length) return false;
    let d = 0; for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i); return !d;
  },
  dScope = (op: SyncDeltaOp): string => {
    const k = op.kind, s = ND.has(k) ? 'nodes' : k === 'put_edge' || k === 'delete_edge' ? 'edges'
      : k === 'table_put' ? op.row?.table : k === 'table_patch' || k === 'table_delete' ? op.table : k === 'emit_event' ? op.eventKind : '';
    return okSc(s) ? s : '';
  },
  thBase = (t: ResolvedTheme | ThemeBridgePayload) => ({
    colorScheme: t.scheme, contrast: t.contrast, density: t.density, textScale: t.textScale,
    motionScale: t.motionScale, reducedMotion: t.reducedMotion, forcedColors: t.forcedColors,
  });
export const resolveFrameProtocol = (explicit: FrameProtocol | undefined, srcUrl: string | undefined): FrameProtocol =>
  isPr(explicit) ? explicit : srcUrl?.trimStart().startsWith('ui://') ? 'mcp-apps' : 'imp';
export const clampFrameHeight = (raw: number, maxHeight: number, fallback = MIN_FRAME_HEIGHT): number =>
  Math.min(isN(maxHeight) ? minH(maxHeight) : 640, minH(isN(raw) ? raw : fallback));
export const sanitizeFrameToolDescription = (raw: string, door: DoorClass): string => sanitizeToolDescription(clean(raw), door);

function sanSch(raw: unknown, d = 0): JsonSchema | string {
  if (d > MAX_SCHEMA_DEPTH) return `schema depth > ${MAX_SCHEMA_DEPTH}`;
  if (!isO(raw)) return 'invalid schema';
  let o: Record<string, unknown> = {};
  for (let k of Object.keys(raw)) {
    let v = raw[k], b = 'invalid ' + k;
    if (isPK(k) || !SK.has(k)) return b;
    if (k === 'type') { if (!isS(v) || !ST.has(v)) return b; }
    else if (k === 'description') { if (!isS(v)) return b; v = clean(v); }
    else if (k === 'additionalProperties') { if (!isB(v)) return b; }
    else if (k === 'required') { if (!isA(v) || v.some((r) => !isS(r) || isPK(r))) return b; v = frz([...v]); }
    else if (k === 'enum') { if (!isA(v) || v.some((x) => !isS(x) && !isB(x) && !isN(x))) return b; v = frz([...v]); }
    else if (k === 'properties') {
      if (!isO(v)) return b; let p: Record<string, JsonSchema> = {};
      for (let pk of Object.keys(v)) { if (isPK(pk)) return b; let s = sanSch(v[pk], d + 1); if (isS(s)) return s; p[pk] = s; }
      v = frz(p);
    } else if (k === 'items') { v = sanSch(v, d + 1); if (isS(v)) return v; }
    else if (!isN(v)) return b;
    o[k] = v;
  }
  return frz(o) as JsonSchema;
}
export const validateFrameToolSchema = (raw: unknown, depth = 0): string | null => { let r = sanSch(raw, depth); return isS(r) ? r : null; };

function rdScopes(q: unknown, top: boolean, out: string[]): boolean {
  if (!isO(q) || !isS(q.kind) || !FRAME_READ_KINDS.has(q.kind)) return false;
  let k = q.kind;
  if (k === 'snapshot') return top && isA(q.reads) && !!q.reads.length && q.reads.every((c) => rdScopes(c, false, out));
  if (k === 'table' || k === 'table_get') return okSc(q.table) && (k === 'table' || isS(q.pk) || isN(q.pk)) && (out.push(q.table), true);
  return !(k === 'node' && !isNE(q.id)) && !(k === 'edges' && (!isNE(q.nodeId) || (q.dir !== 'out' && q.dir !== 'in'))) && (out.push(k), true);
}
function varScope(o: unknown, pre: boolean): string {
  let ks = isO(o) ? Object.keys(o) : [], k = ks.length === 1 ? ks[0]! : '', v = k ? (o as Record<string, unknown>)[k] : 0;
  if (!isO(v)) return '';
  let s = pre ? (k === 'TableVersion' ? v.table : k === 'NodeVersion' ? 'nodes' : k === 'EdgeExists' ? 'edges' : '')
    : TO.has(k) ? v.table : k === 'EmitEvent' ? v.kind : NO.has(k) ? 'nodes' : k === 'PutEdge' || k === 'DeleteEdge' ? 'edges' : '';
  return okSc(s) ? s : '';
}
export function filterFrameSyncEvent(ev: InboundSyncEvent, m: CapabilityManifest, storeId: string, scopes?: readonly string[]): InboundSyncEvent | null {
  if (!okRs(scopes, m)) return null;
  if (ev.kind === 'status') return ev;
  if (ev.storeId !== storeId) return null;
  if (ev.kind === 'hello') { if (!ev.stores || canRead('sync_meta', m)) return ev; let { stores: _s, ...r } = ev; return r; }
  if (ev.kind !== 'delta') return ev;
  let ops = ev.ops.filter((op) => { let s = dScope(op); return !!s && (!scopes || scopes.includes(s)) && okSt(s, m); });
  return !ops.length ? null : ops.length === ev.ops.length ? ev : { kind: 'delta', storeId, txSeq: ev.txSeq, lastSeq: ev.lastSeq, ops };
}
export function buildThemeBridgePayload(t: ResolvedTheme, target?: Element | null): ThemeBridgePayload {
  let doc = target?.ownerDocument ?? globalThis.document, root = doc?.documentElement ?? null,
    cs = root && doc?.defaultView ? doc.defaultView.getComputedStyle(root) : null,
    tokens = {} as Record<ThemeTokenName, string>, cols = t.colors as Readonly<Record<string, string | undefined>>, dir: 'ltr' | 'rtl' | null = null;
  for (let n of THEME_TOKEN_NAMES) tokens[n] = cols[n] ?? (cs?.getPropertyValue(n).trim() || (n === '--imp-font-sans' ? t.fontSans : n === '--imp-font-mono' ? t.fontMono : FB[n] ?? 'none'));
  for (let el: Element | null = target ?? root; el; el = el.parentElement) { let d = el.getAttribute('dir'); if (d === 'rtl' || d === 'ltr') { dir = d; break; } }
  return frz({ id: t.id, scheme: t.scheme, ...thBase(t), dir: dir ?? (cs?.direction === 'rtl' ? 'rtl' : 'ltr'), tokens: frz(tokens) });
}
export const buildMcpHostContext = (p: ThemeBridgePayload, maxHeight: number | 'fill'): JsonObject => ({
  theme: p.scheme, ...thBase(p), dir: p.dir, displayMode: maxHeight === 'fill' ? 'fullscreen' : 'inline',
  ...(isN(maxHeight) && { containerDimensions: { maxHeight } }), styles: { variables: p.tokens as Readonly<Record<string, string>> },
});
export const createHttpFrameMinter = (o: { readonly client?: ImpClient; readonly endpoint?: string; readonly fetch?: typeof fetch } = {}): FrameMinter => async (req, signal) => {
  let r = await (o.client ?? (o.fetch ? createImpClient({ fetch: o.fetch }) : getDefaultImpClient())).fetch(o.endpoint ?? '/api/frame', { method: 'POST', cache: 'no-store', headers: { 'content-type': 'application/json' }, body: jS(req), signal });
  if (!r.ok) throw new Error(`Frame mint failed (${r.status})`);
  let d: unknown = await r.json();
  if (!isO(d) || !isS(d.url) || !isS(d.initNonce)) throw new Error('Invalid frame mint payload');
  return { url: d.url, initNonce: d.initNonce };
};
let defMinter: FrameMinter = createHttpFrameMinter();
export const setDefaultFrameMinter = (minter: FrameMinter): FrameMinter => { let p = defMinter; defMinter = minter; return p; };
function okMintUrl(raw: string, href: string, bu = ''): string {
  let b = new URL(href), u = new URL(raw.trim(), href), p = u.pathname, bp = bu ? new URL(bu, href).pathname.replace(/\/+$/, '') : '';
  if (!/^https?:$/.test(u.protocol) || u.origin !== b.origin || !/^\/api\/frame\/[0-9a-f]{32}$/.test(bp ? (p.startsWith(bp + '/') ? p.slice(bp.length) : '') : p) || u.search || u.hash) throw new Error('Invalid frame cap URL');
  return p;
}

export class ImpFrame extends Host {
  static readonly observedAttributes = ['title', 'src-html', 'src-module', 'src-url', 'protocol', 'max-height', 'dir'] as const;
  private _id = `f${++fSeq}`; private _ti = ''; private _fl = '';
  private _cp: CapabilityManifest = DEFAULT_FRAME_CAPABILITIES; private _mh: number | 'fill' = 640;
  private _st: FrameStatus = 'empty'; private _h = 160; private _lra = -1e9; private _cs = 0;
  private _tl: readonly FrameProjectedTool[] = []; private _tsp: readonly FrameToolSpec[] = [];
  private readonly _loc = new Map<string, JsonValue>(); private readonly _ops = new Set<string>();
  private readonly _inf = new Map<string, AbortController>(); private readonly _sub = new Map<string, AbortController>();
  private readonly _pc = new Map<string, [ok: (v: unknown) => void, no: (e: Error) => void, clr: () => void]>();
  declare private _ts: string | undefined; declare private _nc: string | undefined; declare private _ph: number;
  declare private _sh: string | undefined; declare private _sm: string | undefined; declare private _su: string | undefined;
  declare private _pr: FrameProtocol | undefined; declare private _br: FrameHostBridge | undefined;
  declare private _rt: ReturnType<typeof setTimeout> | undefined; declare private _gs: JsonObject | undefined;
  declare private _mi: boolean; declare private _rf: boolean; declare private _rg: boolean; declare private _in: boolean;
  declare private _ac: AbortController | null; declare private _ga: AbortController | null; declare private _ta: AbortController | null;
  declare private _mo: MutationObserver | null; declare private _ep: FrameEndpoint | null; declare private _if: HTMLIFrameElement | null;
  declare private _be: HTMLSpanElement; declare private _ae: HTMLSpanElement; declare private _vp: HTMLDivElement;
  declare private _ee: HTMLDivElement; declare private _fe: HTMLDivElement; declare private _fd: HTMLParagraphElement;
  declare private _rb: HTMLButtonElement; declare private _dv: DrivableHandle | null;

  get frameId(): string { return this._id; }
  get status(): FrameStatus { return this._st; }
  get height(): number { return this._h; }
  get faultReason(): string { return this._fl; }
  get iframeElement(): HTMLIFrameElement | null { return this._if ?? null; }
  get projectedTools(): readonly FrameProjectedTool[] { return this._tl; }
  override get title(): string { return this._ti || (this.getAttribute('title') ?? ''); }
  override set title(v: string) { this._ti = v ?? ''; if (this.hasAttribute('title')) this._sa('title', null); if (this._if) this._if.title = this._lbl(); this._dv?.bumpEpoch(); }
  get srcHtml(): string | undefined { return this._sh; }
  set srcHtml(v: string | undefined) { this._ss('_sh', v); }
  get srcModule(): string | undefined { return this._sm; }
  set srcModule(v: string | undefined) { this._ss('_sm', v); }
  get srcUrl(): string | undefined { return this._su; }
  set srcUrl(v: string | undefined) { this._ss('_su', v); }
  get protocol(): FrameProtocol { return resolveFrameProtocol(this._pr, this._su); }
  set protocol(v: FrameProtocol | undefined) { let n = isPr(v) ? v : U; if (this._pr !== n) { this._pr = n; this._sa('protocol', n ?? null); if (this._ac) this._boot(); } }
  get capabilities(): CapabilityManifest { return this._cp; }
  set capabilities(v: CapabilityManifest | undefined) {
    this._cp = isO(v) && isA(v.capabilities) && v.capabilities.every(isVC)
      ? freezeManifest({ capabilities: v.capabilities, ...(isA(v.reads) && { reads: v.reads.filter(isS) }), ...(isA(v.writes) && { writes: v.writes.filter(isS) }), tainted: !!v.tainted })
      : DEFAULT_FRAME_CAPABILITIES;
    this._sa('data-tainted', this._cp.tainted ? 'true' : null); this._dv?.bumpEpoch();
  }
  get maxHeight(): number | 'fill' { return this._mh; }
  set maxHeight(v: number | 'fill' | undefined) {
    let n = toMh(v); if (this._mh !== n) { this._mh = n; this._sa('max-height', String(n)); this._lay(); this._dv?.bumpEpoch(); }
  }
  get hostBridge(): FrameHostBridge | undefined { return this._br; }
  set hostBridge(v: FrameHostBridge | undefined) { this._br = v; }

  connectedCallback(): void {
    let s = this, rec = s as unknown as Record<string, unknown>, MO = globalThis.MutationObserver;
    for (let k of 'title srcHtml srcModule srcUrl protocol capabilities maxHeight hostBridge'.split(' ')) if (Object.hasOwn(rec, k)) { let v = rec[k]; delete rec[k]; rec[k] = v; }
    for (let a of ImpFrame.observedAttributes) if (s.hasAttribute(a)) s._sy(a, s.getAttribute(a), false);
    s._ac?.abort();
    let signal = (s._ac = new AbortController()).signal;
    s._dom(signal); s._sa('data-tainted', s._cp.tainted ? 'true' : null); s._lay();
    onThemeChange(() => s._pt(), { signal });
    if (MO) {
      s._mo?.disconnect();
      (s._mo = new MO(() => s._pt())).observe(s.ownerDocument.documentElement, { attributes: true, attributeFilter: 'data-theme data-scheme data-contrast data-motion dir style'.split(' ') });
    }
    s._dv = attachDrivable(s, {
      kind: 'frame', label: () => s._lbl(), tainted: () => !!s._cp.tainted,
      state: () => ({ frameId: s._id, protocol: s.protocol, status: s._st, height: s._h, maxHeight: s._mh, tainted: !!s._cp.tainted, toolCount: s._tl.length, ...(s._fl && { fault: s._fl }), ...(s._gs && { guestState: s._gs }) }),
      commands: [{ id: 'frame.reload', title: 'Reload frame', description: 'Reloads the sandboxed frame with a fresh nonce and channel', door: 'two-way', capabilities: ['ui.navigate'], run: () => (s.reload(), true) }],
    }, { signal });
    s._boot();
  }
  connectedMoveCallback(): void { /* preserve active MessageChannel across atomic moveBefore() */ }
  disconnectedCallback(): void { let s = this; s._td(); s._loc.clear(); s._mo?.disconnect(); s._ac?.abort(); s._mo = s._ac = s._dv = null; }
  attributeChangedCallback(n: string, p: string | null, v: string | null): void { if (p !== v && !this._rf) { this._sy(n, v, !!this._ac); this._dv?.bumpEpoch(); } }
  reload(): void { if (this._ac) { this._id = `f${++fSeq}`; this._boot(); } }
  sendSync(event: InboundSyncEvent, subId?: string): boolean { return this._post({ type: 'host.sync', event, ...(subId !== U && { subId }) }); }
  sendParams(params: JsonObject): boolean { return this._post({ type: 'host.params', params }); }
  sendAvailability(availability: FrameAvailability): boolean { return this._post({ type: 'host.availability', availability }); }
  async callTool(name: string, args: Record<string, unknown> = {}, signal?: AbortSignal): Promise<DispatchResult> {
    let s = this, t = s._tl.find((x) => x.name === name || x.name === `pane_${s._id}_${name}`);
    if (!t) return fail('E_NOT_FOUND', name);
    let bad = validateJsonSchema(t.inputSchema, args); if (bad) return fail('E_INVALID_ARGS', bad);
    if (s._cp.tainted && t.door !== 'read') return fail('E_CAP_DENIED', t.name);
    if (t.door === 'one-way') {
      let ok = false;
      try { ok = await s._cfm(t, signal); } catch (e) { return fail('E_HANDLER_FAILED', eMsg(e)); }
      if (!ok || signal?.aborted) return fail('E_CANCELLED', t.name);
      if (s._cp.tainted) return fail('E_CAP_DENIED', t.name);
    }
    try { return { ok: true, value: await s._inv(t.rawName, args, signal), clientOpId: mintClientOpId(), outcome: 'applied' }; }
    catch (e) { return fail('E_HANDLER_FAILED', eMsg(e)); }
  }
  private _ss(k: '_sh' | '_sm' | '_su', v: string | undefined): void { if (this[k] !== v) { this[k] = v; if (this._ac) this._boot(); } }
  private _lbl(): string { return this._ti.trim() || this.getAttribute('aria-label')?.trim() || 'Sandboxed frame'; }
  private _pl(): KeyPlatform { return this._br?.platform ?? detectPlatform(); }
  private _ch(): ReadonlySet<string> { let g = this._br?.getEscapeChords; return g ? new Set(['F6', 'Shift+F6', 'Escape', ...g().filter((c) => isNE(c) && c.length <= 48 && !/\s/.test(c)).slice(0, 61)]) : FRAME_CHORDS; }
  private _th(): ThemeBridgePayload { return buildThemeBridgePayload(resolveTheme(this), this); }
  private _sa(k: string, v: string | null): void { this._rf = true; v === null ? this.removeAttribute(k) : this.setAttribute(k, v); this._rf = false; }
  private _sy(n: string, v: string | null, live: boolean): void {
    let s = this, sk = SA[n];
    if (n === 'title' && v !== null) { s._ti = v; s._sa('title', null); if (s._if) s._if.title = s._lbl(); }
    else if (sk && (live || s[sk] === U)) { s[sk] = v ?? U; if (live) s._boot(); }
    else if (n === 'protocol' && (live || s._pr === U)) { s._pr = isPr(v) ? v : U; if (live) s._boot(); }
    else if (n === 'max-height') { s._mh = toMh(v === 'fill' ? v : v?.trim() ? Number(v) : NaN); if (live) s._lay(); }
    else if (n === 'dir' && live) s._pt();
  }
  private _dom(signal: AbortSignal): void {
    let s = this, doc = s.ownerDocument, o = { signal };
    if (!s._vp) {
      let mk = <K extends keyof HTMLElementTagNameMap>(t: K, p: string, tx?: string): HTMLElementTagNameMap[K] => {
          let el = doc.createElement(t); el.dataset.part = p; if (tx) el.textContent = tx; return el;
        },
        sen = (p: string): HTMLSpanElement => { let el = mk('span', p); el.dataset.focusSentinel = ''; el.setAttribute('aria-hidden', 'true'); el.tabIndex = -1; return el; },
        body = mk('div', 'fault-body');
      [s._be, s._ae] = [sen('sentinel-before'), sen('sentinel-after')];
      (s._vp = mk('div', 'viewport')).hidden = true;
      s._ee = mk('div', 'empty', 'No frame content');
      (s._fe = mk('div', 'fault')).setAttribute('role', 'alert'); s._fe.hidden = true;
      body.append(mk('p', 'fault-title', 'Frame isolated'), (s._fd = mk('p', 'fault-detail')));
      (s._rb = mk('button', 'reload', 'Reload')).type = 'button';
      s._fe.append(body, s._rb);
      s.replaceChildren(s._be, s._vp, s._ee, s._fe, s._ae);
    }
    attachPress(s._rb, { onPress: () => s.reload(), signal });
    s._be.addEventListener('focus', () => s._esc('prev'), o);
    s._ae.addEventListener('focus', () => s._esc('next'), o);
    doc.addEventListener('focusin', (e) => { if (e.target instanceof Node && !s.contains(e.target)) s._si(false); }, o);
    doc.defaultView?.addEventListener('blur', () => { if (s._if && doc.activeElement === s._if) s._si(true); }, o);
    s.addEventListener('keydown', (e) => {
      if (!s._if || doc.activeElement !== s._if || e.isComposing || e.keyCode === 229 || e.defaultPrevented) return;
      let k = e.key, go = (d: EscapeFocusDir, c?: FrameChord): void => { e.preventDefault(); if (c) e.stopPropagation(); s._esc(d, c); };
      if (e.ctrlKey || e.metaKey || e.altKey) {
        let p = s._pl(), st = eventToStroke(e, p); if (!st) return;
        for (let c of s._ch()) if (c !== 'Escape' && expandChord(c, p) === st) return go('prev', c);
      } else if (k === 'F6') go(e.shiftKey ? 'prev' : 'region', e.shiftKey ? 'Shift+F6' : 'F6');
      else if (k === 'Escape' && !e.shiftKey) go('prev', 'Escape');
      else if (k === 'Tab') go(e.shiftKey ? 'prev' : 'next');
    }, o);
  }
  private _lay(): void {
    let s = this, f = s._mh === 'fill'; s.toggleAttribute('data-fill', f);
    f ? s.style.removeProperty('--_frame-h') : s.style.setProperty('--_frame-h', `${s._h = clampFrameHeight(s._h, s._mh as number)}px`);
  }
  private _setSt(n: FrameStatus, fl = ''): void {
    let s = this, a = isAct(n); [s._st, s._fl, s.dataset.state] = [n, fl, n];
    if (s._vp) { s._vp.hidden = !a; s._ee.hidden = n !== 'empty'; s._fe.hidden = n !== 'fault'; s._fd.textContent = fl; }
    s._si(a && s._in); s._dv?.bumpEpoch();
  }
  private _si(v: boolean): void {
    this._in = v; if (this._be) this._be.tabIndex = this._ae.tabIndex = v && isAct(this._st) ? 0 : -1;
  }
  private _td(): void {
    let s = this, ep = s._ep;
    clearTimeout(s._rt); s._ta?.abort(); s._rt = s._gs = s._ts = s._nc = U;
    s._tl = []; s._tsp = []; s._mi = false; s._ta = s._ep = null; s._si(false);
    for (let [, no, clr] of s._pc.values()) { clr(); no(new Error('Frame disconnected')); }
    for (let m of [s._sub, s._inf]) { for (let c of m.values()) c.abort(); m.clear(); }
    s._pc.clear(); s._ops.clear(); ep?.close(); s._ga?.abort(); s._ga = null;
    if (s._if) { try { s._if.src = 'about:blank'; } catch { /* ignore */ } s._if.remove(); s._if = null; }
  }
  private _boot(): void {
    let s = this; s._td(); s._lra = -1e9;
    if (s._sh === U && s._sm === U && !s._su?.trim()) return s._setSt('empty');
    let sig = (s._ga = new AbortController()).signal, pr = (s.dataset.protocol = s.protocol);
    s._setSt('loading'); void s._start(pr, sig);
  }
  private async _start(protocol: FrameProtocol, sig: AbortSignal): Promise<void> {
    let s = this;
    try {
      let [srcHtml, srcModule, srcUrl] = [s._sh, s._sm, s._su?.trim() || U], br = s._br;
      if (srcUrl?.startsWith('ui://')) {
        if (!br?.resolveUiUrl) throw new Error('No ui:// resolver');
        let r = await br.resolveUiUrl(srcUrl, sig);
        [srcHtml, srcModule, srcUrl] = [r.srcHtml ?? srcHtml, r.srcModule ?? srcModule, r.srcUrl];
        if (sig.aborted) return;
      }
      br = s._br; let cl = br?.client, mt = await (br?.minter ?? (cl ? createHttpFrameMinter({ client: cl }) : defMinter))({ title: s._lbl(), protocol, ...(srcHtml !== U && { srcHtml }), ...(srcModule !== U && { srcModule }), ...(srcUrl !== U && { srcUrl }) }, sig);
      if (sig.aborted) return;
      if (!/^[0-9a-f]{32,128}$/.test(mt.initNonce)) throw new Error('Invalid initNonce');
      let doc = s.ownerDocument, path = okMintUrl(mt.url, doc.location.href, cl?.baseUrl), win = doc.defaultView;
      if (!win || !s._vp) return;
      let fr = (s._if = doc.createElement('iframe')), done = false, hac = subAc(sig);
      fr.dataset.part = 'iframe'; fr.title = s._lbl();
      fr.setAttribute('sandbox', 'allow-scripts'); fr.setAttribute('referrerpolicy', 'no-referrer');
      fr.addEventListener('focus', () => s._si(true), { signal: sig });
      win.addEventListener('message', (ev: MessageEvent) => {
        let d: unknown = ev.data;
        if (done || sig.aborted || !fr.contentWindow || ev.source !== fr.contentWindow || ev.origin !== 'null'
          || !isO(d) || d.v !== 1 || d.type !== 'frame.hello' || !isS(d.initNonce) || !ctEq(d.initNonce, mt.initNonce)) return;
        done = true; hac.abort();
        let ch = createFrameChannel(), theme = s._th();
        s._ts = jS(theme); s._nc = mt.initNonce;
        let ep = (s._ep = bindFramePort(ch.port1, { allowJsonRpc: protocol === 'mcp-apps', allowResizeNan: true, onViolation: (r) => { if (!sig.aborted && s._ep === ep) s._q(r); } }, (m) => {
          if (!sig.aborted && s._ep === ep) void (m.jsonrpc === '2.0' ? s._onMcp(m, sig) : s._onMsg(m, sig));
        }));
        try {
          fr.contentWindow.postMessage({ v: 1, type: 'host.init', initNonce: mt.initNonce, frameId: s._id, protocol, theme, capabilities: s._cp, platform: s._pl(), escapeChords: [...s._ch()] }, '*', [ch.port2]);
          s._br?.onEscapeChords?.(() => { if (!sig.aborted && s._ep === ep) s._post({ type: 'host.chords', chords: [...s._ch()] }); }, sig);
          s._setSt('connected');
        } catch { try { ch.port2.close(); } catch { /* ignore */ } s._q('handshake_failed'); }
      }, { signal: hac.signal });
      s._vp.replaceChildren(fr); fr.src = path;
    } catch (e) { if (!sig.aborted) s._q(eMsg(e, 'boot_failed')); }
  }
  private _foc(): boolean { return this._in || (!!this._if && this.ownerDocument.activeElement === this._if); }
  private _q(r: string): void {
    let detail = clean(r, 160) || 'policy_violation', frameId = this._id, back = this._foc();
    this._td(); this._setSt('fault', `Sandbox stopped (${detail})`);
    if (back && this._rb) foc(this._rb);
    this._emit('imp-error', { frameId, code: 'E_FRAME_QUARANTINED', detail } satisfies FrameErrorDetail);
  }
  private _emit(type: string, detail: unknown): void { this.dispatchEvent(new CustomEvent(type, { bubbles: true, composed: true, cancelable: type === 'imp-frame-chord', detail })); }
  private _rdy(): void { if (this._st === 'connected' || this._st === 'loading') { this._setSt('ready'); this._emit('imp-ready', { frameId: this._id, protocol: this.protocol }); } }
  private _post(m: FrameBridgeMsg | Record<string, unknown>): boolean { return !!this._ep && !this._ep.send(m as Record<string, unknown>); }
  private _rE(reqId: string, code: string, msg = code): void { this._post({ type: 'host.rpc_result', reqId, ok: false, error: { code, message: clean(msg) } }); }
  private _rO(reqId: string, data: unknown): void { if (!this._post({ type: 'host.rpc_result', reqId, ok: true, data })) this._rE(reqId, 'E_OVERSIZE'); }
  private _pt(): void {
    let s = this; if (!s._ep) return;
    let p = s._th(), k = jS(p); if (k === s._ts) return;
    s._ts = k;
    s._post(s.protocol === 'mcp-apps' && s._mi ? { jsonrpc: '2.0', method: 'ui/notifications/host-context-changed', params: buildMcpHostContext(p, s._mh) } : { type: 'host.theme', theme: p });
  }
  private _rsz(h: number): void {
    let s = this; if (s._mh === 'fill') return;
    let now = performance.now(), w = s._lra + 100 - now;
    if (w > 0) { s._ph = h; s._rt ??= setTimeout(() => { s._rt = U; if (s._ac) s._rsz(s._ph); }, w + 1); return; }
    clearTimeout(s._rt); s._rt = U;
    [s._lra, s._h] = [now, clampFrameHeight(h, s._mh, s._h)];
    s.style.setProperty('--_frame-h', `${s._h}px`);
    this._emit('imp-resize', { frameId: s._id, height: s._h }); s._dv?.bumpEpoch();
  }
  private async _rpc(id: string, p: AbortSignal, fn: (s: AbortSignal) => Promise<void>): Promise<void> {
    let s = this;
    if (s._inf.has(id)) return s._q('duplicate_id');
    if (s._inf.size >= 64) return s._rE(id, 'E_BUSY');
    let ac = subAc(p); s._inf.set(id, ac);
    try { await fn(ac.signal); }
    catch (e) { if (!ac.signal.aborted) s._rE(id, 'E_HANDLER_FAILED', eMsg(e)); }
    finally { if (s._inf.get(id) === ac) dropAc(s._inf, id); }
  }
  private async _onMsg(m: Record<string, unknown>, sig: AbortSignal): Promise<void> {
    let s = this, t = m.type, id = m.reqId;
    if (t === 'frame.ready') s._rdy();
    else if (t === 'frame.resize' && typeof m.height === 'number') s._rsz(m.height);
    else if (t === 'frame.cancel' && isS(id)) dropAc(s._inf, id);
    else if (t === 'frame.escape_focus' && isS(m.dir) && ESCAPE_FOCUS_DIRS.has(m.dir)) {
      let ch = m.chord;
      if ((ch === U || (isS(ch) && s._ch().has(ch) && isS(m.nonce) && s._nc && ctEq(m.nonce, s._nc))) && s._foc()) s._esc(m.dir as EscapeFocusDir, ch as FrameChord | undefined);
    } else if (t === 'frame.error' && isS(m.detail)) this._emit('imp-error', { frameId: s._id, code: 'E_GUEST_ERROR', detail: clean(m.detail) });
    else if (t === 'frame.tool_result' && isS(m.callId) && isB(m.ok)) {
      let h = s._pc.get(m.callId);
      if (h) { s._pc.delete(m.callId); h[2](); m.ok ? h[0](m.value) : h[1](new Error(isS(m.error) ? clean(m.error) : 'Failed')); }
    } else if (t === 'frame.tools') {
      let r = s._reg(m.tools, m.state, sig);
      if (isS(id)) r.ok ? s._rO(id, { registered: r.names }) : s._rE(id, r.code, r.message);
      if (!r.ok) this._emit('imp-error', { frameId: s._id, code: r.code, detail: r.message });
    } else if (t === 'frame.dispatch' && isS(id) && isS(m.command)) {
      if (m.args !== U && !isO(m.args)) return s._rE(id, 'E_INVALID_ARGS');
      await s._rpc(id, sig, async (a) => {
        let o = await s._cmd(m.command as string, (m.args as Record<string, unknown>) ?? {}, a);
        if (!a.aborted) o.ok ? s._rO(id, o.value) : s._rE(id, o.code, o.message);
      });
    } else if (t === 'frame.open' && isS(id)) {
      if (!isO(m.intent)) return s._rE(id, 'E_INVALID_ARGS');
      if (!can('ui.navigate', s._cp)) return s._rE(id, 'E_CAP_DENIED');
      let fn = s._br?.onOpen; if (!fn) return s._rE(id, 'E_NO_OPENER');
      await s._rpc(id, sig, async (a) => { let v = await fn(m.intent as JsonObject, a); if (!a.aborted) s._rO(id, v ?? null); });
    } else if (t === 'frame.selection' && (id === U || isS(id))) {
      let sel = m.selection, no = (c: string, msg = c): void => { if (id !== U) s._rE(id, c, msg); };
      if (!isA(sel) || !sel.every((x) => isO(x) && isNE(x.ref) && isNE(x.kind) && (x.mime === U || isS(x.mime)) && (x.label === U || isS(x.label)))) return no('E_INVALID_ARGS');
      if (!can('ui.select', s._cp)) return no('E_CAP_DENIED');
      if (jLen(sel) > 4_096) return no('E_OVERSIZE');
      try { await s._br?.onSelection?.(sel as readonly FrameSelectionRef[]); if (!sig.aborted) { this._emit('imp-selection', { frameId: s._id, selection: sel }); if (id !== U) s._rO(id, true); } }
      catch (e) { if (!sig.aborted) no('E_HANDLER_FAILED', eMsg(e)); }
    } else if (t === 'frame.state' && isS(id) && isS(m.method)) await s._rpc(id, sig, (a) => s._state(id, m.method as string, m.payload, a, sig));
    else s._q('unknown_type');
  }
  private _reg(rt: unknown, rs: unknown, sig: AbortSignal):
    { readonly ok: true; readonly names: readonly string[] } | { readonly ok: false; readonly code: string; readonly message: string } {
    let s = this, no = (code: string, message = code) => ({ ok: false as const, code, message });
    if (!isA(rt)) return no('E_INVALID_SCHEMA');
    if (rt.length > MAX_FRAME_TOOLS) return no('E_FRAME_TOOL_LIMIT');
    if (rs !== U && (!isO(rs) || jLen(rs) > MAX_STATE_BYTES)) return no('E_INVALID_SCHEMA');
    let seen = new Set<string>(), proj: FrameProjectedTool[] = [], specs: FrameToolSpec[] = [], fid = s._id, df = s._br?.toolDoorFloor;
    for (let i = 0; i < rt.length; i++) {
      let d: unknown = rt[i];
      if (!isO(d) || !okSc(d.name) || !/^[a-z0-9][a-z0-9_-]{0,23}$/.test(d.name) || seen.has(d.name)) return no('E_INVALID_TOOL_NAME');
      let rn = d.name, rd = d.door ?? 'read', rc = d.capabilities, rsc = d.argsSchema ?? d.inputSchema;
      if (!isS(d.description) || (d.title !== U && !isS(d.title)) || !isS(rd) || !Object.hasOwn(DR, rd) || (rc !== U && (!isA(rc) || !rc.every(isVC)))) return no('E_INVALID_SCHEMA', rn);
      let sch = rsc !== U ? sanSch(rsc) : EMPTY; if (isS(sch)) return no('E_INVALID_SCHEMA', sch);
      let req = (rc as readonly Capability[]) ?? [],
        fl: DoorClass = req.some((c) => c === 'agent.spawn' || c === 'shell') || d.destructiveHint === true
          ? 'one-way' : !req.every(isReadOnlyCapability) || d.readOnlyHint === false ? 'two-way' : 'read',
        hf = typeof df === 'function' ? df(d as unknown as FrameToolDecl) : df;
      if (hf) fl = maxD(fl, hf);
      let door = maxD(rd as DoorClass, fl), capabilities: readonly Capability[] = frz(req.length ? [...req] : [door === 'read' ? 'ui.read' : 'plugin.action']),
        title = clean(isS(d.title) ? d.title : rn, 80) || rn, desc = clean(d.description, 180) || rn;
      seen.add(rn);
      proj.push(frz({ name: `pane_${fid}_${rn}`, rawName: rn, title, description: sanitizeToolDescription(desc, door), door, capabilities, inputSchema: sch, direct: i < MAX_FRAME_DIRECT_TOOLS }));
      specs.push({ name: rn, title, description: desc, door, doorFloor: fl, capabilities, argsSchema: sch, ...(isB(d.idempotent) && { idempotent: d.idempotent }), run: (a, sg) => s._inv(rn, a, sg) });
    }
    let prev = s._tsp, wm = s._br?.webmcp, tac = (s._ta?.abort(), s._ta = null, subAc(sig));
    if (wm) try { wm.registerFrameTools(s, fid, specs, tac.signal); } catch (e) {
      tac.abort();
      if (prev.length && !sig.aborted) { let rac = subAc(sig); try { wm.registerFrameTools(s, fid, prev, rac.signal); s._ta = rac; } catch { rac.abort(); } }
      let c = (e as { code?: unknown })?.code; return no(isS(c) ? c : 'E_INVALID_SCHEMA', eMsg(e));
    }
    [s._ta, s._tsp, s._tl] = [tac, specs, frz(proj)];
    if (rs !== U) s._gs = rs as JsonObject;
    s._dv?.bumpEpoch();
    return { ok: true, names: proj.map((p) => p.name) };
  }
  private _inv(name: string, args: Record<string, unknown>, sig?: AbortSignal): Promise<unknown> {
    let s = this;
    if (!s._ep || sig?.aborted || s._pc.size >= 64) return Promise.reject(new Error('Unavailable'));
    let callId = `c${++s._cs}`;
    return new Promise((ok, no) => {
      let clr = (): void => { clearTimeout(tm); sig?.removeEventListener('abort', ab); },
        die = (m: string): void => { if (s._pc.delete(callId)) { clr(); no(new Error(m)); } },
        ab = (): void => die('Aborted'), tm = setTimeout(() => die('Timed out'), s._br?.toolTimeoutMs ?? 10_000);
      s._pc.set(callId, [ok, no, clr]); sig?.addEventListener('abort', ab, { once: true });
      if (!s._post({ type: 'host.tool_call', callId, name, args })) die('Failed');
    });
  }
  private _ui<T>(run: () => Promise<T>): Promise<T> { return this._br?.requestUserInteraction ? this._br.requestUserInteraction(run) : run(); }
  private async _cfm(t: FrameProjectedTool, sig?: AbortSignal): Promise<boolean> {
    let s = this; if (s._cp.tainted) return false;
    let ac = sig ? subAc(sig) : new AbortController(), actor = `Sandbox ${s._id}`,
      intent: ConfirmIntent = frz({ commandId: t.name, title: t.title, summary: t.description, target: actor, actionLabel: 'Allow', tone: 'warn', capabilities: t.capabilities, caller: frz({ source: 'frame', actorLabel: actor, paneId: resolvePaneId(s) ?? s._id, tainted: false }) });
    try { return await s._ui(() => (s._br?.confirm ?? requestConfirm)(intent, ac.signal)); } finally { ac.abort(); }
  }
  private async _cmd(cmd: string, args: Record<string, unknown>, signal: AbortSignal): Promise<DispatchResult> {
    let s = this, disp = s._br?.dispatcher ?? defaultDispatcher, cp = s._cp;
    if (!cp.capabilities.length) return fail('E_CAP_DENIED', cmd);
    let hit = disp.resolveCommand(cmd, s);
    if (!hit) return fail('E_NOT_FOUND', cmd);
    if (checkCapabilities(cp, hit.spec.capabilities, hit.spec.door)) return fail('E_CAP_DENIED', cmd);
    let run = (): Promise<DispatchResult> => disp.dispatch(cmd, args, { source: 'frame', actorLabel: `Sandbox ${s._id}`, target: s, paneId: resolvePaneId(s) ?? s._id, manifest: cp, signal });
    return hit.spec.door === 'one-way' ? s._ui(run) : run();
  }
  private async _state(id: string, md: string, p: unknown, sig: AbortSignal, gSig: AbortSignal): Promise<void> {
    let s = this, er = (c: string): void => s._rE(id, c), done = (d: unknown): void => { if (!sig.aborted) s._rO(id, d); };
    if (!isO(p)) return er('E_INVALID_ARGS');
    let cp = s._cp, br = s._br, tr = br?.transport, sid = isNE(p.storeId) ? p.storeId : 'default', sc = p.scope;
    if (sc !== U && !okSc(sc)) return er('E_INVALID_ARGS');
    let ss: string[] = sc !== U ? [sc] : [];
    if (md === 'read') {
      let q = isO(p.query) ? p.query : p;
      if (!rdScopes(q, true, ss) || ss.length > 65) return er('E_INVALID_ARGS');
      if (!ss.length || ss.some((x) => !canRead(x, cp))) return er('E_CAP_DENIED');
      return tr ? done(await tr.read(sid, q as unknown as TransportReadQuery, sig)) : er('E_NOT_FOUND');
    }
    if (md === 'commit') {
      let ops = p.ops ?? [], pre = p.preconditions ?? [];
      if (!isA(ops) || !isA(pre)) return er('E_INVALID_ARGS');
      for (let o of ops) { let x = varScope(o, false); if (!x) return er('E_INVALID_ARGS'); ss.push(x); }
      for (let o of pre) { let x = varScope(o, true); if (!x) return er('E_INVALID_ARGS'); if (!canRead(x, cp)) return er('E_CAP_DENIED'); }
      if (!ss.length || ss.some((x) => !canWrite(x, cp))) return er('E_CAP_DENIED');
      if (!tr) return er('E_NOT_FOUND');
      let clientOpId = isNE(p.clientOpId) ? p.clientOpId : mintClientOpId();
      if (s._ops.size >= 256) s._ops.delete(s._ops.values().next().value!); s._ops.add(`${sid}\0${clientOpId}`);
      return done(await tr.commit({ storeId: sid, clientOpId, ops: ops as TransportCommitRequest['ops'], preconditions: pre as TransportCommitRequest['preconditions'] }, sig));
    }
    if (md === 'probeOp') {
      let opId = p.clientOpId;
      if (!isNE(opId) || opId.length > 128) return er('E_INVALID_ARGS');
      let rd = (sc === U || okSt(sc, cp)) && (canRead('ops', cp) || canRead('sync_meta', cp) || (hasRd(cp) && (s._ops.has(`${sid}\0${opId}`) || !!br?.canProbe)));
      if (!rd || (br?.canProbe && !okFn(() => br.canProbe!(sid, opId)))) return er('E_CAP_DENIED');
      return tr?.probeOp ? done(await tr.probeOp(sid, opId, sig)) : er('E_NOT_FOUND');
    }
    if (md === 'sub') {
      let subId = p.subId ?? id, seq = p.sinceSeq, rsc = p.scopes, cur: Record<string, unknown> = { storeId: sid, sinceSeq: seq };
      if (!isNE(subId) || subId.length > 128 || !isSeq(seq) || (rsc !== U && (!isA(rsc) || !rsc.length || rsc.length > 64 || !rsc.every(okSc)))) return er('E_INVALID_ARGS');
      for (let k of ['storeUid', 'storeEpoch', 'schemaVersion']) {
        let v = p[k]; if (v === U) continue;
        if (v !== null && !(k === 'schemaVersion' ? isSeq(v) : isS(v))) return er('E_INVALID_ARGS');
        cur[k] = v;
      }
      let rs = sc !== U || rsc !== U ? [...ss, ...(rsc ?? [])] : U, c = cur as SyncCursor;
      if (!okRs(rs, cp) || (br?.canSubscribe && !okFn(() => br.canSubscribe!(c)))) return er('E_CAP_DENIED');
      if (s._sub.has(subId)) return er('E_INVALID_ARGS'); if (s._sub.size >= 64) return er('E_BUSY'); if (!tr) return er('E_NOT_FOUND');
      let sac = subAc(gSig); s._sub.set(subId, sac);
      try {
        tr.connect(c, (raw) => {
          if (s._sub.get(subId) !== sac || sac.signal.aborted) return;
          let v = filterFrameSyncEvent(raw, s._cp, sid, rs);
          if (v && s._br?.filterEvent) try { v = s._br.filterEvent(v, c); } catch { return; }
          if (v && !s.sendSync(v, subId) && s._ep && !s._ep.closed) {
            if (v.kind === 'delta') s.sendSync({ kind: 'resync', storeId: sid, reason: 'gap_exceeded', headSeq: v.lastSeq }, subId);
            else if (v.kind === 'status') s.sendSync({ kind: 'status', state: v.state }, subId);
          }
        }, sac.signal);
      } catch (e) { dropAc(s._sub, subId); throw e; }
      return done({ subId });
    }
    if (md === 'unsub') return isNE(p.subId) ? s._rO(id, dropAc(s._sub, p.subId)) : er('E_INVALID_ARGS');
    if (md === 'local') {
      let op = p.op, k = p.key, ls = br?.localState ?? s._loc;
      if ((op !== 'get' && op !== 'set') || !okSc(k) || k.length > 128) return er('E_INVALID_ARGS');
      if (op === 'get') return canRead(`local:${k}`, cp) ? s._rO(id, ls.get(k) ?? null) : er('E_CAP_DENIED');
      if (!canWrite(`local:${k}`, cp)) return er('E_CAP_DENIED');
      let v = (p.value ?? null) as JsonValue;
      if (jLen(v) > MAX_STATE_BYTES || (!br?.localState && !s._loc.has(k) && s._loc.size >= 64)) return er('E_OVERSIZE');
      ls.set(k, v); return s._rO(id, true);
    }
    er('E_INVALID_ARGS');
  }
  private async _onMcp(m: Record<string, unknown>, sig: AbortSignal): Promise<void> {
    let s = this, id = isS(m.id) || isN(m.id) ? m.id : U, md = isS(m.method) ? m.method : '', pr = m.params === U ? {} : isO(m.params) ? m.params : null,
      rep = (result: unknown): boolean => id === U || s._post({ jsonrpc: '2.0', id, result }),
      err = (code: number, msg: string, c?: string): void => { if (id !== U) s._post({ jsonrpc: '2.0', id, error: { code, message: clean(msg), ...(c && { data: { code: c } }) } }); },
      okT = (v: unknown): void => { if (!rep({ content: [{ type: 'text', text: jS(v ?? null) }], ...(isO(v) && { structuredContent: v }), isError: false })) err(-32000, 'E_OVERSIZE', 'E_OVERSIZE'); };
    if (!md || !pr) return err(-32600, 'Invalid Request');
    if (md === 'ui/initialize') {
      let th = s._th(); [s._mi, s._ts] = [true, jS(th)];
      rep({ protocolVersion: MCP_APPS_PROTOCOL_VERSION, hostInfo: { name: IMP_FRAME_TAG, version: '2.0.0' }, hostCapabilities: { serverTools: {}, logging: {} }, hostContext: buildMcpHostContext(th, s._mh) });
    } else if (md === 'ui/notifications/initialized') s._rdy();
    else if (md === 'ui/notifications/size-changed' && typeof pr.height === 'number') s._rsz(pr.height);
    else if (md === 'notifications/message' || md === 'ui/message') rep({});
    else if (md === 'tools/call') {
      let n = pr.name, a = pr.arguments === U ? {} : isO(pr.arguments) ? pr.arguments : null;
      if (!okSc(n) || !a) return err(-32602, 'E_INVALID_ARGS', 'E_INVALID_ARGS');
      if (s._br?.mcpCallTool) {
        if (!can(`plugin.action:${n}`, s._cp)) return err(-32001, 'E_CAP_DENIED', 'E_CAP_DENIED');
        try { let v = await s._br.mcpCallTool(n, a, sig); if (!sig.aborted) okT(v); }
        catch (e) { if (!sig.aborted) err(-32000, eMsg(e), 'E_HANDLER_FAILED'); }
      } else { let r = await s._cmd(n, a, sig); if (!sig.aborted) r.ok ? okT(r.value) : err(-32001, r.message, r.code); }
    } else err(-32601, `Method not found: ${md}`);
  }
  private _esc(dir: EscapeFocusDir, chord?: FrameChord): void {
    let s = this; if (s._rg) return;
    s._rg = true; s._si(false);
    try {
      let doc = s.ownerDocument, r = dir === 'region' ? cycleFocusRegion(1, doc) : null;
      if (!r || s.contains(r)) {
        let list = [...doc.querySelectorAll<HTMLElement>(TAB)].filter((el) => !s.contains(el) && !el.hasAttribute('data-focus-sentinel') && el.tabIndex >= 0 && !(el as HTMLButtonElement).disabled && !isElementInert(el) && isElementVisible(el)),
          ord = dir === 'prev' ? list.reverse() : list, bit = dir === 'prev' ? 2 : 4,
          tgt = ord.find((el) => s.compareDocumentPosition(el) & bit) ?? ord[0];
        if (tgt) foc(tgt);
      }
    } finally { s._rg = false; }
    if (chord) this._emit('imp-frame-chord', { frameId: s._id, chord, dir } satisfies FrameChordEventDetail);
  }
}

if (globalThis.customElements && !customElements.get(IMP_FRAME_TAG)) customElements.define(IMP_FRAME_TAG, ImpFrame);
declare global { interface HTMLElementTagNameMap { 'imp-frame': ImpFrame; } }
