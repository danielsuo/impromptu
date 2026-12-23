// <imp-frame> — blob-free HTTP-CSP opaque sandbox, private MessageChannel & SEP-1865 MCP Apps host (ui/SPEC.md §7.2.6, §7.3 #100).
import { type ImpClient, createImpClient, getDefaultImpClient } from '../core/client';
import { type DispatchResult, type Dispatcher, type JsonSchema, MAX_SCHEMA_DEPTH, defaultDispatcher, mintClientOpId, validateJsonSchema } from '../core/dispatch';
import { type Capability, type CapabilityManifest, type ConfirmIntent, type DoorClass, can, canRead, canWrite, clampTaintedManifest, isReadOnlyCapability, requestConfirm } from '../core/doors';
import { type DrivableHandle, type JsonObject, type JsonValue, MAX_STATE_BYTES, attachDrivable } from '../core/drivable';
import { cycleFocusRegion, ensureFocusVisible, isElementInert, isElementVisible, resolvePaneId } from '../core/focus';
import { isPlainObject, isProtoKey, isValidCapability, utf8 } from '../core/mount';
import { attachPress } from '../core/press';
import { DEFAULT_FRAME_BURST, DEFAULT_FRAME_MAX_BYTES, DEFAULT_FRAME_RATE, type EscapeFocusDir, createFrameChannel } from '../core/transports/frame';
import type { InboundSyncEvent, SyncTransport, TransportCommitRequest, TransportReadQuery } from '../core/transports/store';
import { type FrameToolSpec, MAX_FRAME_DIRECT_TOOLS, MAX_FRAME_TOOLS, type WebMcpRegistry, sanitizeToolDescription } from '../core/webmcp/registry';
import { type ResolvedTheme, THEME_TOKEN_NAMES, type ThemeTokenName, onThemeChange, resolveTheme } from '../theme/index';

export const IMP_FRAME_TAG = 'imp-frame', MCP_APPS_PROTOCOL_VERSION = '2026-01-26';
export const MIN_FRAME_HEIGHT = 48, DEFAULT_FRAME_MAX_HEIGHT = 640, FRAME_RESIZE_INTERVAL_MS = 100;
const frz = Object.freeze, isA = Array.isArray;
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
/** Private MessageChannel (port1 <-> port2) messages after the single nonced frame.hello handshake (zero frame.confirm). */
export type FrameBridgeMsg =
  | { readonly v: 1; readonly type: 'host.theme'; readonly theme: ThemeBridgePayload }
  | { readonly v: 1; readonly type: 'host.sync'; readonly event: InboundSyncEvent }
  | { readonly v: 1; readonly type: 'host.tool_call'; readonly callId: string; readonly name: string; readonly args: Record<string, unknown> }
  | { readonly v: 1; readonly type: 'host.rpc_result'; readonly reqId: string; readonly ok: boolean; readonly data?: unknown; readonly error?: { readonly code: string; readonly message: string } }
  | { readonly v: 1; readonly type: 'frame.ready' } | { readonly v: 1; readonly type: 'frame.resize'; readonly height: number }
  | { readonly v: 1; readonly type: 'frame.tools'; readonly tools: readonly FrameToolDecl[]; readonly state?: JsonObject; readonly reqId?: string }
  | { readonly v: 1; readonly type: 'frame.tool_result'; readonly callId: string; readonly ok: boolean; readonly value?: unknown; readonly error?: string }
  | { readonly v: 1; readonly type: 'frame.dispatch'; readonly reqId: string; readonly command: string; readonly args?: Record<string, unknown> }
  | { readonly v: 1; readonly type: 'frame.state'; readonly reqId: string; readonly method: 'read' | 'commit' | 'local'; readonly payload: unknown }
  | { readonly v: 1; readonly type: 'frame.escape_focus'; readonly dir: EscapeFocusDir } | { readonly v: 1; readonly type: 'frame.error'; readonly detail: string };
export interface FrameMintRequest { readonly title: string; readonly protocol: FrameProtocol; readonly srcHtml?: string; readonly srcModule?: string; readonly srcUrl?: string; }
export interface FrameMintResult { readonly url: string; readonly initNonce: string; }
export type FrameMinter = (req: FrameMintRequest, signal: AbortSignal) => Promise<FrameMintResult>;
export interface FrameLocalStore { get(key: string): JsonValue | undefined; set(key: string, value: JsonValue): void; }
export interface FrameErrorDetail { readonly frameId: string; readonly code: string; readonly detail: string; }
export interface FrameHostBridge {
  readonly client?: ImpClient; readonly minter?: FrameMinter; readonly dispatcher?: Dispatcher; readonly webmcp?: WebMcpRegistry; readonly transport?: SyncTransport;
  readonly localState?: FrameLocalStore; readonly toolDoorFloor?: DoorClass | ((decl: FrameToolDecl) => DoorClass); readonly toolTimeoutMs?: number;
  readonly resolveUiUrl?: (uiUrl: string, signal: AbortSignal) => Promise<Pick<FrameMintRequest, 'srcHtml' | 'srcModule' | 'srcUrl'>>;
  readonly confirm?: (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>;
  readonly requestUserInteraction?: <T>(run: () => Promise<T>) => Promise<T>;
  readonly mcpCallTool?: (name: string, args: Record<string, unknown>, signal: AbortSignal) => Promise<unknown>;
}

const Host: typeof HTMLElement = typeof HTMLElement !== 'undefined' ? HTMLElement : (class {} as unknown as typeof HTMLElement);
const ESC_DIRS = new Set<string>(['prev', 'next', 'region']);
const SCHEMA_TYPES = new Set(['object', 'array', 'string', 'number', 'integer', 'boolean', 'null']);
const SCHEMA_KEYS = new Set(['type', 'description', 'properties', 'required', 'enum', 'items', 'minimum', 'maximum', 'maxLength', 'maxItems', 'additionalProperties']);
const DOOR_RANK: Readonly<Record<DoorClass, number>> = { read: 0, 'two-way': 1, 'one-way': 2 };
const TOOL_SEG_RE = /^[a-z0-9][a-z0-9_-]{0,23}$/, FRAME_CAP_PATH_RE = /^\/api\/frame\/[0-9a-f]{32}$/, NONCE_RE = /^[0-9a-f]{32,128}$/;
const EMPTY_SCHEMA: JsonSchema = frz({ type: 'object', additionalProperties: false });
const NON_COLOR_FALLBACK: Readonly<Record<string, string>> = { '--imp-measure': '68ch', '--imp-border-width': '1px', '--imp-radius-sm': '6px', '--imp-radius-md': '8px', '--imp-radius-lg': '12px', '--imp-ease-standard': 'cubic-bezier(0.2, 0, 0, 1)', '--imp-ease-spring': 'cubic-bezier(0.32, 0.72, 0, 1)' };
const TAB_SEL = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),summary,[contenteditable]:not([contenteditable="false"]),[tabindex]';
const UPGRADE = ['title', 'srcHtml', 'srcModule', 'srcUrl', 'protocol', 'capabilities', 'maxHeight', 'hostBridge'] as const;
const READ_KINDS = new Set(['nodes', 'table', 'node', 'table_get', 'edges', 'tag_counts', 'sync_meta', 'snapshot']);
const NODE_OPS = new Set(['PutNode', 'PatchNode', 'DeleteNode', 'AddTags', 'RemoveTags']), TABLE_OPS = new Set(['TablePut', 'TablePatch', 'TableDelete']);
let frameSeq = 0;

