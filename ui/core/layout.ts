// Pure declarative *.layout.json validator, per-tier delta engine, 0-reparent reflow & safeWorkRect (ui/SPEC.md §§6.2–6.4).

import type { JsonObject } from './drivable';
import {
  type ChromeRect, type FloatAnchor, type ReservedInsets, type SafeRect,
  type SafeWorkRectOptions, type ShellSlot, type ViewportTier,
  computeSafeWorkRect, resolveViewportTier,
} from './focus';

export {
  type ChromeRect, type FloatAnchor, type ReservedInsets, type SafeRect,
  type SafeWorkRectOptions, type ShellSlot, type ViewportTier,
  computeSafeWorkRect, resolveViewportTier,
};
export type PanePin = 'none' | 'docked' | 'viewport' | 'global';
export type SplitMode = 'split' | 'drawer-trail' | 'drawer-lead' | 'tabs' | 'nav-stack';
export type SplitOrientation = 'horizontal' | 'vertical';
export type LayoutTag = 'imp-shell' | 'imp-split' | 'imp-grid' | 'imp-stack' | 'imp-tabs' | 'imp-pane' | 'imp-scroll';
export type SpatialDir = 'left' | 'right' | 'up' | 'down';
export type TrackSize = number | string;

export interface FloatGeometry { readonly anchor: FloatAnchor; readonly offset: readonly [number, number]; readonly width: number | string; readonly height?: number | 'auto'; readonly minimized?: boolean; }
export interface SplitBreakpoint { readonly belowPx: number; readonly mode: Exclude<SplitMode, 'split'>; readonly primary?: string; }
export interface LayoutNodeProps {
  readonly widget?: string; readonly label?: string; readonly params?: JsonObject; readonly pin?: PanePin;
  readonly orientation?: SplitOrientation; readonly sizes?: readonly TrackSize[];
  readonly minPx?: readonly number[]; readonly minSize?: readonly number[];
  readonly collapsible?: readonly boolean[]; readonly collapsed?: readonly boolean[];
  readonly breakpoints?: readonly SplitBreakpoint[];
  readonly anchor?: FloatAnchor; readonly offset?: readonly [number, number];
  readonly width?: number | string; readonly height?: number | 'auto'; readonly minimized?: boolean;
  readonly direction?: 'row' | 'column'; readonly columns?: number | string; readonly minColWidth?: string;
  readonly gap?: string; readonly keepAlive?: boolean; readonly lazy?: boolean; readonly value?: string;
  readonly axis?: 'x' | 'y' | 'both'; readonly side?: 'start' | 'end';
}
export interface LayoutNode { readonly id: string; readonly tag: LayoutTag; readonly slot?: ShellSlot; readonly props?: LayoutNodeProps; readonly children?: readonly LayoutNode[]; }
export interface LayoutDocument { readonly schemaVersion: 1; readonly id: string; readonly title?: string; readonly root: LayoutNode; }
export type LayoutMutation =
  | { readonly op: 'split'; readonly targetId: string; readonly newPaneId: string; readonly splitId?: string; readonly widget: string; readonly orientation: SplitOrientation; readonly ratio?: number; readonly position?: 'before' | 'after' }
  | { readonly op: 'swap'; readonly a: string; readonly b: string }
  | { readonly op: 'float'; readonly paneId: string; readonly geometry: FloatGeometry }
  | { readonly op: 'dock'; readonly paneId: string; readonly targetSplitId: string; readonly index?: number }
  | { readonly op: 'close'; readonly paneId: string };
export interface LayoutDelta {
  readonly splitSizes?: Readonly<Record<string, readonly TrackSize[]>>;
  readonly collapsed?: Readonly<Record<string, readonly boolean[]>>;
  readonly pinned?: Readonly<Record<string, PanePin>>;
  readonly floatRects?: Readonly<Record<string, FloatGeometry>>;
  readonly pinnedTabs?: Readonly<Record<string, readonly string[]>>;
  readonly zoomedPaneId?: string | null;
  readonly mutations?: readonly LayoutMutation[];
}
export type PerTierLayoutDeltas = Partial<Readonly<Record<ViewportTier, LayoutDelta>>>;
export type LayoutErrorCode =
  | 'E_INVALID_LAYOUT' | 'E_UNKNOWN_KEY' | 'E_PROTO_KEY' | 'E_CYCLE' | 'E_MAX_DEPTH' | 'E_DUPLICATE_ID'
  | 'E_SPLIT_RATIO' | 'E_MIN_SIZE' | 'E_INVALID_PIN' | 'E_GLOBAL_PIN_PROTECTED' | 'E_INVALID_FLOAT'
  | 'E_MAX_FREE_FLOATS' | 'E_UNKNOWN_NODE';
