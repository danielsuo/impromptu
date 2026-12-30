// Pure validation, schema, scope-filter & theme-bridge helpers for <imp-frame> (clients/web/SPEC.md).
import { type JsonSchema, MAX_SCHEMA_DEPTH } from '../core/dispatch';
import { type CapabilityManifest, type DoorClass, canRead } from '../core/doors';
import { type JsonObject, type JsonValue } from '../core/drivable';
import { isPlainObject as isO, isProtoKey as isPK, utf8 } from '../core/mount';
import { FRAME_READ_KINDS, type FramePresencePayload, type FramePresenceState, type FrameSendRequest, type VerifiedFrameDownload, parseWidgetStateNodeId, verifyFrameMessage } from '../core/transports/frame';
import { sanitizeToolDescription } from '../core/webmcp/registry';
import { type ResolvedTheme, THEME_TOKEN_NAMES, type ThemeTokenName } from '../theme/index';

export interface ThemeBridgePayload {
  readonly id: string; readonly scheme: 'light' | 'dark'; readonly colorScheme: 'light' | 'dark'; readonly contrast: 'normal' | 'more';
  readonly density: number; readonly textScale: number; readonly motionScale: number; readonly reducedMotion: boolean;
  readonly forcedColors: boolean; readonly dir: 'ltr' | 'rtl'; readonly tokens: Readonly<Record<ThemeTokenName, string>>;
}

let frz = Object.freeze, isA = Array.isArray, mkS = (s: string) => new Set(s.split(' ')), U: undefined,
  ST = mkS('object array string number integer boolean null'), SK = mkS('type description properties required enum items minimum maximum maxLength maxItems additionalProperties'),
  NO = mkS('PutNode PatchNode DeleteNode AddTags RemoveTags'), TO = mkS('TablePut TablePatch TableDelete'), ND = mkS('put_node patch_node delete_node set_tags'),
  PRES_ST = mkS('active idle typing away'),
  FB: Readonly<Record<string, string>> = { '--imp-measure': '68ch', '--imp-border-width': '1px', '--imp-radius-sm': '6px', '--imp-radius-md': '8px', '--imp-radius-lg': '12px', '--imp-ease-standard': 'cubic-bezier(0.2, 0, 0, 1)', '--imp-ease-spring': 'cubic-bezier(0.32, 0.72, 0, 1)' },
  isN = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isB = (v: unknown): v is boolean => typeof v === 'boolean',
  isNE = (v: unknown): v is string => isS(v) && !!v,
  isSeq = (v: unknown): v is number => Number.isSafeInteger(v) && (v as number) >= 0,
  okSc = (s: unknown): s is string => isNE(s) && !isPK(s),
  okId = (s: unknown, sc = false): s is string => isS(s) && (sc ? /^[\w.:-]{1,128}$/ : /^[\w.-]{1,128}$/).test(s) && !s.split(/[:.]/).some(isPK),
  thBase = (t: ResolvedTheme | ThemeBridgePayload) => ({ colorScheme: t.scheme, contrast: t.contrast, density: t.density, textScale: t.textScale, motionScale: t.motionScale, reducedMotion: t.reducedMotion, forcedColors: t.forcedColors });

export const hasWidgetCap = (m: CapabilityManifest, b: string, id?: string): boolean =>
  (b === 'widget.state.read' || !m.tainted) && (m.capabilities as readonly string[]).some((c) => c === b || (id ? c === `${b}:${id}` || c === `${b}:*` : b === 'widget.presence' ? c === 'widget.presence:*' : c.startsWith(`${b}:`)));
export const okFrameReadScope = (s: string, m: CapabilityManifest): boolean =>
  s === 'widget_state' || s.startsWith('widget_state:') ? hasWidgetCap(m, 'widget.state.read', s.slice(13) || U) : !s.startsWith('local:') && canRead(s, m);
export const hasAnyFrameRead = (m: CapabilityManifest): boolean =>
  !!(m.reads?.some((s) => okFrameReadScope(s, m)) || m.capabilities.some((c) => (c.startsWith('state.read:') && okFrameReadScope(c.slice(11), m)) || c.startsWith('widget.state.read:')));
export const okFrameReadSet = (rs: readonly string[] | undefined, m: CapabilityManifest): boolean =>
  rs ? !!rs.length && rs.every((s) => okFrameReadScope(s, m)) : hasAnyFrameRead(m);

export const cleanFrameText = (s: string, n = 200): string =>
  s.replace(/[\x00-\x1f\x7f-\x9f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g, ' ')
    .replace(/!?\[([^\]]*)\](?:\([^)]*\)|\[[^\]]*\])/g, '$1')
    .replace(/(?:https?|javascript|data|vbscript|blob|file|ui):[^\s)>]*/gi, '')
    .replace(/(^|\s)\/\/[^\s)>]*/g, '$1').replace(/\s+/g, ' ').trim().slice(0, n);