const maxDoor = (a: DoorClass, b: DoorClass): DoorClass => (DOOR_RANK[a] >= DOOR_RANK[b] ? a : b);
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isNonEmpty = (v: unknown): v is string => isStr(v) && v.length > 0;
const errMsg = (e: unknown, fb: string): string => (e instanceof Error ? e.message : fb);
const subAbort = (parent: AbortSignal): AbortController => { const c = new AbortController(); parent.addEventListener('abort', () => c.abort(), { once: true, signal: c.signal }); return c; };
const failRes = (code: Extract<DispatchResult, { ok: false }>['code'], message: string): DispatchResult => ({ ok: false, code, message, clientOpId: mintClientOpId() });
const cleanText = (s: string, max = 200): string =>
  s.replace(/[\x00-\x1f\x7f-\x9f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g, ' ')
    .replace(/!?\[([^\]]*)\](?:\([^)]*\)|\[[^\]]*\])/g, '$1').replace(/(?:https?|javascript|data|vbscript|blob|file|ui):[^\s)>]*/gi, '')
    .replace(/(^|\s)\/\/[^\s)>]*/g, '$1').replace(/\s+/g, ' ').trim().slice(0, max);
function ctEq(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let d = 0; for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i); return d === 0;
}
export const resolveFrameProtocol = (explicit: FrameProtocol | undefined, srcUrl: string | undefined): FrameProtocol =>
  explicit === 'imp' || explicit === 'mcp-apps' ? explicit : srcUrl?.trimStart().startsWith('ui://') ? 'mcp-apps' : 'imp';
export const clampFrameHeight = (raw: number, maxHeight: number, fallback = MIN_FRAME_HEIGHT): number =>
  Math.min(Math.max(MIN_FRAME_HEIGHT, isNum(maxHeight) ? Math.round(maxHeight) : DEFAULT_FRAME_MAX_HEIGHT), Math.max(MIN_FRAME_HEIGHT, Math.round(isNum(raw) ? raw : fallback)));
export const sanitizeFrameToolDescription = (raw: string, door: DoorClass): string => sanitizeToolDescription(cleanText(raw, 200), door);

function sanitizeSchema(raw: unknown, depth = 0): JsonSchema | string {
  if (depth > MAX_SCHEMA_DEPTH) return `schema depth > ${MAX_SCHEMA_DEPTH}`;
  if (!isPlainObject(raw)) return 'invalid schema';
  const out: Record<string, unknown> = {};
  for (const k of Object.keys(raw)) {
    const v = raw[k];
    if (isProtoKey(k) || !SCHEMA_KEYS.has(k)) return 'invalid schema key';
    if (k === 'type') { if (!isStr(v) || !SCHEMA_TYPES.has(v)) return 'invalid type'; out[k] = v; }
    else if (k === 'description') { if (!isStr(v)) return 'invalid description'; out[k] = cleanText(v, 200); }
    else if (k === 'additionalProperties') { if (typeof v !== 'boolean') return 'invalid additionalProperties'; out[k] = v; }
    else if (k === 'required') { if (!isA(v) || v.some((r) => !isStr(r) || isProtoKey(r))) return 'invalid required'; out[k] = frz([...v]); }
    else if (k === 'enum') { if (!isA(v) || v.some((x) => !isStr(x) && typeof x !== 'boolean' && !isNum(x))) return 'invalid enum'; out[k] = frz([...v]); }
    else if (k === 'properties') {
      if (!isPlainObject(v)) return 'invalid properties';
      const p: Record<string, JsonSchema> = {};
      for (const pk of Object.keys(v)) { if (isProtoKey(pk)) return 'invalid key'; const s = sanitizeSchema(v[pk], depth + 1); if (isStr(s)) return s; p[pk] = s; }
      out[k] = frz(p);
    } else if (k === 'items') { const s = sanitizeSchema(v, depth + 1); if (isStr(s)) return s; out[k] = s; }
    else { if (!isNum(v)) return 'invalid bound'; out[k] = v; }
  }
  return frz(out) as JsonSchema;
}
export const validateFrameToolSchema = (raw: unknown, depth = 0): string | null => { const r = sanitizeSchema(raw, depth); return isStr(r) ? r : null; };

function collectReadScopes(q: unknown, top: boolean, out: string[]): boolean {
  if (!isPlainObject(q) || !isStr(q['kind']) || !READ_KINDS.has(q['kind'])) return false;
  const k = q['kind'];
  if (k === 'snapshot') return top && isA(q['reads']) && q['reads'].length > 0 && q['reads'].every((c) => collectReadScopes(c, false, out));
  if (k === 'table' || k === 'table_get') {
    if (!isNonEmpty(q['table']) || isProtoKey(q['table']) || (k === 'table_get' && !isStr(q['pk']) && !isNum(q['pk']))) return false;
    out.push(q['table']); return true;
  }
  if ((k === 'node' && !isNonEmpty(q['id'])) || (k === 'edges' && (!isNonEmpty(q['nodeId']) || (q['dir'] !== 'out' && q['dir'] !== 'in')))) return false;
  out.push(k); return true;
}
function singleVariantScope(obj: unknown, isPre: boolean): string {
  if (!isPlainObject(obj)) return '';
  const keys = Object.keys(obj), k = keys.length === 1 ? keys[0]! : '', v = k ? obj[k] : undefined;
  if (!isPlainObject(v)) return '';
  const s = isPre ? (k === 'TableVersion' ? v['table'] : k === 'NodeVersion' ? 'nodes' : k === 'EdgeExists' ? 'edges' : '')
    : TABLE_OPS.has(k) ? v['table'] : k === 'EmitEvent' ? v['kind'] : NODE_OPS.has(k) ? 'nodes' : k === 'PutEdge' || k === 'DeleteEdge' ? 'edges' : '';
  return isNonEmpty(s) && !isProtoKey(s) ? s : '';
}

function verifyInbound(root: unknown, cap: number): string | null {
  const allowNan = isPlainObject(root) && root['v'] === 1 && root['type'] === 'frame.resize', seen = new Set<object>();
  let bytes = 0;
  const addStr = (s: string, pad: number): boolean => (bytes += pad, s.length <= cap - bytes && (bytes += utf8.encode(s).byteLength) <= cap);
  const walk = (v: unknown, d: number, key: string): string | null => {
    if (d > 24) return 'max_depth';
    if (typeof v === 'number') return !Number.isFinite(v) && !(allowNan && d === 1 && key === 'height') ? 'non_finite' : (bytes += 8) > cap ? 'max_bytes' : null;
    if (v == null || typeof v === 'boolean') return (bytes += 8) > cap ? 'max_bytes' : null;
    if (isStr(v)) return addStr(v, 2) ? null : 'max_bytes';
    if (typeof v !== 'object') return 'non_cloneable';
    if (typeof SharedArrayBuffer === 'function' && (v instanceof SharedArrayBuffer || (ArrayBuffer.isView(v) && v.buffer instanceof SharedArrayBuffer))) return 'shared_buffer';
    if (v instanceof ArrayBuffer || ArrayBuffer.isView(v)) return (bytes += ArrayBuffer.isView(v) ? v.buffer.byteLength : v.byteLength) > cap ? 'max_bytes' : null;
    if (seen.has(v)) return 'cycle';
    if (!isA(v) && !isPlainObject(v)) return 'non_plain';
    if ((bytes += 2) > cap) return 'max_bytes';
    seen.add(v);
    if (isA(v)) { for (const x of v) { const e = walk(x, d + 1, ''); if (e) return e; } }
    else for (const k of Object.keys(v)) { if (isProtoKey(k)) return 'forbidden_key'; if (!addStr(k, 3)) return 'max_bytes'; const e = walk(v[k], d + 1, k); if (e) return e; }
    seen.delete(v); return null;
  };
  return walk(root, 0, '');
}