export interface LayoutDiagnostic { readonly code: LayoutErrorCode; readonly message: string; readonly nodeId?: string; }
export type LayoutValidation<T> = { readonly ok: true; readonly value: T } | { readonly ok: false; readonly diagnostics: readonly LayoutDiagnostic[] };
export interface ResolvedSplit { readonly id: string; readonly orientation: SplitOrientation; readonly mode: SplitMode; readonly tracks: readonly string[]; readonly collapsed: readonly boolean[]; readonly childIds: readonly string[]; readonly activeChildId: string; }
export interface ResolvedPane { readonly id: string; readonly widget: string; readonly slot: ShellSlot; readonly pin: PanePin; readonly inert: boolean; readonly hidden: boolean; readonly zoomed: boolean; readonly demotedFloat: boolean; readonly float?: FloatGeometry; }
export interface ResolvedLayout {
  readonly id: string; readonly tier: ViewportTier; readonly document: LayoutDocument;
  readonly paneOrder: readonly string[]; readonly panes: Readonly<Record<string, ResolvedPane>>;
  readonly splits: Readonly<Record<string, ResolvedSplit>>; readonly freeFloatIds: readonly string[];
  readonly zoomedPaneId: string | null; readonly safeWorkRect: SafeRect; readonly insets: ReservedInsets; readonly reparentCount: 0;
}
export interface ResolveLayoutOptions {
  readonly width: number; readonly height: number; readonly delta?: LayoutDelta; readonly deltas?: PerTierLayoutDeltas;
  readonly containerWidths?: Readonly<Record<string, number>>; readonly safeRectOptions?: SafeWorkRectOptions;
}
export interface ClosedPaneEntry { readonly paneId: string; readonly widget: string; readonly restoreDelta: LayoutDelta; }

export const [MAX_LAYOUT_DEPTH, MAX_FREE_FLOATS, MAX_CLOSED_PANES, EDGE_SNAP_PX] = [16, 3, 10, 12];
const PIN_RE = /^(?:none|docked|viewport|global)$/;
const ks = (s: string): ReadonlySet<string> => new Set(s.split(' '));
const [DK, NK, BK, FK, LK, PK] = [
  ks('schemaVersion id title root'), ks('id tag slot props children'), ks('belowPx mode primary'),
  ks('anchor offset width height minimized'), ks('splitSizes collapsed pinned floatRects pinnedTabs zoomedPaneId mutations'),
  ks('widget label params pin orientation sizes minPx minSize collapsible collapsed breakpoints anchor offset width height minimized direction columns minColWidth gap keepAlive lazy value axis side'),
];
const pos = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v > 0;
const dg = (code: LayoutErrorCode, nodeId?: string): LayoutDiagnostic => ({ code, message: code, ...(nodeId ? { nodeId } : {}) });
const no = <T>(code: LayoutErrorCode, nodeId?: string): LayoutValidation<T> => ({ ok: false, diagnostics: [dg(code, nodeId)] });

export const own = Object.hasOwn;
export const ID_RE = /^[a-zA-Z][a-zA-Z0-9_-]{0,63}$/;
export const dict = <T = unknown>(): Record<string, T> => Object.create(null) as Record<string, T>;
export const isProtoKey = (k: string): boolean => k === 'prototype' || own(Object.prototype, k);
export const isValidNodeId = (s: unknown): s is string => typeof s === 'string' && !isProtoKey(s) && ID_RE.test(s);
export const isValidDocId = (s: unknown): s is string =>
  typeof s === 'string' && s.length > 0 && s.length <= 96 && !isProtoKey(s) && s.split('.').every(isValidNodeId);
export const isPlainObject = (v: unknown): v is Record<string, unknown> => {
  const p = typeof v === 'object' && v !== null && !Array.isArray(v) ? Object.getPrototypeOf(v) : 0;
  return p === Object.prototype || p === null;
};
export const validateKeys = (o: Record<string, unknown>, s: ReadonlySet<string>): 'E_PROTO_KEY' | 'E_UNKNOWN_KEY' | null => {
  for (const k of Object.getOwnPropertyNames(o)) if (isProtoKey(k) || !s.has(k)) return isProtoKey(k) ? 'E_PROTO_KEY' : 'E_UNKNOWN_KEY';
  return null;
};
export function hasProtoKey(v: unknown, maxDepth = 16): boolean {
  const seen = new Set<object>();
  const walk = (u: unknown, d: number): boolean => {
    if (typeof u !== 'object' || u === null) return false;
    if (d > maxDepth || seen.has(u)) return true;
    seen.add(u);
    const bad = Array.isArray(u) ? u.some((x) => walk(x, d + 1)) : !isPlainObject(u) || Object.getOwnPropertyNames(u).some((k) => isProtoKey(k) || walk(u[k], d + 1));
    seen.delete(u);
    return bad;
  };
  return walk(v, 0);
}

const MUT_KEYS: Record<LayoutMutation['op'], ReadonlySet<string>> = {
  close: new Set(['op', 'paneId']),
  swap: new Set(['op', 'a', 'b']),
  split: new Set(['op', 'targetId', 'orientation', 'newPaneId', 'widget', 'splitId', 'position', 'ratio']),
  float: new Set(['op', 'paneId', 'geometry']),
  dock: new Set(['op', 'paneId', 'targetSplitId', 'index']),
};
const okMin = (n: number, p: LayoutNodeProps): LayoutErrorCode | null =>
  (p.minSize !== undefined && (!Array.isArray(p.minSize) || p.minSize.length !== n || !p.minSize.every((x) => pos(x) && x <= 1))) ||
  (p.minPx !== undefined && (!Array.isArray(p.minPx) || p.minPx.length !== n || !p.minPx.every((x) => typeof x === 'number' && Number.isFinite(x) && x >= 0))) ? 'E_MIN_SIZE' : null;