export const sanitizeFrameToolDescription = (raw: string, door: DoorClass): string => sanitizeToolDescription(cleanFrameText(raw), door);

export const FRAME_DOWNLOAD_MIME_EXTS: Readonly<Record<string, readonly string[]>> = frz(Object.assign(Object.create(null), {
  'text/plain': ['.txt', '.log', '.md'], 'text/csv': ['.csv'], 'application/json': ['.json'], 'image/png': ['.png'], 'image/webp': ['.webp'],
}));

export function validateFrameSend(r: unknown): FrameSendRequest | null {
  if (!isO(r)) return null;
  let { scopeId, text, audience: au, replyTo: rt, sender, author, agentId, agent_id } = r;
  return okId(scopeId, true) && isS(text) && !!text.trim() && utf8.encode(text).byteLength <= 32_768 && (sender ?? author ?? agentId ?? agent_id) === U
    && (au === U || au === 'people' || au === 'agent') && (rt === U || okId(rt, true))
    ? { scopeId, text, ...(au !== U && { audience: au }), ...(rt !== U && { replyTo: rt }) } : null;
}

export function validateFrameDownload(r: unknown): VerifiedFrameDownload | string {
  if (!isO(r)) return 'E_INVALID_ARGS';
  let { filename: fn0, mime: m0, bytesBase64: b64, text: txt } = r, fn = isS(fn0) && !/[/\\]|\.\.|[\x00-\x1f\x7f]/.test(fn0) ? fn0.trim() : '',
    mm = isS(m0) ? m0.split(';')[0]!.trim().toLowerCase() : '', exts = FRAME_DOWNLOAD_MIME_EXTS[mm];
  if (!fn || fn === '.' || fn.length > 255 || !mm || (b64 !== U) === (txt !== U)) return 'E_INVALID_ARGS';
  if (!exts?.some((e) => fn.toLowerCase().endsWith(e) && fn.length > e.length)) return exts ? 'E_EXTENSION_MISMATCH' : 'E_BLOCKED_MIME';
  if (isS(b64) && b64.length > 14e6) return 'E_OVERSIZE';
  try {
    let bytes = isS(txt) ? utf8.encode(txt) : isS(b64) ? Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)) : U;
    return !bytes ? 'E_INVALID_ARGS' : bytes.byteLength > 10 << 20 ? 'E_OVERSIZE' : { filename: fn, mime: mm, bytes };
  } catch { return 'E_INVALID_ARGS'; }
}

export function validateFramePresence(r: unknown): FramePresencePayload | null {
  if (!isO(r) || verifyFrameMessage(r, 4_096)) return null;
  let { scopeId, widgetId: w, state, deviceId, seqEpoch, cursor: c, ttlMs: tm } = r, st = state as FramePresenceState,
    ttlMs = tm === U ? (st === 'away' ? 1e3 : 3e4) : isN(tm) ? Math.min(3e4, Math.max(1e3, Math.round(tm))) : 0;
  return okId(scopeId, true) && (w === U || okId(w)) && PRES_ST.has(st) && okId(deviceId, true) && isSeq(seqEpoch) && ttlMs && (c === U || (isO(c) && isN(c.x) && isN(c.y)))
    ? { scopeId, state: st, deviceId, seqEpoch, ttlMs, ...(w !== U && { widgetId: w }), ...(c !== U && { cursor: { x: c.x as number, y: c.y as number, ...(c.selection !== U && { selection: c.selection as JsonValue }) } }) } : null;
}

export function sanSch(raw: unknown, d = 0): JsonSchema | string {
  if (d > MAX_SCHEMA_DEPTH) return `schema depth > ${MAX_SCHEMA_DEPTH}`;
  if (!isO(raw)) return 'invalid schema';
  let o: Record<string, unknown> = {};
  for (let k of Object.keys(raw)) {
    let v = raw[k], b = 'invalid ' + k, s: JsonSchema | string;
    if (isPK(k) || !SK.has(k)) return b;
    if (k === 'type') { if (!isS(v) || !ST.has(v)) return b; }
    else if (k === 'description') { if (!isS(v)) return b; v = cleanFrameText(v); }
    else if (k === 'additionalProperties') { if (!isB(v)) return b; }
    else if (k === 'required') { if (!isA(v) || v.some((r) => !isS(r) || isPK(r))) return b; v = frz([...v]); }
    else if (k === 'enum') { if (!isA(v) || v.some((x) => !isS(x) && !isB(x) && !isN(x))) return b; v = frz([...v]); }
    else if (k === 'properties') {
      if (!isO(v)) return b; let p: Record<string, JsonSchema> = {};
      for (let pk of Object.keys(v)) { if (isPK(pk)) return b; s = sanSch(v[pk], d + 1); if (isS(s)) return s; p[pk] = s; }
      v = frz(p);
    } else if (k === 'items') { if (isS(s = sanSch(v, d + 1))) return s; v = s; }
    else if (!isN(v)) return b;
    o[k] = v;
  }
  return frz(o) as JsonSchema;
}
export const validateFrameToolSchema = (raw: unknown, depth = 0): string | null => { let r = sanSch(raw, depth); return isS(r) ? r : null; };