export function buildThemeBridgePayload(t: ResolvedTheme, target?: Element | null): ThemeBridgePayload {
  const doc = target?.ownerDocument ?? (typeof document !== 'undefined' ? document : undefined);
  const root = doc?.documentElement ?? null, cs = root && doc?.defaultView ? doc.defaultView.getComputedStyle(root) : null;
  const tokens = {} as Record<ThemeTokenName, string>, cols = t.colors as Readonly<Record<string, string | undefined>>;
  for (const n of THEME_TOKEN_NAMES) {
    tokens[n] = cols[n] ?? (cs?.getPropertyValue(n).trim() || (n === '--imp-font-sans' ? t.fontSans : n === '--imp-font-mono' ? t.fontMono : NON_COLOR_FALLBACK[n] ?? 'none'));
  }
  let dir: 'ltr' | 'rtl' | null = null;
  for (let el: Element | null = target ?? root; el; el = el.parentElement) { const d = el.getAttribute('dir'); if (d === 'rtl' || d === 'ltr') { dir = d; break; } }
  return frz({
    id: t.id, scheme: t.scheme, colorScheme: t.scheme, contrast: t.contrast, density: t.density, textScale: t.textScale,
    motionScale: t.motionScale, reducedMotion: t.reducedMotion, forcedColors: t.forcedColors,
    dir: dir ?? (cs?.direction === 'rtl' ? 'rtl' : 'ltr'), tokens: frz(tokens),
  });
}

export const buildMcpHostContext = (p: ThemeBridgePayload, maxHeight: number | 'fill'): JsonObject => ({
  theme: p.scheme, colorScheme: p.scheme, contrast: p.contrast, density: p.density, textScale: p.textScale,
  motionScale: p.motionScale, reducedMotion: p.reducedMotion, forcedColors: p.forcedColors, dir: p.dir,
  displayMode: maxHeight === 'fill' ? 'fullscreen' : 'inline',
  ...(isNum(maxHeight) ? { containerDimensions: { maxHeight } } : {}),
  styles: { variables: p.tokens as Readonly<Record<string, string>> },
});

export const createHttpFrameMinter = (o: { readonly client?: ImpClient; readonly endpoint?: string; readonly fetch?: typeof fetch } = {}): FrameMinter => async (req, signal) => {
  const r = await (o.client ?? (o.fetch ? createImpClient({ fetch: o.fetch }) : getDefaultImpClient())).fetch(o.endpoint ?? '/api/frame', { method: 'POST', cache: 'no-store', headers: { 'content-type': 'application/json' }, body: JSON.stringify(req), signal });
  if (!r.ok) throw new Error(`Frame mint failed (${r.status})`);
  const d: unknown = await r.json();
  if (!isPlainObject(d) || !isStr(d['url']) || !isStr(d['initNonce'])) throw new Error('Invalid frame mint payload');
  return { url: d['url'], initNonce: d['initNonce'] };
};
let defaultMinter: FrameMinter = createHttpFrameMinter();
export const setDefaultFrameMinter = (minter: FrameMinter): FrameMinter => { const prev = defaultMinter; defaultMinter = minter; return prev; };
function validateMintedUrl(raw: string, href: string, bu = ''): string {
  const b = new URL(href), u = new URL(raw.trim(), href), p = u.pathname, bp = bu ? new URL(bu, href).pathname.replace(/\/+$/, '') : '';
  if (!/^https?:$/.test(u.protocol) || u.origin !== b.origin || !FRAME_CAP_PATH_RE.test(bp ? (p.startsWith(bp + '/') ? p.slice(bp.length) : '') : p) || u.search || u.hash) throw new Error('Invalid frame cap URL');
  return p;
}

export class ImpFrame extends Host {
  static readonly observedAttributes = ['title', 'src-html', 'src-module', 'src-url', 'protocol', 'max-height', 'dir'] as const;
  private _fid = `f${++frameSeq}`; private _title = ''; private _fault = ''; private _ts = '';
  private _sh: string | undefined; private _sm: string | undefined; private _su: string | undefined;
  private _pr: FrameProtocol | undefined; private _bridge: FrameHostBridge | undefined;
  private _caps: CapabilityManifest = DEFAULT_FRAME_CAPABILITIES; private _mh: number | 'fill' = DEFAULT_FRAME_MAX_HEIGHT;
  private _status: FrameStatus = 'empty'; private _height = 160; private _lra = -1e9; private _callSeq = 0; private _rt: ReturnType<typeof setTimeout> | undefined; private _ph = 0;
  private _mcpInit = false; private _refl = false; private _routing = false; private _inFrame = false;
  private _ac: AbortController | null = null; private _genAc: AbortController | null = null; private _toolsAc: AbortController | null = null;
  private _mo: MutationObserver | null = null; private _port: MessagePort | null = null; private _iframe: HTMLIFrameElement | null = null;
  private _be: HTMLSpanElement | null = null; private _ae: HTMLSpanElement | null = null;
  private _vp: HTMLDivElement | null = null; private _emptyEl: HTMLDivElement | null = null;
  private _faultEl: HTMLDivElement | null = null; private _fd: HTMLParagraphElement | null = null;
  private _rb: HTMLButtonElement | null = null; private _drv: DrivableHandle | null = null;
  private _tools: readonly FrameProjectedTool[] = []; private _tsp: readonly FrameToolSpec[] = []; private _gs: JsonObject | undefined;
  private readonly _local = new Map<string, JsonValue>();
  private readonly _pc = new Map<string, [ok: (v: unknown) => void, no: (e: Error) => void, clr: () => void]>();