const okSizes = (sz: unknown, n: number, p: LayoutNodeProps, cl?: readonly boolean[]): LayoutErrorCode | null => {
  if (!Array.isArray(sz) || sz.length !== n || n < 1) return 'E_SPLIT_RATIO';
  const me = okMin(n, p); if (me) return me;
  if (typeof sz[0] === 'number') {
    if (!sz.every((x) => pos(x) && x <= 1) || Math.abs((sz as number[]).reduce((a, b) => a + b, 0) - 1) > 1e-4) return 'E_SPLIT_RATIO';
    return p.minSize?.some((m, i) => !cl?.[i] && (sz[i] as number) + 1e-6 < m) ? 'E_MIN_SIZE' : null;
  }
  let allPct = true, pctSum = 0;
  for (let i = 0; i < n; i++) {
    const s = sz[i];
    const m = typeof s === 'string' ? /^(\d+(?:\.\d+)?)(px|fr|%)$/.exec(s.trim()) : null;
    if (!m || !(+m[1]! > 0)) return 'E_SPLIT_RATIO';
    if (m[2] === '%') pctSum += +m[1]!; else allPct = false;
    if ((m[2] === 'px' && p.minPx && !cl?.[i] && +m[1]! < p.minPx[i]!) || (m[2] === '%' && p.minSize && !cl?.[i] && +m[1]! / 100 + 1e-6 < p.minSize[i]!)) return 'E_MIN_SIZE';
  }
  return allPct && Math.abs(pctSum - 100) > 1e-2 ? 'E_SPLIT_RATIO' : null;
};