export function rdScopes(q: unknown, top: boolean, out: string[]): boolean {
  if (!isO(q) || !isS(q.kind) || !FRAME_READ_KINDS.has(q.kind)) return false;
  let k = q.kind;
  if (k === 'snapshot') return top && isA(q.reads) && !!q.reads.length && q.reads.every((c) => rdScopes(c, false, out));
  if (k === 'table' || k === 'table_get') return okSc(q.table) && (k === 'table' || isS(q.pk) || isN(q.pk)) && (out.push(q.table), true);
  return !(k === 'node' && !isNE(q.id)) && !(k === 'edges' && (!isNE(q.nodeId) || (q.dir !== 'out' && q.dir !== 'in'))) && (out.push(k), true);
}

export function varScope(o: unknown, pre: boolean): string {
  let ks = isO(o) ? Object.keys(o) : [], k = ks.length === 1 ? ks[0]! : '', v = k ? (o as Record<string, unknown>)[k] : 0;
  if (!isO(v)) return '';
  let s = pre ? (k === 'TableVersion' ? v.table : k === 'NodeVersion' ? 'nodes' : k === 'EdgeExists' ? 'edges' : '')
    : TO.has(k) ? v.table : k === 'EmitEvent' ? v.kind : NO.has(k) ? 'nodes' : k === 'PutEdge' || k === 'DeleteEdge' ? 'edges' : '';
  return okSc(s) ? s : '';
}

export function filterFrameSyncEvent(ev: import('../core/transports/types').InboundSyncEvent, m: CapabilityManifest, storeId: string, scopes?: readonly string[]): import('../core/transports/types').InboundSyncEvent | null {
  if (!okFrameReadSet(scopes, m)) return null;
  if (ev.kind === 'status') return ev;
  if (ev.storeId !== storeId) return null;
  if (ev.kind === 'hello') { if (!ev.stores || canRead('sync_meta', m)) return ev; let { stores: _s, ...r } = ev; return r; }
  if (ev.kind !== 'delta') return ev;
  let ops = ev.ops.filter((op) => {
    const k = op.kind, s0 = ND.has(k) ? 'nodes' : k === 'put_edge' || k === 'delete_edge' ? 'edges' : k === 'table_put' ? op.row?.table : k === 'table_patch' || k === 'table_delete' ? op.table : k === 'emit_event' ? op.eventKind : '',
      s = okSc(s0) ? s0 : '', nid = 'node' in op ? op.node?.id : 'id' in op ? op.id : null, ws = ND.has(k) ? parseWidgetStateNodeId(nid) : null;
    if (ws && hasWidgetCap(m, 'widget.state.read', ws.widgetId) && (!scopes || scopes.includes('nodes') || scopes.includes('widget_state') || scopes.includes(`widget_state:${ws.widgetId}`))) return true;
    return !!s && (!scopes || scopes.includes(s)) && okFrameReadScope(s, m);
  });
  return !ops.length ? null : ops.length === ev.ops.length ? ev : { kind: 'delta', storeId, txSeq: ev.txSeq, lastSeq: ev.lastSeq, ops };
}

export function buildThemeBridgePayload(t: ResolvedTheme, target?: Element | null): ThemeBridgePayload {
  let doc = target?.ownerDocument ?? globalThis.document, root = doc?.documentElement ?? null, cs = root && doc?.defaultView ? doc.defaultView.getComputedStyle(root) : null,
    tokens = {} as Record<ThemeTokenName, string>, cols = t.colors as Readonly<Record<string, string | undefined>>, dir: 'ltr' | 'rtl' | null = null;
  for (let n of THEME_TOKEN_NAMES) tokens[n] = cols[n] ?? (cs?.getPropertyValue(n).trim() || (n === '--imp-font-sans' ? t.fontSans : n === '--imp-font-mono' ? t.fontMono : FB[n] ?? 'none'));
  for (let el: Element | null = target ?? root; el; el = el.parentElement) { let d = el.getAttribute('dir'); if (d === 'rtl' || d === 'ltr') { dir = d; break; } }
  return frz({ id: t.id, scheme: t.scheme, ...thBase(t), dir: dir ?? (cs?.direction === 'rtl' ? 'rtl' : 'ltr'), tokens: frz(tokens) });
}

export const buildMcpHostContext = (p: ThemeBridgePayload, maxHeight: number | 'fill'): JsonObject => ({
  theme: p.scheme, ...thBase(p), dir: p.dir, displayMode: maxHeight === 'fill' ? 'fullscreen' : 'inline',
  ...(isN(maxHeight) && { containerDimensions: { maxHeight } }), styles: { variables: p.tokens as Readonly<Record<string, string>> },
});