  get frameId(): string { return this._fid; }
  get status(): FrameStatus { return this._status; }
  get height(): number { return this._height; }
  get faultReason(): string { return this._fault; }
  get iframeElement(): HTMLIFrameElement | null { return this._iframe; }
  get projectedTools(): readonly FrameProjectedTool[] { return this._tools; }
  override get title(): string { return this._title || (this.getAttribute('title') ?? ''); }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this._setAttr('title', null); if (this._iframe) this._iframe.title = this._label(); this._drv?.bumpEpoch(); }
  get srcHtml(): string | undefined { return this._sh; }
  set srcHtml(v: string | undefined) { if (this._sh !== v) { this._sh = v; if (this._ac) this._boot(); } }
  get srcModule(): string | undefined { return this._sm; }
  set srcModule(v: string | undefined) { if (this._sm !== v) { this._sm = v; if (this._ac) this._boot(); } }
  get srcUrl(): string | undefined { return this._su; }
  set srcUrl(v: string | undefined) { if (this._su !== v) { this._su = v; if (this._ac) this._boot(); } }
  get protocol(): FrameProtocol { return resolveFrameProtocol(this._pr, this._su); }
  set protocol(v: FrameProtocol | undefined) { const n = v === 'imp' || v === 'mcp-apps' ? v : undefined; if (this._pr !== n) { this._pr = n; this._setAttr('protocol', n ?? null); if (this._ac) this._boot(); } }
  get capabilities(): CapabilityManifest { return this._caps; }
  set capabilities(v: CapabilityManifest | undefined) {
    this._caps = v && isPlainObject(v) && isA(v.capabilities) && v.capabilities.every(isValidCapability)
      ? frz({ capabilities: frz([...v.capabilities]), ...(isA(v.reads) ? { reads: frz(v.reads.filter(isStr)) } : {}), ...(isA(v.writes) ? { writes: frz(v.writes.filter(isStr)) } : {}), tainted: Boolean(v.tainted) })
      : DEFAULT_FRAME_CAPABILITIES;
    this._setAttr('data-tainted', this._effCaps().tainted ? 'true' : null); this._drv?.bumpEpoch();
  }
  get maxHeight(): number | 'fill' { return this._mh; }
  set maxHeight(v: number | 'fill' | undefined) {
    const n: number | 'fill' = v === 'fill' ? 'fill' : isNum(v) ? Math.max(MIN_FRAME_HEIGHT, Math.round(v)) : DEFAULT_FRAME_MAX_HEIGHT;
    if (this._mh !== n) { this._mh = n; this._setAttr('max-height', String(n)); this._applyLayout(); this._drv?.bumpEpoch(); }
  }
  get hostBridge(): FrameHostBridge | undefined { return this._bridge; }
  set hostBridge(v: FrameHostBridge | undefined) { this._bridge = v; }

  connectedCallback(): void {
    const rec = this as unknown as Record<string, unknown>;
    for (const k of UPGRADE) if (Object.prototype.hasOwnProperty.call(rec, k)) { const v = rec[k]; delete rec[k]; rec[k] = v; }
    for (const a of ImpFrame.observedAttributes) if (this.hasAttribute(a)) this._syncAttr(a, this.getAttribute(a), false);
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    this._ensureDom(ac.signal); this._setAttr('data-tainted', this._effCaps().tainted ? 'true' : null); this._applyLayout();
    onThemeChange(() => this._pushTheme(), { signal: ac.signal });
    if (typeof MutationObserver === 'function') {
      this._mo?.disconnect(); this._mo = new MutationObserver(() => this._pushTheme());
      this._mo.observe(this.ownerDocument.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-scheme', 'data-contrast', 'data-motion', 'dir', 'style'] });
    }
    this._drv = attachDrivable(this, {
      kind: 'frame', label: () => this._label(), tainted: () => Boolean(this._effCaps().tainted),
      state: () => ({ frameId: this._fid, protocol: this.protocol, status: this._status, height: this._height, maxHeight: this._mh, tainted: Boolean(this._effCaps().tainted), toolCount: this._tools.length, ...(this._fault ? { fault: this._fault } : {}), ...(this._gs ? { guestState: this._gs } : {}) }),
      commands: [{ id: 'frame.reload', title: 'Reload frame', description: 'Reloads the sandboxed frame with a fresh nonce and channel', door: 'two-way', capabilities: ['ui.navigate'], run: () => (this.reload(), true) }],
    }, { signal: ac.signal });
    this._boot();
  }
  connectedMoveCallback(): void { /* preserve active MessageChannel across atomic moveBefore() */ }
  disconnectedCallback(): void { this._td(); this._local.clear(); this._mo?.disconnect(); this._mo = null; this._ac?.abort(); this._ac = null; this._drv = null; }
  attributeChangedCallback(name: string, prev: string | null, next: string | null): void { if (prev !== next && !this._refl) { this._syncAttr(name, next, Boolean(this._ac)); this._drv?.bumpEpoch(); } }
  reload(): void { if (this._ac) { this._fid = `f${++frameSeq}`; this._boot(); } }
  sendSync(event: InboundSyncEvent): boolean { return this._post({ v: 1, type: 'host.sync', event }); }
  async callTool(name: string, args: Record<string, unknown> = {}, signal?: AbortSignal): Promise<DispatchResult> {
    const pfx = `pane_${this._fid}_`, tool = this._tools.find((t) => t.name === name || t.name === `${pfx}${name}`);
    if (!tool) return failRes('E_NOT_FOUND', name);
    const bad = validateJsonSchema(tool.inputSchema, args); if (bad) return failRes('E_INVALID_ARGS', bad);
    if (this._effCaps().tainted && tool.door !== 'read') return failRes('E_CAP_DENIED', tool.name);
    if (tool.door === 'one-way') {
      let ok = false;
      try { ok = await this._confirmOneWay(tool, signal); } catch (err) { return failRes('E_HANDLER_FAILED', errMsg(err, 'Confirm failed')); }
      if (!ok || signal?.aborted) return failRes('E_CANCELLED', tool.name);
      if (this._effCaps().tainted) return failRes('E_CAP_DENIED', tool.name);
    }
    try { return { ok: true, value: await this._invokeGuestTool(tool.rawName, args, signal), clientOpId: mintClientOpId(), outcome: 'applied' }; }
    catch (err) { return failRes('E_HANDLER_FAILED', errMsg(err, 'Tool failed')); }
  }
  private _label(): string { return this._title.trim() || this.getAttribute('aria-label')?.trim() || 'Sandboxed frame'; }
  private _effCaps(): CapabilityManifest { return clampTaintedManifest(this._caps); }
  private _setAttr(k: string, v: string | null): void { this._refl = true; if (v === null) this.removeAttribute(k); else this.setAttribute(k, v); this._refl = false; }
  private _syncAttr(name: string, next: string | null, live: boolean): void {
    if (name === 'title' && next !== null) { this._title = next; this._setAttr('title', null); if (this._iframe) this._iframe.title = this._label(); }
    else if (name === 'src-html' && (live || this._sh === undefined)) { this._sh = next ?? undefined; if (live) this._boot(); }
    else if (name === 'src-module' && (live || this._sm === undefined)) { this._sm = next ?? undefined; if (live) this._boot(); }
    else if (name === 'src-url' && (live || this._su === undefined)) { this._su = next ?? undefined; if (live) this._boot(); }
    else if (name === 'protocol' && (live || this._pr === undefined)) { this._pr = next === 'imp' || next === 'mcp-apps' ? next : undefined; if (live) this._boot(); }
    else if (name === 'max-height') {
      const n = next !== null && next.trim() !== '' ? Number(next) : NaN;
      this._mh = next === 'fill' ? 'fill' : Number.isFinite(n) ? Math.max(MIN_FRAME_HEIGHT, Math.round(n)) : DEFAULT_FRAME_MAX_HEIGHT;
      if (live) this._applyLayout();
    } else if (name === 'dir' && live) this._pushTheme();
  }

  private _ensureDom(signal: AbortSignal): void {
    if (!this._vp) {
      const doc = this.ownerDocument;
      const mk = <K extends keyof HTMLElementTagNameMap>(tag: K, part: string, text?: string): HTMLElementTagNameMap[K] => {
        const el = doc.createElement(tag); el.dataset['part'] = part; if (text) el.textContent = text; return el;
      };
      const mkSen = (part: string): HTMLSpanElement => { const s = mk('span', part); s.dataset['focusSentinel'] = ''; s.setAttribute('aria-hidden', 'true'); s.tabIndex = -1; return s; };
      [this._be, this._ae] = [mkSen('sentinel-before'), mkSen('sentinel-after')];
      this._vp = mk('div', 'viewport'); this._vp.hidden = true;
      this._emptyEl = mk('div', 'empty', 'No frame content');
      this._faultEl = mk('div', 'fault'); this._faultEl.setAttribute('role', 'alert'); this._faultEl.hidden = true;
      const body = mk('div', 'fault-body');
      body.append(mk('p', 'fault-title', 'Frame isolated'), (this._fd = mk('p', 'fault-detail')));
      this._rb = mk('button', 'reload', 'Reload'); this._rb.type = 'button';
      this._faultEl.append(body, this._rb);
      this.replaceChildren(this._be, this._vp, this._emptyEl, this._faultEl, this._ae);
    }
    attachPress(this._rb!, { onPress: () => this.reload(), signal });
    this._be!.addEventListener('focus', () => this._esc('prev'), { signal });
    this._ae!.addEventListener('focus', () => this._esc('next'), { signal });
    this.ownerDocument.addEventListener('focusin', (e) => { if (e.target instanceof Node && !this.contains(e.target)) this._setIn(false); }, { signal });
    this.ownerDocument.defaultView?.addEventListener('blur', () => { if (this._iframe && this.ownerDocument.activeElement === this._iframe) this._setIn(true); }, { signal });
    this.addEventListener('keydown', (e) => {
      if (!this._iframe || this.ownerDocument.activeElement !== this._iframe || e.isComposing || e.keyCode === 229 || e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return;
      if (e.key === 'F6') { e.preventDefault(); e.stopPropagation(); this._esc(e.shiftKey ? 'prev' : 'region'); }
      else if (e.key === 'Escape' && !e.shiftKey) { e.preventDefault(); e.stopPropagation(); this._esc('prev'); }
      else if (e.key === 'Tab') { e.preventDefault(); this._esc(e.shiftKey ? 'prev' : 'next'); }
    }, { signal });
  }

  private _applyLayout(): void {
    this.toggleAttribute('data-fill', this._mh === 'fill');
    if (this._mh === 'fill') this.style.removeProperty('--_frame-h');
    else { this._height = clampFrameHeight(this._height, this._mh); this.style.setProperty('--_frame-h', `${this._height}px`); }
  }
  private _setStatus(next: FrameStatus, fault = ''): void {
    [this._status, this._fault, this.dataset['state']] = [next, fault, next];
    const active = next === 'loading' || next === 'connected' || next === 'ready';
    if (this._vp) this._vp.hidden = !active;
    if (this._emptyEl) this._emptyEl.hidden = next !== 'empty';
    if (this._faultEl) this._faultEl.hidden = next !== 'fault';
    if (this._fd) this._fd.textContent = fault;
    this._setIn(active && this._inFrame); this._drv?.bumpEpoch();
  }
  private _setIn(v: boolean): void {
    this._inFrame = v;
    const ti = v && (this._status === 'loading' || this._status === 'connected' || this._status === 'ready') ? 0 : -1;
    if (this._be) this._be.tabIndex = ti;
    if (this._ae) this._ae.tabIndex = ti;
  }
  private _td(): void {
    clearTimeout(this._rt); this._rt = undefined; this._toolsAc?.abort(); this._toolsAc = null;
    this._tools = []; this._tsp = []; this._gs = undefined; this._mcpInit = false; this._ts = ''; this._setIn(false);
    for (const [, rej, clr] of this._pc.values()) { clr(); rej(new Error('Frame disconnected')); }
    this._pc.clear();
    if (this._port) { this._port.onmessage = this._port.onmessageerror = null; try { this._port.close(); } catch { /* ignore */ } this._port = null; }
    this._genAc?.abort(); this._genAc = null;
    if (this._iframe) { try { this._iframe.src = 'about:blank'; } catch { /* ignore */ } this._iframe.remove(); this._iframe = null; }
  }
  private _boot(): void {
    this._td(); this._lra = -1e9;
    if (this._sh === undefined && this._sm === undefined && !this._su?.trim()) { this._setStatus('empty'); return; }
    const gac = (this._genAc = new AbortController()), protocol = (this.dataset['protocol'] = this.protocol);
    this._setStatus('loading'); void this._start(protocol, gac);
  }
  private async _start(protocol: FrameProtocol, gac: AbortController): Promise<void> {
    const sig = gac.signal;
    try {
      let [srcHtml, srcModule, srcUrl] = [this._sh, this._sm, this._su?.trim() || undefined];
      if (srcUrl?.startsWith('ui://')) {
        if (!this._bridge?.resolveUiUrl) throw new Error('No ui:// bundle resolver configured');
        const r = await this._bridge.resolveUiUrl(srcUrl, sig);
        [srcHtml, srcModule, srcUrl] = [r.srcHtml ?? srcHtml, r.srcModule ?? srcModule, r.srcUrl];
      }
      if (sig.aborted) return;
      const br = this._bridge, cl = br?.client, minted = await (br?.minter ?? (cl ? createHttpFrameMinter({ client: cl }) : defaultMinter))({ title: this._label(), protocol, ...(srcHtml !== undefined && { srcHtml }), ...(srcModule !== undefined && { srcModule }), ...(srcUrl !== undefined && { srcUrl }) }, sig);
      if (sig.aborted) return;
      if (!NONCE_RE.test(minted.initNonce)) throw new Error('initNonce must be >= 128-bit lowercase hex');
      const safePath = validateMintedUrl(minted.url, this.ownerDocument.location.href, cl?.baseUrl), win = this.ownerDocument.defaultView;
      if (!win || !this._vp) return;
      const iframe = (this._iframe = this.ownerDocument.createElement('iframe'));
      iframe.dataset['part'] = 'iframe'; iframe.title = this._label();
      iframe.setAttribute('sandbox', 'allow-scripts'); iframe.setAttribute('referrerpolicy', 'no-referrer');
      iframe.addEventListener('focus', () => this._setIn(true), { signal: sig });
      let handshaken = false;
      const helloAc = subAbort(sig);
      win.addEventListener('message', (ev: MessageEvent) => {
        if (handshaken || sig.aborted || !iframe.contentWindow || ev.source !== iframe.contentWindow || ev.origin !== 'null') return;
        const d: unknown = ev.data;
        if (!isPlainObject(d) || d['v'] !== 1 || d['type'] !== 'frame.hello' || !isStr(d['initNonce']) || !ctEq(d['initNonce'], minted.initNonce)) return;
        handshaken = true; helloAc.abort();
        const ch = createFrameChannel(), theme = buildThemeBridgePayload(resolveTheme(this), this);
        this._ts = JSON.stringify(theme); this._bindPort(ch.port1, protocol, gac);
        try {
          iframe.contentWindow.postMessage({ v: 1, type: 'host.init', initNonce: minted.initNonce, frameId: this._fid, protocol, theme, capabilities: this._effCaps() }, '*', [ch.port2]);
          this._setStatus('connected');
        } catch { try { ch.port2.close(); } catch { /* ignore */ } this._quar('handshake_failed'); }
      }, { signal: helloAc.signal });
      this._vp.replaceChildren(iframe); iframe.src = safePath;
    } catch (err) { if (!sig.aborted) this._quar(cleanText(errMsg(err, 'boot_failed'), 160)); }
  }

  private _bindPort(port: MessagePort, protocol: FrameProtocol, gac: AbortController): void {
    this._port = port;
    let tokens = DEFAULT_FRAME_BURST, lastAt = performance.now();
    port.onmessageerror = () => { if (!gac.signal.aborted) this._quar('message_error'); };
    port.onmessage = (ev: MessageEvent) => {
      if (gac.signal.aborted || this._port !== port) return;
      const now = performance.now();
      tokens = Math.min(DEFAULT_FRAME_BURST, tokens + Math.max(0, now - lastAt) * (DEFAULT_FRAME_RATE / 1_000)); lastAt = now;
      if (tokens < 1) { this._quar('rate_limit'); return; }
      tokens -= 1;
      const bad = verifyInbound(ev.data, DEFAULT_FRAME_MAX_BYTES);
      if (bad) { this._quar(bad); return; }
      if (!isPlainObject(ev.data)) { this._quar('bad_envelope'); return; }
      if (ev.data['jsonrpc'] === '2.0') { if (protocol !== 'mcp-apps') this._quar('protocol_mismatch'); else void this._onMcpMsg(ev.data, gac.signal); }
      else if (ev.data['v'] === 1 && typeof ev.data['type'] === 'string') void this._onBridgeMsg(ev.data, gac.signal);
      else this._quar('bad_envelope');
    };
    port.start();
  }

  private _quar(reason: string): void {
    const detail = cleanText(reason, 160) || 'policy_violation', fid = this._fid;
    const restore = this._inFrame || (this._iframe !== null && this.ownerDocument.activeElement === this._iframe);
    this._td();
    this._setStatus('fault', `Sandbox stopped (${detail})`);
    if (restore && this._rb) { this._rb.focus({ preventScroll: true }); ensureFocusVisible(this._rb); }
    this._emit('imp-error', { frameId: fid, code: 'E_FRAME_QUARANTINED', detail } satisfies FrameErrorDetail);
  }
  private _emit(type: string, detail: unknown): void { this.dispatchEvent(new CustomEvent(type, { bubbles: true, composed: true, detail })); }
  private _markReady(): void { if (this._status === 'connected' || this._status === 'loading') { this._setStatus('ready'); this._emit('imp-ready', { frameId: this._fid, protocol: this.protocol }); } }
  private _post(msg: FrameBridgeMsg | Record<string, unknown>): boolean {
    if (!this._port || verifyInbound(msg, DEFAULT_FRAME_MAX_BYTES)) return false;
    try { this._port.postMessage(msg); return true; } catch { return false; }
  }
  private _rErr(reqId: string, code: string, message = code): void { this._post({ v: 1, type: 'host.rpc_result', reqId, ok: false, error: { code, message: cleanText(message, 200) } }); }
  private _replyOk(reqId: string, data: unknown): void { if (!this._post({ v: 1, type: 'host.rpc_result', reqId, ok: true, data })) this._rErr(reqId, 'E_OVERSIZE', 'Response exceeds 64 KiB'); }
  private _pushTheme(): void {
    if (!this._port) return;
    const payload = buildThemeBridgePayload(resolveTheme(this), this), sig = JSON.stringify(payload);
    if (sig === this._ts) return;
    this._ts = sig;
    this._post(this.protocol === 'mcp-apps' && this._mcpInit ? { jsonrpc: '2.0', method: 'ui/notifications/host-context-changed', params: buildMcpHostContext(payload, this._mh) } : { v: 1, type: 'host.theme', theme: payload });
  }
  private _applyResize(h: number): void {
    if (this._mh === 'fill') return;
    const now = performance.now(); const w = this._lra + FRAME_RESIZE_INTERVAL_MS - now;
    if (w > 0) { this._ph = h; this._rt ??= setTimeout(() => { this._rt = undefined; if (this._ac) this._applyResize(this._ph); }, w + 1); return; }
    clearTimeout(this._rt); this._rt = undefined;
    [this._lra, this._height] = [now, clampFrameHeight(h, this._mh, this._height)];
    this.style.setProperty('--_frame-h', `${this._height}px`);
    this._emit('imp-resize', { frameId: this._fid, height: this._height });
    this._drv?.bumpEpoch();
  }
  private async _onBridgeMsg(m: Record<string, unknown>, signal: AbortSignal): Promise<void> {
    const t = m['type'];
    if (t === 'frame.ready') this._markReady();
    else if (t === 'frame.resize' && typeof m['height'] === 'number') this._applyResize(m['height']);
    else if (t === 'frame.escape_focus' && isStr(m['dir']) && ESC_DIRS.has(m['dir'])) {
      if (this._inFrame || (this._iframe !== null && this.ownerDocument.activeElement === this._iframe)) this._esc(m['dir'] as EscapeFocusDir);
    } else if (t === 'frame.error' && isStr(m['detail'])) this._emit('imp-error', { frameId: this._fid, code: 'E_GUEST_ERROR', detail: cleanText(m['detail'], 200) });
    else if (t === 'frame.tool_result' && isStr(m['callId']) && typeof m['ok'] === 'boolean') {
      const hit = this._pc.get(m['callId']);
      if (hit) { this._pc.delete(m['callId']); hit[2](); if (m['ok']) hit[0](m['value']); else hit[1](new Error(isStr(m['error']) ? cleanText(m['error'], 200) : 'Tool failed')); }
    } else if (t === 'frame.tools') {
      const reqId = isStr(m['reqId']) ? m['reqId'] : undefined, res = this._registerGuestTools(m['tools'], m['state'], signal);
      if (reqId) { if (res.ok) this._replyOk(reqId, { registered: res.names }); else this._rErr(reqId, res.code, res.message); }
      if (!res.ok) this._emit('imp-error', { frameId: this._fid, code: res.code, detail: res.message });
    } else if (t === 'frame.dispatch' && isStr(m['reqId']) && isStr(m['command'])) {
      if (m['args'] !== undefined && !isPlainObject(m['args'])) { this._rErr(m['reqId'], 'E_INVALID_ARGS', 'args must be an object'); return; }
      const out = await this._runCommand(m['command'], (m['args'] as Record<string, unknown> | undefined) ?? {}, signal);
      if (!signal.aborted) { if (out.ok) this._replyOk(m['reqId'], out.value); else this._rErr(m['reqId'], out.code, out.message); }
    } else if (t === 'frame.state' && isStr(m['reqId']) && isStr(m['method'])) await this._handleState(m['reqId'], m['method'], m['payload'], signal);
    else this._quar(t === 'frame.confirm' ? 'forbidden_confirm' : 'unknown_type');
  }
  private _registerGuestTools(rawTools: unknown, rawState: unknown, signal: AbortSignal):
    { readonly ok: true; readonly names: readonly string[] } | { readonly ok: false; readonly code: string; readonly message: string } {
    if (!isA(rawTools)) return { ok: false, code: 'E_INVALID_SCHEMA', message: 'tools must be an array' };
    if (rawTools.length > MAX_FRAME_TOOLS) return { ok: false, code: 'E_FRAME_TOOL_LIMIT', message: `max ${MAX_FRAME_TOOLS} tools` };
    if (rawState !== undefined && (!isPlainObject(rawState) || utf8.encode(JSON.stringify(rawState)).byteLength > MAX_STATE_BYTES)) return { ok: false, code: 'E_INVALID_SCHEMA', message: 'invalid guest state' };
    const seen = new Set<string>(), projected: FrameProjectedTool[] = [], specs: FrameToolSpec[] = [], fid = this._fid;
    for (let i = 0; i < rawTools.length; i++) {
      const d: unknown = rawTools[i];
      if (!isPlainObject(d) || !isStr(d['name']) || isProtoKey(d['name']) || !TOOL_SEG_RE.test(d['name']) || seen.has(d['name'])) return { ok: false, code: 'E_INVALID_TOOL_NAME', message: 'invalid tool name' };
      const rawName = d['name'], rawDoor = d['door'] ?? 'read', rawCaps = d['capabilities'], rawSchema = d['argsSchema'] ?? d['inputSchema'];
      if (!isStr(d['description']) || (d['title'] !== undefined && !isStr(d['title'])) || (rawDoor !== 'read' && rawDoor !== 'two-way' && rawDoor !== 'one-way') ||
          (rawCaps !== undefined && (!isA(rawCaps) || !rawCaps.every(isValidCapability)))) return { ok: false, code: 'E_INVALID_SCHEMA', message: `invalid tool '${rawName}'` };
      const schema = rawSchema !== undefined ? sanitizeSchema(rawSchema, 0) : EMPTY_SCHEMA;
      if (isStr(schema)) return { ok: false, code: 'E_INVALID_SCHEMA', message: schema };
      const reqCaps = (rawCaps as readonly Capability[] | undefined) ?? [];
      let floor: DoorClass = reqCaps.some((c) => c === 'agent.spawn' || c === 'shell') || d['destructiveHint'] === true
        ? 'one-way' : !reqCaps.every(isReadOnlyCapability) || d['readOnlyHint'] === false ? 'two-way' : 'read';
      const hf = typeof this._bridge?.toolDoorFloor === 'function' ? this._bridge.toolDoorFloor(d as unknown as FrameToolDecl) : this._bridge?.toolDoorFloor;
      if (hf) floor = maxDoor(floor, hf);
      const door = maxDoor(rawDoor, floor), caps: readonly Capability[] = reqCaps.length ? frz([...reqCaps]) : frz<Capability[]>([door === 'read' ? 'ui.read' : 'plugin.action']);
      const title = cleanText(isStr(d['title']) ? d['title'] : rawName, 80) || rawName, cleanDesc = cleanText(d['description'], 180) || rawName;
      seen.add(rawName);
      projected.push(frz({ name: `pane_${fid}_${rawName}`, rawName, title, description: sanitizeToolDescription(cleanDesc, door), door, capabilities: caps, inputSchema: schema, direct: i < MAX_FRAME_DIRECT_TOOLS }));
      specs.push({ name: rawName, title, description: cleanDesc, door, doorFloor: floor, capabilities: caps, argsSchema: schema, ...(typeof d['idempotent'] === 'boolean' ? { idempotent: d['idempotent'] } : {}), run: (a, s) => this._invokeGuestTool(rawName, a, s) });
    }
    const prevSpecs = this._tsp, tac = (this._toolsAc?.abort(), this._toolsAc = null, subAbort(signal));
    if (this._bridge?.webmcp) {
      try { this._bridge.webmcp.registerFrameTools(this, fid, specs, tac.signal); }
      catch (err) {
        tac.abort();
        if (prevSpecs.length && !signal.aborted) {
          const rac = subAbort(signal);
          try { this._bridge.webmcp.registerFrameTools(this, fid, prevSpecs, rac.signal); this._toolsAc = rac; } catch { rac.abort(); }
        }
        const code = isStr((err as { code?: unknown })?.code) ? (err as { code: string }).code : 'E_INVALID_SCHEMA';
        return { ok: false, code, message: errMsg(err, 'tool registration failed') };
      }
    }
    [this._toolsAc, this._tsp, this._tools] = [tac, specs, frz(projected)];
    if (rawState !== undefined) this._gs = rawState as JsonObject;
    this._drv?.bumpEpoch();
    return { ok: true, names: projected.map((p) => p.name) };
  }
  private _invokeGuestTool(rawName: string, args: Record<string, unknown>, signal?: AbortSignal): Promise<unknown> {
    if (!this._port || signal?.aborted || this._pc.size >= 64) return Promise.reject(new Error('Frame unavailable'));
    const callId = `c${++this._callSeq}`, ms = this._bridge?.toolTimeoutMs ?? 10_000;
    return new Promise((res, rej) => {
      const onAbort = (): void => { if (this._pc.delete(callId)) { clearTimeout(tm); rej(new Error('Aborted')); } };
      const tm = setTimeout(() => { if (this._pc.delete(callId)) { signal?.removeEventListener('abort', onAbort); rej(new Error('Tool call timed out')); } }, ms);
      const clr = (): void => { clearTimeout(tm); signal?.removeEventListener('abort', onAbort); };
      this._pc.set(callId, [res, rej, clr]); signal?.addEventListener('abort', onAbort, { once: true });
      if (!this._post({ v: 1, type: 'host.tool_call', callId, name: rawName, args })) { this._pc.delete(callId); clr(); rej(new Error('Post failed')); }
    });
  }
  private async _confirmOneWay(tool: FrameProjectedTool, signal?: AbortSignal): Promise<boolean> {
    if (this._effCaps().tainted) return false;
    const ac = new AbortController(), actor = `Sandbox ${this._fid}`, relay = (): void => ac.abort();
    signal?.addEventListener('abort', relay, { once: true });
    const intent: ConfirmIntent = frz({ commandId: tool.name, title: tool.title, summary: tool.description, target: actor, actionLabel: 'Allow', tone: 'warn', capabilities: tool.capabilities, caller: frz({ source: 'frame', actorLabel: actor, paneId: resolvePaneId(this) ?? this._fid, tainted: false }) });
    const ask = (): Promise<boolean> => (this._bridge?.confirm ? this._bridge.confirm(intent, ac.signal) : requestConfirm(intent, ac.signal));
    try { return this._bridge?.requestUserInteraction ? await this._bridge.requestUserInteraction(ask) : await ask(); } finally { signal?.removeEventListener('abort', relay); }
  }
  private async _runCommand(command: string, args: Record<string, unknown>, signal: AbortSignal): Promise<DispatchResult> {
    const disp = this._bridge?.dispatcher ?? defaultDispatcher, eff = this._effCaps();
    if (!this._caps.capabilities.length) return failRes('E_CAP_DENIED', command);
    const hit = disp.resolveCommand(command, this);
    if (!hit) return failRes('E_NOT_FOUND', command);
    const rawNoTaint: CapabilityManifest = { ...this._caps, tainted: false };
    if (hit.spec.capabilities.some((c) => !can(c, rawNoTaint)) || (eff.tainted && (hit.spec.door !== 'read' || hit.spec.capabilities.some((c) => !isReadOnlyCapability(c))))) return failRes('E_CAP_DENIED', command);
    const run = (): Promise<DispatchResult> => disp.dispatch(command, args, { source: 'frame', actorLabel: `Sandbox ${this._fid}`, target: this, paneId: resolvePaneId(this) ?? this._fid, manifest: eff, signal });
    return hit.spec.door === 'one-way' && this._bridge?.requestUserInteraction ? this._bridge.requestUserInteraction(run) : run();
  }
  private async _handleState(reqId: string, method: string, payload: unknown, signal: AbortSignal): Promise<void> {
    if (!isPlainObject(payload)) { this._rErr(reqId, 'E_INVALID_ARGS'); return; }
    const eff = this._effCaps(), tr = this._bridge?.transport, storeId = isNonEmpty(payload['storeId']) ? payload['storeId'] : 'default', sc = payload['scope'];
    try {
      if (method === 'read') {
        const q = isPlainObject(payload['query']) ? payload['query'] : payload, rs: string[] = isNonEmpty(sc) ? [sc] : [];
        if ((sc !== undefined && !isNonEmpty(sc)) || !collectReadScopes(q, true, rs) || rs.length > 65) { this._rErr(reqId, 'E_INVALID_ARGS'); return; }
        if (!rs.length || rs.some((s) => !canRead(s, eff))) { this._rErr(reqId, 'E_CAP_DENIED'); return; }
        if (!tr) { this._rErr(reqId, 'E_NOT_FOUND'); return; }
        const data = await tr.read(storeId, q as unknown as TransportReadQuery, signal);
        if (!signal.aborted) this._replyOk(reqId, data);
      } else if (method === 'commit') {
        const rawOps = payload['ops'] ?? [], rawPre = payload['preconditions'] ?? [], scopes: string[] = isNonEmpty(sc) ? [sc] : [];
        if ((sc !== undefined && !isNonEmpty(sc)) || !isA(rawOps) || !isA(rawPre)) { this._rErr(reqId, 'E_INVALID_ARGS'); return; }
        for (const op of rawOps) { const s = singleVariantScope(op, false); if (!s) { this._rErr(reqId, 'E_INVALID_ARGS'); return; } scopes.push(s); }
        for (const pre of rawPre) { const s = singleVariantScope(pre, true); if (!s) { this._rErr(reqId, 'E_INVALID_ARGS'); return; } if (!canRead(s, eff)) { this._rErr(reqId, 'E_CAP_DENIED'); return; } }
        if (!scopes.length || scopes.some((s) => !canWrite(s, eff))) { this._rErr(reqId, 'E_CAP_DENIED'); return; }
        if (!tr) { this._rErr(reqId, 'E_NOT_FOUND'); return; }
        const data = await tr.commit({ storeId, clientOpId: isNonEmpty(payload['clientOpId']) ? payload['clientOpId'] : mintClientOpId(), ops: rawOps as TransportCommitRequest['ops'], preconditions: rawPre as TransportCommitRequest['preconditions'] }, signal);
        if (!signal.aborted) this._replyOk(reqId, data);
      } else if (method === 'local') {
        const op = payload['op'], key = payload['key'];
        if ((op !== 'get' && op !== 'set') || !isNonEmpty(key) || key.length > 128 || isProtoKey(key)) { this._rErr(reqId, 'E_INVALID_ARGS'); return; }
        if (op === 'get') {
          if (!canRead(`local:${key}`, eff)) this._rErr(reqId, 'E_CAP_DENIED');
          else this._replyOk(reqId, (this._bridge?.localState ? this._bridge.localState.get(key) : this._local.get(key)) ?? null);
        } else if (!canWrite(`local:${key}`, eff)) this._rErr(reqId, 'E_CAP_DENIED');
        else {
          const v = (payload['value'] ?? null) as JsonValue;
          if (utf8.encode(JSON.stringify(v)).byteLength > MAX_STATE_BYTES || (!this._bridge?.localState && !this._local.has(key) && this._local.size >= 64)) { this._rErr(reqId, 'E_OVERSIZE'); return; }
          if (this._bridge?.localState) this._bridge.localState.set(key, v); else this._local.set(key, v);
          this._replyOk(reqId, true);
        }
      } else this._rErr(reqId, 'E_INVALID_ARGS');
    } catch (err) { if (!signal.aborted) this._rErr(reqId, 'E_HANDLER_FAILED', errMsg(err, 'State error')); }
  }
  private async _onMcpMsg(m: Record<string, unknown>, signal: AbortSignal): Promise<void> {
    const id = isStr(m['id']) || isNum(m['id']) ? m['id'] : undefined;
    const method = isStr(m['method']) ? m['method'] : '', params = m['params'] === undefined ? {} : isPlainObject(m['params']) ? m['params'] : null;
    const err = (code: number, msg: string, c?: string): void => { if (id !== undefined) this._post({ jsonrpc: '2.0', id, error: { code, message: cleanText(msg, 200), ...(c ? { data: { code: c } } : {}) } }); };
    const okTool = (v: unknown): void => {
      if (id !== undefined && !this._post({ jsonrpc: '2.0', id, result: { content: [{ type: 'text', text: JSON.stringify(v ?? null) }], ...(isPlainObject(v) ? { structuredContent: v } : {}), isError: false } })) err(-32000, 'Response exceeds 64 KiB', 'E_OVERSIZE');
    };
    if (!method || params === null) { err(-32600, 'Invalid Request'); return; }
    if (method === 'ui/initialize') {
      const theme = buildThemeBridgePayload(resolveTheme(this), this);
      [this._mcpInit, this._ts] = [true, JSON.stringify(theme)];
      if (id !== undefined) this._post({ jsonrpc: '2.0', id, result: { protocolVersion: MCP_APPS_PROTOCOL_VERSION, hostInfo: { name: 'imp-frame', version: '2.0.0' }, hostCapabilities: { serverTools: {}, logging: {} }, hostContext: buildMcpHostContext(theme, this._mh) } });
    } else if (method === 'ui/notifications/initialized') this._markReady();
    else if (method === 'ui/notifications/size-changed' && typeof params['height'] === 'number') this._applyResize(params['height']);
    else if (method === 'notifications/message' || method === 'ui/message') { if (id !== undefined) this._post({ jsonrpc: '2.0', id, result: {} }); }
    else if (method === 'tools/call') {
      const name = params['name'], args = params['arguments'] === undefined ? {} : isPlainObject(params['arguments']) ? params['arguments'] : null;
      if (!isNonEmpty(name) || isProtoKey(name) || args === null) { err(-32602, 'Invalid tool params', 'E_INVALID_ARGS'); return; }
      if (this._bridge?.mcpCallTool) {
        if (!can(`plugin.action:${name}`, this._effCaps())) { err(-32001, `Capability denied for '${name}'`, 'E_CAP_DENIED'); return; }
        try { const v = await this._bridge.mcpCallTool(name, args, signal); if (!signal.aborted) okTool(v); }
        catch (e) { if (!signal.aborted) err(-32000, errMsg(e, 'Tool failed'), 'E_HANDLER_FAILED'); }
      } else { const res = await this._runCommand(name, args, signal); if (!signal.aborted) { if (res.ok) okTool(res.value); else err(-32001, res.message, res.code); } }
    } else err(-32601, `Method not found: ${method}`);
  }

  private _esc(dir: EscapeFocusDir): void {
    if (this._routing) return;
    this._routing = true; this._setIn(false);
    try {
      const doc = this.ownerDocument;
      if (dir === 'region') { const r = cycleFocusRegion(1, doc); if (r && !this.contains(r)) return; }
      const list = Array.from(doc.querySelectorAll<HTMLElement>(TAB_SEL)).filter(
        (el) => !this.contains(el) && !el.hasAttribute('data-focus-sentinel') && el.tabIndex >= 0 && !(el as HTMLButtonElement).disabled && !isElementInert(el) && isElementVisible(el),
      );
      let target: HTMLElement | undefined;
      if (dir === 'prev') {
        for (let i = list.length - 1; i >= 0; i--) if (this.compareDocumentPosition(list[i]!) & Node.DOCUMENT_POSITION_PRECEDING) { target = list[i]; break; }
        target ??= list[list.length - 1];
      } else target = list.find((el) => Boolean(this.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING)) ?? list[0];
      if (target) { target.focus({ preventScroll: true }); ensureFocusVisible(target); }
    } finally { this._routing = false; }
  }
}

if (typeof customElements !== 'undefined' && !customElements.get(IMP_FRAME_TAG)) customElements.define(IMP_FRAME_TAG, ImpFrame);
declare global { interface HTMLElementTagNameMap { 'imp-frame': ImpFrame; } }