const okFloat = (g: unknown, strict?: 1): LayoutErrorCode | null => {
  if (!isPlainObject(g)) return 'E_INVALID_FLOAT';
  if (strict) { const k = validateKeys(g, FK); if (k) return k; }
  const [anc, off, w, h] = [g['anchor'], g['offset'], g['width'], g['height']];
  if (typeof anc !== 'string' || !/^(?:(?:top|bottom)-(?:start|center|end)|free)$/.test(anc) || !Array.isArray(off) || off.length !== 2 || !off.every((x) => typeof x === 'number' && Number.isFinite(x))) return 'E_INVALID_FLOAT';
  if (!(pos(w) || (typeof w === 'string' && /^(?:\d+(?:\.\d+)?(?:px|%)|min\([0-9a-z.%+\-/*,\s]{1,64}\))$/.test(w.trim())))) return 'E_INVALID_FLOAT';
  return (h !== undefined && h !== 'auto' && !pos(h)) || (g['minimized'] !== undefined && typeof g['minimized'] !== 'boolean') ? 'E_INVALID_FLOAT' : null;
};

export function validateLayout(raw: unknown): LayoutValidation<LayoutDocument> {
  if (!isPlainObject(raw)) return no('E_INVALID_LAYOUT');
  const dk = validateKeys(raw, DK); if (dk) return no(dk);
  if (raw['schemaVersion'] !== 1 || !isValidDocId(raw['id']) || (raw['title'] !== undefined && typeof raw['title'] !== 'string')) return no('E_INVALID_LAYOUT');
  const [ids, seen] = [Object.create(null) as Record<string, 1>, new Set<object>()];
  let ff = 0;
  const walk = (u: unknown, d: number, pt: string): LayoutDiagnostic | null => {
    if (!isPlainObject(u)) return dg('E_INVALID_LAYOUT');
    if (seen.has(u)) return dg('E_CYCLE', typeof u['id'] === 'string' ? u['id'] : undefined);
    const nk = validateKeys(u, NK); if (nk) return dg(nk);
    const [id, tag, slot] = [u['id'], u['tag'], u['slot']];
    if (!isValidNodeId(id)) return dg('E_INVALID_LAYOUT');
    if (d > MAX_LAYOUT_DEPTH) return dg('E_MAX_DEPTH', id);
    if (own(ids, id)) return dg('E_DUPLICATE_ID', id);
    ids[id] = 1;
    if (typeof tag !== 'string' || !/^imp-(?:shell|split|grid|stack|tabs|pane|scroll)$/.test(tag)) return dg('E_INVALID_LAYOUT', id);
    if (slot !== undefined && (typeof slot !== 'string' || !/^(?:topbar|rail|main|drawer|bottombar|float)$/.test(slot) || pt !== 'imp-shell')) return dg('E_INVALID_LAYOUT', id);
    if (u['props'] !== undefined) { if (!isPlainObject(u['props'])) return dg('E_INVALID_LAYOUT', id); const pk = validateKeys(u['props'], PK); if (pk) return dg(pk, id); }
    const p = (u['props'] ?? {}) as LayoutNodeProps;
    if (p.params !== undefined && (!isPlainObject(p.params) || hasProtoKey(p.params))) return dg('E_PROTO_KEY', id);
    if (p.pin !== undefined && (typeof p.pin !== 'string' || !PIN_RE.test(p.pin) || (p.pin === 'global' && (tag !== 'imp-pane' || slot !== 'float')))) return dg('E_INVALID_PIN', id);
    if (slot === 'float' && p.anchor !== undefined) {
      const fe = okFloat({ anchor: p.anchor, offset: p.offset ?? [0, 0], width: p.width ?? 320, ...(p.height !== undefined ? { height: p.height } : {}), ...(p.minimized !== undefined ? { minimized: p.minimized } : {}) });
      if (fe) return dg(fe, id);
      if (p.anchor === 'free' && ++ff > MAX_FREE_FLOATS) return dg('E_MAX_FREE_FLOATS', id);
    }
    if (u['children'] !== undefined && !Array.isArray(u['children'])) return dg('E_INVALID_LAYOUT', id);
    const ch = (u['children'] ?? []) as unknown[];
    if (tag === 'imp-split') {
      if ((p.orientation !== undefined && p.orientation !== 'horizontal' && p.orientation !== 'vertical') || !ch.length) return dg('E_INVALID_LAYOUT', id);
      for (const b of [p.collapsible, p.collapsed]) if (b !== undefined && (!Array.isArray(b) || b.length !== ch.length || !b.every((x) => typeof x === 'boolean'))) return dg('E_INVALID_LAYOUT', id);
      if (p.collapsed?.some((c, i) => c && p.collapsible && !p.collapsible[i])) return dg('E_INVALID_LAYOUT', id);
      if (p.collapsed?.every(Boolean)) return dg('E_SPLIT_RATIO', id);
      const se = p.sizes !== undefined ? okSizes(p.sizes, ch.length, p, p.collapsed) : okMin(ch.length, p);
      if (se) return dg(se, id);
      if (p.breakpoints !== undefined) {
        if (!Array.isArray(p.breakpoints)) return dg('E_INVALID_LAYOUT', id);
        for (const bp of p.breakpoints) {
          if (!isPlainObject(bp)) return dg('E_INVALID_LAYOUT', id);
          const bk = validateKeys(bp, BK); if (bk) return dg(bk, id);
          if (!pos(bp['belowPx']) || typeof bp['mode'] !== 'string' || !/^(?:drawer-trail|drawer-lead|tabs|nav-stack)$/.test(bp['mode'])) return dg('E_INVALID_LAYOUT', id);
          if (bp['primary'] !== undefined && (typeof bp['primary'] !== 'string' || !ch.some((k) => isPlainObject(k) && k['id'] === bp['primary']))) return dg('E_UNKNOWN_NODE', id);
        }
      }
    }
    seen.add(u);
    for (const c of ch) { const ce = walk(c, d + 1, tag); if (ce) return ce; }
    seen.delete(u);
    return null;
  };
  const e = walk(raw['root'], 1, '');
  return e ? { ok: false, diagnostics: [e] } : { ok: true, value: raw as unknown as LayoutDocument };
}

const idx = (r: LayoutNode): Record<string, LayoutNode> => { const m = dict<LayoutNode>(); const w = (n: LayoutNode): void => { m[n.id] = n; n.children?.forEach(w); }; w(r); return m; };
const edit = (n: LayoutNode, fn: (x: LayoutNode) => LayoutNode | null): LayoutNode | null => { const ch = n.children?.map((c) => edit(c, fn)).filter((x): x is LayoutNode => x !== null); return fn(ch ? { ...n, children: ch } : n); };
const even = (n: number): number[] => Array.from({ length: n }, () => 1 / n);
const remapBp = (p: LayoutNodeProps, ch: readonly LayoutNode[], from?: string, to?: string): LayoutNodeProps =>
  p.breakpoints ? { ...p, breakpoints: p.breakpoints.map((b) => !b.primary ? b : b.primary === from && to ? { ...b, primary: to } : ch.some((c) => c.id === b.primary) ? b : { ...b, ...(ch[0] ? { primary: ch[0].id } : {}) }) } : p;
const rebal = (n: LayoutNode): LayoutNode | null => {
  if (n.tag !== 'imp-split' || !n.children) return n;
  if (!n.children.length) return null;
  if (n.children.length === 1) return { ...n.children[0]!, ...(n.slot ? { slot: n.slot } : {}) };
  const p = n.props ? remapBp(n.props, n.children) : undefined;
  if (p?.sizes?.length === n.children.length) return p === n.props ? n : { ...n, props: p };
  const { minPx: _x, minSize: _s, collapsible: _l, collapsed: _c, ...rest } = p ?? {};
  return { ...n, props: { ...rest, sizes: even(n.children.length) } };
};

function patch(base: LayoutDocument, d: LayoutDelta): LayoutValidation<LayoutDocument> {
  if (d.mutations !== undefined && !Array.isArray(d.mutations)) return no('E_INVALID_LAYOUT');
  let root = base.root;
  const glob = (n?: LayoutNode): boolean => n?.props?.pin === 'global';
  const reSlot = ({ slot: _s, ...x }: LayoutNode, s?: ShellSlot): LayoutNode => (s ? { ...x, slot: s } : x);
  for (const rawM of d.mutations ?? []) {
    if (!isPlainObject(rawM) || typeof rawM['op'] !== 'string' || !own(MUT_KEYS, rawM['op'])) return no('E_INVALID_LAYOUT');
    const mk = validateKeys(rawM, MUT_KEYS[rawM['op'] as LayoutMutation['op']]); if (mk) return no(mk);
    const m = rawM as unknown as LayoutMutation;
    const mp = idx(root);
    if (m.op === 'close') {
      if (!isValidNodeId(m.paneId)) return no('E_INVALID_LAYOUT');
      const t = own(mp, m.paneId) ? mp[m.paneId] : undefined;
      if (!t || m.paneId === root.id) return no('E_UNKNOWN_NODE', m.paneId);
      if (Object.values(idx(t)).some(glob)) return no('E_GLOBAL_PIN_PROTECTED', m.paneId);
      root = edit(root, (n) => (n.id === m.paneId ? null : rebal(n))) ?? root;
    } else if (m.op === 'swap') {
      if (!isValidNodeId(m.a) || !isValidNodeId(m.b)) return no('E_INVALID_LAYOUT');
      const [a, b] = [own(mp, m.a) ? mp[m.a] : undefined, own(mp, m.b) ? mp[m.b] : undefined];
      if (!a || !b) return no('E_UNKNOWN_NODE');
      if (glob(a) || glob(b)) return no('E_GLOBAL_PIN_PROTECTED', glob(a) ? m.a : m.b);
      if (m.a !== m.b) {
        if (own(idx(a), m.b) || own(idx(b), m.a)) return no('E_CYCLE');
        root = edit(root, (n) => (n.id === m.a ? reSlot(b, n.slot) : n.id === m.b ? reSlot(a, n.slot) : rebal(n)))!;
      }
    } else if (m.op === 'split') {
      if (!isValidNodeId(m.targetId) || !isValidNodeId(m.newPaneId) || (m.splitId !== undefined && !isValidNodeId(m.splitId)) ||
          (m.orientation !== 'horizontal' && m.orientation !== 'vertical') || (m.position !== undefined && m.position !== 'before' && m.position !== 'after')) return no('E_INVALID_LAYOUT');
      const t = own(mp, m.targetId) ? mp[m.targetId] : undefined;
      if (!t || m.targetId === root.id) return no('E_UNKNOWN_NODE', m.targetId);
      if (typeof m.widget !== 'string' || !m.widget.trim()) return no('E_INVALID_LAYOUT', m.newPaneId);
      if (glob(t)) return no('E_GLOBAL_PIN_PROTECTED', m.targetId);
      const [{ slot, ...rest }, sid, bf] = [t, m.splitId ?? `${m.targetId}_${m.newPaneId}`, m.position === 'before'];
      if (!isValidNodeId(sid)) return no('E_INVALID_LAYOUT');
      if (own(mp, m.newPaneId) || own(mp, sid) || sid === m.newPaneId) return no('E_DUPLICATE_ID', own(mp, m.newPaneId) ? m.newPaneId : sid);
      const r = m.ratio ?? 0.5; if (!pos(r) || r >= 1) return no('E_SPLIT_RATIO', m.targetId);
      const np: LayoutNode = { id: m.newPaneId, tag: 'imp-pane', props: { widget: m.widget } };
      root = edit(root, (n) => n.id === m.targetId
        ? { id: sid, tag: 'imp-split', ...(slot ? { slot } : {}), props: { orientation: m.orientation, sizes: bf ? [1 - r, r] : [r, 1 - r] }, children: bf ? [np, rest] : [rest, np] }
        : n.children && n.props?.breakpoints ? { ...n, props: remapBp(n.props, n.children, m.targetId, sid) } : n)!;
    } else if (m.op === 'float') {
      if (!isValidNodeId(m.paneId)) return no('E_INVALID_LAYOUT');
      const t = own(mp, m.paneId) ? mp[m.paneId] : undefined;
      if (!t || t.tag !== 'imp-pane' || root.tag !== 'imp-shell') return no('E_UNKNOWN_NODE', m.paneId);
      if (glob(t)) return no('E_GLOBAL_PIN_PROTECTED', m.paneId);
      const fe = okFloat(m.geometry, 1); if (fe) return no(fe, m.paneId);
      const s = edit(root, (n) => (n.id === m.paneId ? null : rebal(n)))!;
      root = { ...s, children: [...(s.children ?? []), { ...t, slot: 'float', props: { ...t.props, ...m.geometry } }] };
    } else if (m.op === 'dock') {
      if (!isValidNodeId(m.paneId) || !isValidNodeId(m.targetSplitId) || (m.index !== undefined && (typeof m.index !== 'number' || !Number.isInteger(m.index)))) return no('E_INVALID_LAYOUT');
      const [t, sp] = [own(mp, m.paneId) ? mp[m.paneId] : undefined, own(mp, m.targetSplitId) ? mp[m.targetSplitId] : undefined];
      if (!t || t.tag !== 'imp-pane' || sp?.tag !== 'imp-split') return no('E_UNKNOWN_NODE', m.paneId);
      if (glob(t)) return no('E_GLOBAL_PIN_PROTECTED', m.paneId);
      const { anchor: _a, offset: _o, width: _w, height: _h, minimized: _m, ...cp } = t.props ?? {};
      root = edit(root, (n) => {
        if (n.id === m.paneId) return null;
        if (n.id !== m.targetSplitId) return rebal(n);
        const ch = [...(n.children ?? [])]; ch.splice(Math.max(0, Math.min(ch.length, m.index ?? ch.length)), 0, { id: t.id, tag: 'imp-pane', props: { ...cp, pin: 'docked' } });
        return rebal({ ...n, children: ch });
      })!;
    } else return no('E_INVALID_LAYOUT');
  }
  const mp = idx(root);
  for (const r of [d.splitSizes, d.collapsed, d.pinned, d.floatRects, d.pinnedTabs]) if (r !== undefined) {
    if (!isPlainObject(r)) return no('E_INVALID_LAYOUT');
    for (const k of Object.getOwnPropertyNames(r)) { if (isProtoKey(k)) return no('E_PROTO_KEY'); if (!own(mp, k)) return no('E_UNKNOWN_NODE', k); }
  }
  for (const [id, sz] of Object.entries(d.splitSizes ?? {})) {
    if (mp[id]?.tag !== 'imp-split') return no('E_UNKNOWN_NODE', id);
    if (!Array.isArray(sz)) return no('E_SPLIT_RATIO', id);
  }
  for (const [id, cl] of Object.entries(d.collapsed ?? {})) {
    if (mp[id]?.tag !== 'imp-split') return no('E_UNKNOWN_NODE', id);
    if (!Array.isArray(cl)) return no('E_INVALID_LAYOUT', id);
    if (cl.some((v, i) => v === true && mp[id]?.children?.[i] && Object.values(idx(mp[id]!.children![i]!)).some(glob))) return no('E_GLOBAL_PIN_PROTECTED', id);
  }
  for (const [id, pin] of Object.entries(d.pinned ?? {})) { if (typeof pin !== 'string' || !PIN_RE.test(pin)) return no('E_INVALID_PIN', id); if (glob(mp[id]) && pin !== 'global') return no('E_GLOBAL_PIN_PROTECTED', id); }
  for (const [id, g] of Object.entries(d.floatRects ?? {})) { const fe = mp[id]?.slot !== 'float' ? 'E_INVALID_FLOAT' : okFloat(g, 1); if (fe) return no(fe, id); }
  if (d.pinnedTabs && Object.values(d.pinnedTabs).some((a) => !Array.isArray(a) || !a.every((x) => typeof x === 'string' && !isProtoKey(x)))) return no('E_INVALID_LAYOUT');
  if (d.zoomedPaneId !== undefined && d.zoomedPaneId !== null) {
    if (typeof d.zoomedPaneId !== 'string') return no('E_INVALID_LAYOUT');
    if (isProtoKey(d.zoomedPaneId)) return no('E_PROTO_KEY');
    if (mp[d.zoomedPaneId]?.tag !== 'imp-pane') return no('E_UNKNOWN_NODE', d.zoomedPaneId);
  }
  root = edit(root, (n) => {
    let p = n.props;
    if (d.splitSizes && own(d.splitSizes, n.id)) p = { ...p, sizes: [...d.splitSizes[n.id]!] };
    if (d.collapsed && own(d.collapsed, n.id)) p = { ...p, collapsed: [...d.collapsed[n.id]!] };
    if (d.pinned && own(d.pinned, n.id)) p = { ...p, pin: d.pinned[n.id]! };
    if (d.floatRects && own(d.floatRects, n.id)) p = { ...p, ...d.floatRects[n.id]! };
    return p && p !== n.props ? { ...n, props: p } : n;
  })!;
  return validateLayout({ ...base, root });
}

export function validateLayoutDelta(raw: unknown, base: LayoutDocument): LayoutValidation<LayoutDelta> {
  if (!isPlainObject(raw)) return no('E_INVALID_LAYOUT');
  const k = validateKeys(raw, LK); if (k) return no(k);
  const r = patch(base, raw as LayoutDelta);
  return r.ok ? { ok: true, value: raw as LayoutDelta } : r;
}

export function applyReservedInsets(el: HTMLElement, insets: ReservedInsets, rect: SafeRect): void {
  for (const k of ['top', 'bottom', 'start', 'end'] as const) el.style.setProperty(`--imp-reserve-${k}`, `${insets[k]}px`);
  el.setAttribute('data-safe-work-rect', '');
  (el as HTMLElement & { safeWorkRect?: SafeRect }).safeWorkRect = rect;
}

export function clampFloatGeometry(g: FloatGeometry, s: SafeRect, hdr = 32): FloatGeometry {
  if (g.anchor !== 'free') return g;
  const w = Math.min(typeof g.width === 'number' ? g.width : 320, Math.max(120, s.width - 16));
  const h = g.minimized ? hdr : typeof g.height === 'number' ? Math.min(g.height, Math.max(hdr, s.height - 16)) : undefined;
  const mx = Math.max(8, s.width - w - 8);
  let [x, y] = [Math.min(Math.max(8, g.offset[0]), mx), Math.min(Math.max(8, g.offset[1]), Math.max(8, s.height - hdr - 8))];
  if (x - 8 <= EDGE_SNAP_PX) x = 8; else if (mx - x <= EDGE_SNAP_PX) x = mx;
  if (y - 8 <= EDGE_SNAP_PX) y = 8;
  return { ...g, offset: [x, y], width: w, ...(h !== undefined ? { height: h } : {}) };
}

export function resolveLayout(base: LayoutDocument, o: ResolveLayoutOptions): ResolvedLayout {
  const tier = resolveViewportTier(o.width);
  const d = o.delta ?? (o.deltas && own(o.deltas, tier) ? o.deltas[tier] : undefined);
  const pr = d ? patch(base, d) : null;
  const doc = pr?.ok ? pr.value : base;
  const { rect: safeWorkRect, insets } = computeSafeWorkRect({ width: o.width, height: o.height }, o.safeRectOptions);
  const [demote, zoom] = [safeWorkRect.width < 640 || safeWorkRect.height < 420, pr?.ok && typeof d?.zoomedPaneId === 'string' ? d.zoomedPaneId : null];
  const [splits, panes, paneOrder, freeFloatIds] = [Object.create(null) as Record<string, ResolvedSplit>, Object.create(null) as Record<string, ResolvedPane>, [] as string[], [] as string[]];
  const walk = (n: LayoutNode, sl: ShellSlot, off: boolean): void => {
    const [s, p] = [n.slot ?? sl, n.props ?? {}];
    if (n.tag === 'imp-split' && n.children?.length) {
      const cw = o.containerWidths && own(o.containerWidths, n.id) ? o.containerWidths[n.id]! : safeWorkRect.width;
      const bp = [...(p.breakpoints ?? [])].sort((a, b) => a.belowPx - b.belowPx).find((b) => cw < b.belowPx);
      const [mode, childIds, collapsed]: [SplitMode, string[], boolean[]] = [bp?.mode ?? 'split', n.children.map((c) => c.id), n.children.map((_, i) => Boolean(p.collapsed?.[i]))];
      const activeChildId = bp?.primary && childIds.includes(bp.primary) ? bp.primary : (childIds.find((_, i) => !collapsed[i]) ?? childIds[0]!);
      splits[n.id] = { id: n.id, orientation: p.orientation ?? 'horizontal', mode, tracks: n.children.map((_, i) => (collapsed[i] ? '0px' : typeof p.sizes?.[i] === 'number' ? `${p.sizes[i]}fr` : String(p.sizes?.[i] ?? '1fr'))), collapsed, childIds, activeChildId };
      const last = childIds.length - 1;
      n.children.forEach((c, i) => walk(c, s, off || (mode === 'split' ? collapsed[i]! : mode === 'drawer-trail' && activeChildId !== childIds[last] ? collapsed[i]! || i === last : mode === 'drawer-lead' && activeChildId !== childIds[0] ? collapsed[i]! || i === 0 : c.id !== activeChildId)));
      return;
    }
    if (n.tag === 'imp-pane') {
      const pin: PanePin = p.pin ?? (s === 'topbar' || s === 'rail' || s === 'bottombar' ? 'viewport' : s === 'drawer' ? 'none' : 'docked');
      const rf: FloatGeometry | undefined = s === 'float' && p.anchor ? { anchor: p.anchor, offset: p.offset ?? [0, 0], width: p.width ?? 320, ...(p.height !== undefined ? { height: p.height } : {}), ...(p.minimized !== undefined ? { minimized: p.minimized } : {}) } : undefined;
      const free = rf?.anchor === 'free';
      if (free && !demote && freeFloatIds.length < MAX_FREE_FLOATS) freeFloatIds.push(n.id);
      const [zoomed, float] = [zoom === n.id, rf && free && !demote ? clampFloatGeometry(rf, safeWorkRect) : rf];
      const inert = pin !== 'global' && pin !== 'viewport' && Boolean(zoom ? !zoomed : off);
      paneOrder.push(n.id);
      panes[n.id] = { id: n.id, widget: p.widget ?? '', slot: s, pin, inert, hidden: inert, zoomed, demotedFloat: Boolean(free && demote), ...(float ? { float } : {}) };
    }
    n.children?.forEach((c) => walk(c, s, off));
  };
  walk(doc.root, 'main', false);
  return { id: doc.id, tier, document: doc, paneOrder, panes, splits, freeFloatIds, zoomedPaneId: zoom && own(panes, zoom) ? zoom : null, safeWorkRect, insets, reparentCount: 0 };
}

export const resetLayoutDelta = (): LayoutDelta => ({});
export const setTierDelta = (all: PerTierLayoutDeltas, tier: ViewportTier, d: LayoutDelta): PerTierLayoutDeltas => ({ ...all, [tier]: d });
export const resizeSplit = (d: LayoutDelta, b: LayoutDocument, id: string, sz: readonly TrackSize[]): LayoutValidation<LayoutDelta> => validateLayoutDelta({ ...d, splitSizes: { ...d.splitSizes, [id]: [...sz] } }, b);
export const setSplitCollapsed = (d: LayoutDelta, b: LayoutDocument, id: string, cl: readonly boolean[]): LayoutValidation<LayoutDelta> => validateLayoutDelta({ ...d, collapsed: { ...d.collapsed, [id]: [...cl] } }, b);
export const setPanePin = (d: LayoutDelta, b: LayoutDocument, id: string, pin: PanePin): LayoutValidation<LayoutDelta> => validateLayoutDelta({ ...d, pinned: { ...d.pinned, [id]: pin } }, b);
export const setFloatGeometry = (d: LayoutDelta, b: LayoutDocument, id: string, g: FloatGeometry): LayoutValidation<LayoutDelta> => validateLayoutDelta({ ...d, floatRects: { ...d.floatRects, [id]: g } }, b);
export const setZoomedPane = (d: LayoutDelta, b: LayoutDocument, id: string | null): LayoutValidation<LayoutDelta> => validateLayoutDelta({ ...d, zoomedPaneId: id }, b);

const filterRec = <T>(r: Readonly<Record<string, T>> | undefined, keep: (k: string) => boolean): Readonly<Record<string, T>> | undefined => {
  if (!r || !isPlainObject(r)) return r;
  const es = Object.entries(r).filter(([k]) => keep(k));
  return es.length ? Object.fromEntries(es) : undefined;
};

export function applyLayoutMutation(d: LayoutDelta, b: LayoutDocument, m: LayoutMutation, closed: readonly ClosedPaneEntry[] = []): LayoutValidation<{ readonly delta: LayoutDelta; readonly closed: readonly ClosedPaneEntry[] }> {
  const rd: unknown = d;
  if (!isPlainObject(rd) || (d.mutations !== undefined && !Array.isArray(d.mutations))) return no('E_INVALID_LAYOUT');
  const mutations = [...(d.mutations ?? []), m];
  const st = patch(b, { mutations }); if (!st.ok) return st;
  const cur = patch(b, d);
  const [prevMp, nextMp] = [idx(cur.ok ? cur.value.root : b.root), idx(st.value.root)];
  const sameSplit = (id: string): boolean => own(nextMp, id) && nextMp[id]!.tag === 'imp-split' && nextMp[id]!.children?.length === prevMp[id]?.children?.length;
  const [ss, cl] = [filterRec(d.splitSizes, sameSplit), filterRec(d.collapsed, sameSplit)];
  const [pn, pt] = [filterRec(d.pinned, (k) => own(nextMp, k)), filterRec(d.pinnedTabs, (k) => own(nextMp, k))];
  const fr = filterRec(d.floatRects, (k) => own(nextMp, k) && nextMp[k]!.slot === 'float');
  const zp = typeof d.zoomedPaneId === 'string' && own(nextMp, d.zoomedPaneId) && nextMp[d.zoomedPaneId]!.tag === 'imp-pane' ? d.zoomedPaneId : undefined;
  const delta: LayoutDelta = {
    ...(ss ? { splitSizes: ss } : {}), ...(cl ? { collapsed: cl } : {}), ...(pn ? { pinned: pn } : {}),
    ...(fr ? { floatRects: fr } : {}), ...(pt ? { pinnedTabs: pt } : {}),
    ...(zp ? { zoomedPaneId: zp } : {}),
    mutations,
  };
  const r = validateLayoutDelta(delta, b); if (!r.ok) return r;
  if (m.op !== 'close') return { ok: true, value: { delta, closed } };
  return { ok: true, value: { delta, closed: [{ paneId: m.paneId, widget: prevMp[m.paneId]?.props?.widget ?? '', restoreDelta: d }, ...closed].slice(0, MAX_CLOSED_PANES) } };
}

export function movePaneElement(parent: Element, el: Element, before: Node | null = null): void {
  const mv = (parent as Element & { moveBefore?: (n: Element, ref: Node | null) => void }).moveBefore;
  if (typeof mv === 'function' && el.isConnected && parent.isConnected && el.getRootNode() === parent.getRootNode()) mv.call(parent, el, before);
  else parent.insertBefore(el, before);
}

export function findSpatialNeighbor(rects: Readonly<Record<string, SafeRect>>, from: string, dir: SpatialDir, last?: SafeRect): string | null {
  const cur = own(rects, from) ? rects[from] : undefined; if (!cur) return null;
  const [ref, hz, sg] = [last ?? cur, dir === 'left' || dir === 'right', dir === 'right' || dir === 'down' ? 1 : -1];
  let [best, bestS] = [null as string | null, Infinity];
  for (const id of Object.keys(rects)) if (id !== from) {
    const r = rects[id]!;
    const gap = hz ? (sg > 0 ? r.left - cur.right : cur.left - r.right) : (sg > 0 ? r.top - cur.bottom : cur.top - r.bottom);
    if (gap < -1) continue;
    const ov = hz ? Math.min(ref.bottom, r.bottom) - Math.max(ref.top, r.top) : Math.min(ref.right, r.right) - Math.max(ref.left, r.left);
    const cr = hz ? Math.abs(r.top + r.height / 2 - ref.top - ref.height / 2) : Math.abs(r.left + r.width / 2 - ref.left - ref.width / 2);
    const s = Math.max(0, gap) * 1000 + (ov > 0 ? -ov : 1e5 + cr);
    if (s < bestS) { bestS = s; best = id; }
  }
  return best;
}
