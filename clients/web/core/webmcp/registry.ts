// Active-scope <= 32-tool WebMCP projection, ui.inspect & TOCTOU-free ui.act (clients/web/SPEC.md).

import { type CommandSpec, type DispatchResult, type Dispatcher, type JsonSchema, defaultDispatcher, mintClientOpId, validateJsonSchema } from '../dispatch';
import { type Capability, type CapabilityManifest, type DoorClass, FIRST_PARTY_MANIFEST, can, clampTaintedManifest, isAgentSource, isReadOnlyCapability } from '../doors';
import { type AgentCaller, type DrivableHandle, type DrivableNodeSnapshot, type DrivableRegistry, type DrivableSpec, type JsonObject, type UiActArgs, createDrivableRegistry } from '../drivable';
import { type FocusLayer, getActiveModalRoot, getResponderChain, getTopFocusLayer, isElementInert, isElementVisible, isInConfirmScope, resolvePaneId } from '../focus';
import type { ReadonlySignal, SubscribableSignal } from '../key';
import { type SyncStatus, dict, hasProtoKey, isPlainObject, isProtoKey, isValidCapability, own, sanitizeRecord, utf8 } from '../mount';

export type { AgentCaller, DrivableNodeSnapshot, ReadonlySignal, SubscribableSignal, UiActArgs };
export type ToolSource = 'shell' | 'widget' | 'component' | 'frame';
export type WebMcpErrorCode = 'E_INVALID_TOOL_NAME' | 'E_TOOL_NAME_COLLISION' | 'E_FRAME_TOOL_LIMIT' | 'E_INVALID_SCHEMA';
export class WebMcpError extends Error {
  readonly code: WebMcpErrorCode;
  constructor(code: WebMcpErrorCode, msg: string = code) { super(msg); this.code = code; }
}
export interface ToolAnnotations { readonly readOnlyHint: boolean; readonly destructiveHint: boolean; readonly idempotentHint: boolean; readonly door: DoorClass; readonly capabilities: readonly Capability[]; readonly paneId: string | null; readonly source: ToolSource; }
export interface ProjectedTool { readonly name: string; readonly description: string; readonly inputSchema: JsonSchema; readonly annotations: ToolAnnotations; readonly execute: (input: Record<string, unknown>, caller?: AgentCaller) => Promise<DispatchResult>; }
export type SyncSummary = Pick<SyncStatus, 'storeId' | 'phase' | 'lastSeq' | 'pendingCount' | 'conflictCount' | 'unknownCount'>;
export interface PaneSummary { readonly paneId: string; readonly widget: string; readonly title: string; readonly slot: string; readonly pin?: string; readonly focused: boolean; }
export interface InspectOptions { readonly paneId?: string; readonly ref?: string; readonly key?: string; readonly depth?: number; readonly maxBytes?: number; readonly cursor?: string; }
export interface InspectSnapshot { readonly tabId: string; readonly view: string; readonly activePaneId: string | null; readonly focusLayer: FocusLayer; readonly humanActive: boolean; readonly surfaceTainted: boolean; readonly sync: SyncSummary; readonly panes: readonly PaneSummary[]; readonly tree: readonly DrivableNodeSnapshot[]; readonly nextCursor?: string; }
export interface RegisterToolOptions { readonly scope?: Element | null; readonly source?: ToolSource; readonly priority?: number; readonly idempotent?: boolean; readonly signal: AbortSignal; }
export interface FrameToolSpec { readonly name: string; readonly title?: string; readonly description: string; readonly door: DoorClass; readonly doorFloor?: DoorClass; readonly capabilities: readonly Capability[]; readonly argsSchema?: JsonSchema; readonly idempotent?: boolean; readonly run: (args: Record<string, unknown>, signal: AbortSignal) => unknown | Promise<unknown>; }
export interface WebMcpRegistryOptions {
  readonly dispatcher?: Dispatcher; readonly drivables?: DrivableRegistry;
  readonly getTabId?: () => string; readonly getView?: () => string;
  readonly getActivePaneId?: () => string | null; readonly getActiveOverlayRoot?: () => Element | null;
  readonly getPanes?: () => readonly PaneSummary[]; readonly getSync?: () => SyncSummary;
  readonly getManifest?: () => CapabilityManifest | undefined; readonly isTainted?: () => boolean;
  readonly evaluateWhen?: (when: string, target: Element | null) => boolean; readonly document?: Document;
}
export interface WebMcpRegistry {
  readonly tools: SubscribableSignal<readonly ProjectedTool[]>;
  registerCommand<A = Record<string, unknown>, R = unknown>(spec: CommandSpec<A, R>, opts: RegisterToolOptions): void;
  registerFrameTools(scope: Element, frameId: string, specs: readonly FrameToolSpec[], signal: AbortSignal): readonly string[];
  attachDrivable<S extends JsonObject = JsonObject>(el: HTMLElement, spec: DrivableSpec<S>, opts: { readonly signal: AbortSignal; readonly source?: ToolSource }): DrivableHandle;
  inspect(opts?: InspectOptions): InspectSnapshot;
  act(req: UiActArgs, caller: AgentCaller): Promise<DispatchResult>;
  call(nameOrId: string, input: Record<string, unknown> | undefined, caller: AgentCaller): Promise<DispatchResult>;
  resolveDoor(req: { readonly command: string; readonly ref?: string; readonly key?: string; readonly paneId?: string }): DoorClass | undefined;
  isSurfaceTainted(target?: Element | null): boolean;
  refresh(): readonly ProjectedTool[];
}

export const [MAX_PROJECTED_TOOLS, MAX_INSPECT_BYTES, MAX_FRAME_TOOLS, MAX_FRAME_DIRECT_TOOLS] = [32, 16_384, 16, 8];
const [SEG_RE, RANK] = [/^[a-z0-9][a-z0-9_-]{0,23}$/, { read: 0, 'two-way': 1, 'one-way': 2 }];
const CORE = ['layout.switch_view', 'layout.focus', 'layout.split', 'layout.resize', 'layout.zoom', 'ui.undo'];
const [TS, TI, EMPTY]: [JsonSchema, JsonSchema, JsonSchema] = [{ type: 'string' }, { type: 'integer' }, { type: 'object', additionalProperties: false }];
const INSP_S: JsonSchema = { type: 'object', additionalProperties: false, properties: { paneId: TS, ref: TS, key: TS, depth: TI, maxBytes: TI, cursor: TS } };
const ACT_S: JsonSchema = { type: 'object', additionalProperties: false, required: ['command'], properties: { ref: TS, key: TS, paneId: TS, itemKey: TS, command: TS, args: { type: 'object' }, expectEpoch: TI, batchId: TS } };
const IDLE: SyncSummary = { storeId: 'default', phase: 'live', lastSeq: 0, pendingCount: 0, conflictCount: 0, unknownCount: 0 };
const fail = (code: 'E_INVALID_ARGS' | 'E_NOT_FOUND' | 'E_TAINT_BLOCKED' | 'E_CAP_DENIED', message: string = code): DispatchResult => ({ ok: false, code, message, clientOpId: mintClientOpId() });
const anyTaint = (ns: readonly DrivableNodeSnapshot[]): boolean => ns.some((n) => Boolean(n.tainted || (n.children && anyTaint(n.children))));

export const sanitizeToolInput = (raw: unknown): Record<string, unknown> | null => sanitizeRecord(raw);
export const isValidToolName = (n: string): boolean => !isProtoKey(n) && /^[a-z][a-z0-9_-]{1,63}$/.test(n);
export const toToolName = (id: string): string => { const n = id.replace(/\./g, '__'); if (!isValidToolName(n)) throw new WebMcpError('E_INVALID_TOOL_NAME', id); return n; };
const stripDesc = (s: string): string => s.replace(/[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]/g, ' ').replace(/\[([^\]]*)\]\([^)]*\)/g, '$1').replace(/https?:\/\/\S+/gi, '').replace(/\s+/g, ' ').trim();
export const sanitizeToolDescription = (s: string, d: DoorClass): string => `${stripDesc(s).slice(0, 192 - d.length).trimEnd()} [door:${d}]`;

interface Entry { id: string; name: string; spec: CommandSpec; scope: Element | null; source: ToolSource; prio: number; idem: boolean; frame?: string; }

export function createWebMcpRegistry(o: WebMcpRegistryOptions = {}): WebMcpRegistry {
  const [disp, list, subs] = [o.dispatcher ?? defaultDispatcher, [] as Entry[], new Set<(t: readonly ProjectedTool[]) => void>()];
  const gDisp: Dispatcher = {
    ...disp,
    dispatch: (id, a, d) => disp.dispatch(id, a, d && isAgentSource(d.source ?? 'pointer') ? {
      ...d,
      verifyBeforeRun: () => { const sp = disp.resolveCommand(id, d.target)?.spec; return sp && !ro(sp) && tainted(d.target) ? { code: 'E_TAINT_BLOCKED', message: id } : (d.verifyBeforeRun?.() ?? null); },
    } : d),
  };
  const drv = o.drivables ?? createDrivableRegistry(gDisp);
  let [cur, sig0, inT, dirty] = [[] as readonly ProjectedTool[], '', false, true];
  const ariaHid = (e: Element): boolean => { for (let c: Element | null = e; c; c = c.parentElement) if (c.getAttribute?.('aria-hidden') === 'true') return true; return false; };
  const live = (e: Element): boolean => !isElementInert(e) && !ariaHid(e) && isElementVisible(e);
  const pane = (): string | null => o.getActivePaneId?.() ?? resolvePaneId((o.document ?? globalThis.document)?.activeElement ?? null);
  const modal = (): Element | null => { const m = o.getActiveOverlayRoot?.() ?? getActiveModalRoot(o.document); return m && live(m) ? m : null; };
  const okSc = (e: Element | null, m: Element | null): boolean => (e === null ? !m : !isInConfirmScope(e) && live(e) && (!m || m.contains(e) || getResponderChain(e).includes(m)));
  const ro = (s: CommandSpec): boolean => s.door === 'read' && s.capabilities.every(isReadOnlyCapability);
  const maxDoor = (a: DoorClass, b: DoorClass): DoorClass => (RANK[a] >= RANK[b] ? a : b);
  const tainted = (t?: Element | null): boolean => {
    if (o.isTainted?.() || o.getManifest?.()?.tainted) return true;
    if (inT) return false;
    inT = true;
    try { return Boolean((t && drv.isSurfaceTainted(t)) || drv.hasTaintedSurface() || list.some((e) => e.scope && drv.isSurfaceTainted(e.scope) && live(e.scope))); }
    finally { inT = false; }
  };
  const wrap = (c?: AgentCaller, t?: Element | null): AgentCaller => {
    const m = c?.manifest ?? o.getManifest?.() ?? FIRST_PARTY_MANIFEST;
    return { ...c, source: c?.source ?? 'webmcp', manifest: m.tainted || tainted(t) ? clampTaintedManifest({ ...m, tainted: true }) : m };
  };
  const findDoor = (q: { readonly command: string; readonly ref?: string; readonly key?: string; readonly paneId?: string }): DoorClass | undefined => {
    if (typeof q.command !== 'string' || !q.command || isProtoKey(q.command) || /^ui(?:\.|__)(?:act|call)$/.test(q.command)) return undefined;
    if (/^ui(?:\.|__)inspect$/.test(q.command)) return 'read';
    let out: DoorClass | undefined;
    const bump = (d?: DoorClass): void => { if (d && own(RANK, d)) out = out ? maxDoor(out, d) : d; };
    const m = modal();
    const es = list.filter((e) => (e.id === q.command || e.name === q.command) && e.spec.expose?.webmcp !== 'never' && (!q.paneId || (e.scope && resolvePaneId(e.scope) === q.paneId)) && okSc(e.scope, m));
    for (const e of es) bump(e.spec.door);
    const id = es[0]?.id ?? list.find((e) => e.id === q.command || e.name === q.command)?.id ?? q.command;
    if (q.ref !== undefined || q.key !== undefined) {
      const snaps = q.ref !== undefined ? [drv.inspectRef(q.ref)].filter((x): x is DrivableNodeSnapshot => x !== null)
        : drv.enumerate({ ...(q.paneId ? { paneId: q.paneId } : {}), ...(q.key ? { key: q.key } : {}) });
      const scan = (ns: readonly DrivableNodeSnapshot[]): void => {
        for (const n of ns) {
          for (const c of n.commands) if (c.id === id || c.id === q.command || c.id.replace(/\./g, '__') === q.command) bump(c.door);
          if (n.children) scan(n.children);
        }
      };
      scan(snaps);
    }
    if (!out) bump(disp.getDoor(id));
    return out;
  };

  const inspect = (io: InspectOptions = {}): InspectSnapshot => {
    const [ap, lim] = [pane(), Math.max(256, Math.min(MAX_INSPECT_BYTES, io.maxBytes ?? MAX_INSPECT_BYTES))];
    const all = io.ref !== undefined ? [drv.inspectRef(io.ref)].filter((x): x is DrivableNodeSnapshot => x !== null)
      : drv.enumerate({ ...(io.paneId ? { paneId: io.paneId } : {}), ...(io.key ? { key: io.key } : {}), ...(io.depth !== undefined ? { depth: io.depth } : {}) });
    const head = { tabId: o.getTabId?.() ?? 'tab_local', view: o.getView?.() ?? '', activePaneId: ap, focusLayer: getTopFocusLayer(o.document), humanActive: disp.isHumanActive(io.paneId ?? ap, false), surfaceTainted: Boolean(o.isTainted?.() || o.getManifest?.()?.tainted || anyTaint(all)), sync: o.getSync?.() ?? IDLE, panes: o.getPanes?.() ?? [] };
    const tree: DrivableNodeSnapshot[] = [];
    let nextCursor: string | undefined;
    for (let i = io.cursor && /^\d+$/.test(io.cursor) ? Math.min(+io.cursor, all.length) : 0; i < all.length; i++) {
      tree.push(all[i]!);
      if (utf8.encode(JSON.stringify({ ...head, tree, nextCursor: `${i + 1}` })).byteLength > lim) {
        if (tree.length > 1) { tree.pop(); nextCursor = `${i}`; } else if (i + 1 < all.length) nextCursor = `${i + 1}`;
        break;
      }
    }
    return { ...head, tree, ...(nextCursor ? { nextCursor } : {}) };
  };

  const exec = async (id: string, sp: CommandSpec, sc: Element | null, raw: unknown, caller?: AgentCaller, pid?: string, bid?: string): Promise<DispatchResult> => {
    const a = sanitizeRecord(raw); if (!a) return fail('E_INVALID_ARGS');
    const c = wrap(caller, sc);
    if (c.manifest.tainted && !ro(sp)) return fail('E_TAINT_BLOCKED', id);
    if (!okSc(sc, modal())) return fail('E_NOT_FOUND', id);
    const b = bid ?? c.batchId;
    return disp.dispatch(id, a, {
      source: c.source, target: sc, paneId: pid ?? (sc ? resolvePaneId(sc) : pane()), manifest: c.manifest,
      ...(c.actorLabel ? { actorLabel: c.actorLabel } : {}), ...(c.signal ? { signal: c.signal } : {}), ...(b ? { batchId: b } : {}),
      verifyBeforeRun: () => (!ro(sp) && tainted(sc) ? { code: 'E_TAINT_BLOCKED', message: id } : null),
    });
  };

  const act = async (req: UiActArgs, caller: AgentCaller): Promise<DispatchResult> => {
    if (!isPlainObject(req) || typeof req.command !== 'string' || !req.command || isProtoKey(req.command)) return fail('E_INVALID_ARGS');
    if (req.expectEpoch !== undefined && (typeof req.expectEpoch !== 'number' || !Number.isInteger(req.expectEpoch) || req.expectEpoch < 0 || (req.ref === undefined && req.key === undefined))) return fail('E_INVALID_ARGS');
    const a = sanitizeRecord(req.args); if (!a) return fail('E_INVALID_ARGS');
    const m = modal();
    if (req.ref !== undefined || req.key !== undefined) {
      const hits = list.filter((x) => x.id === req.command || x.name === req.command);
      const liveHit = hits.find((x) => okSc(x.scope, m)) ?? hits[0];
      const [id, c] = [liveHit?.id ?? req.command, wrap(caller)];
      if (liveHit && liveHit.spec.expose?.webmcp === 'never') return fail('E_NOT_FOUND', id);
      if (c.manifest.tainted && (liveHit ? !ro(liveHit.spec) : (findDoor({ command: id, ...(req.ref !== undefined ? { ref: req.ref } : {}), ...(req.key !== undefined ? { key: req.key } : {}), ...(req.paneId !== undefined ? { paneId: req.paneId } : {}) }) ?? 'two-way') !== 'read')) return fail('E_TAINT_BLOCKED', id);
      return drv.act({ ...req, command: id, args: a }, c);
    }
    const [arg, ap] = [req.itemKey !== undefined ? { ...a, itemKey: req.itemKey } : a, pane()];
    const matches = list.filter((e) => (e.id === req.command || e.name === req.command) && e.spec.expose?.webmcp !== 'never' && (!req.paneId || (e.scope && resolvePaneId(e.scope) === req.paneId)) && okSc(e.scope, m) && (!e.spec.when || !o.evaluateWhen || o.evaluateWhen(e.spec.when, e.scope)));
    const hit = matches.find((e) => ap && e.scope && resolvePaneId(e.scope) === ap) ?? matches[0];
    if (hit) return exec(hit.id, hit.spec, hit.scope, arg, caller, req.paneId, req.batchId);
    const r = !m ? disp.resolveCommand(req.command, null) : null;
    return !r || r.spec.expose?.webmcp === 'never' ? fail('E_NOT_FOUND', req.command) : exec(req.command, r.spec, r.scope, arg, caller, req.paneId, req.batchId);
  };

  const meta = (name: string, desc: string, inputSchema: JsonSchema, roHint: boolean, execute: ProjectedTool['execute']): ProjectedTool => ({
    name, description: sanitizeToolDescription(desc, 'read'), inputSchema,
    annotations: { readOnlyHint: roHint, destructiveHint: false, idempotentHint: roHint, door: 'read', capabilities: ['ui.read'], paneId: null, source: 'shell' }, execute,
  });
  const mInsp = meta('ui__inspect', 'Inspect visible panes and drivable state', INSP_S, true, async (r) => { const a = sanitizeRecord(r); return a && !validateJsonSchema(INSP_S, a) ? { ok: true, value: inspect(a as InspectOptions), clientOpId: mintClientOpId(), outcome: 'applied' } : fail('E_INVALID_ARGS'); });
  const mAct = meta('ui__act', 'Invoke a drivable or overflow command', ACT_S, false, async (r, c) => { const a = sanitizeRecord(r); return a && !validateJsonSchema(ACT_S, a) ? act(a as unknown as UiActArgs, wrap(c)) : fail('E_INVALID_ARGS'); });

  const domCmp = (a: Element | null, b: Element | null): number => {
    if (a === b) return 0;
    if (!a || !b) return a ? -1 : 1;
    const p = typeof a.compareDocumentPosition === 'function' ? a.compareDocumentPosition(b) : 0;
    return p & 4 ? -1 : p & 2 ? 1 : 0;
  };
  const sigOf = (ts: readonly ProjectedTool[]): string => ts.map((t) => `${t.name}:${t.annotations.door}:${t.annotations.idempotentHint}:${t.annotations.paneId ?? ''}:${t.description}:${JSON.stringify(t.inputSchema)}`).join('\n');
  const build = (emit: boolean): readonly ProjectedTool[] => {
    const [m, ap, st, rm] = [modal(), pane(), tainted(), o.getManifest?.()];
    const mf = rm && st ? clampTaintedManifest({ ...rm, tainted: true }) : rm;
    const bkt = (e: Entry): 0 | 1 | 2 => (CORE.includes(e.id) ? 0 : (m ? Boolean(e.scope && okSc(e.scope, m)) : Boolean(ap && e.scope && resolvePaneId(e.scope) === ap)) ? 1 : 2);
    const cand = list.filter((e) => e.spec.expose?.webmcp !== 'never' && e.spec.expose?.webmcp !== 'inspect' && (!st || ro(e.spec)) && okSc(e.scope, m) && (!e.spec.when || !o.evaluateWhen || o.evaluateWhen(e.spec.when, e.scope)) && (!mf || e.spec.capabilities.every((c) => can(c, mf))))
      .sort((a, b) => { const ba = bkt(a), bb = bkt(b); return ba - bb || (ba === 2 ? domCmp(a.scope, b.scope) : 0) || b.prio - a.prio || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0); });
    const [out, used, fc, caps] = [[mInsp, mAct] as ProjectedTool[], Object.assign(dict<1>(), { ui__inspect: 1, ui__act: 1 }), dict<number>(), [6, 16, 8]];
    for (const e of cand) {
      const b = bkt(e);
      if (caps[b]! <= 0 || out.length >= MAX_PROJECTED_TOOLS || own(used, e.name) || (e.frame && (fc[e.frame] ?? 0) >= MAX_FRAME_DIRECT_TOOLS)) continue;
      caps[b]!--; used[e.name] = 1; if (e.frame) fc[e.frame] = (fc[e.frame] ?? 0) + 1;
      const d = e.spec.door;
      out.push({ name: e.name, description: sanitizeToolDescription(e.spec.description, d), inputSchema: e.spec.argsSchema ?? EMPTY, annotations: { readOnlyHint: d === 'read', destructiveHint: d === 'one-way', idempotentHint: e.idem, door: d, capabilities: [...e.spec.capabilities], paneId: e.scope ? resolvePaneId(e.scope) : null, source: e.source }, execute: (r, c) => exec(e.id, e.spec, e.scope, r, c) });
    }
    cur = Object.freeze(out); dirty = false;
    if (emit && subs.size) {
      const sg = sigOf(cur);
      if (sg !== sig0) { sig0 = sg; for (const f of [...subs]) f(cur); }
    }
    return cur;
  };
  const mark = (): void => { if (subs.size) build(true); else dirty = true; };

  const add = (spec: CommandSpec, scope: Element | null, source: ToolSource, prio: number, idem: boolean, signal: AbortSignal, bind: boolean, frame?: string, customName?: string): string => {
    if (typeof spec.id !== 'string' || isProtoKey(spec.id)) throw new WebMcpError('E_INVALID_TOOL_NAME', typeof spec.id === 'string' ? spec.id : '');
    if (spec.argsSchema && hasProtoKey(spec.argsSchema)) throw new WebMcpError('E_INVALID_SCHEMA', spec.id);
    const name = customName ?? toToolName(spec.id);
    if (!isValidToolName(name)) throw new WebMcpError('E_INVALID_TOOL_NAME', name);
    if (/^ui__(?:inspect|act|call)$/.test(name) || list.some((e) => e.name === name && (e.id !== spec.id || e.scope === scope))) throw new WebMcpError('E_TOOL_NAME_COLLISION', name);
    if (signal.aborted) return name;
    if (bind) disp.registerCommand(scope, spec, signal);
    const e: Entry = { id: spec.id, name, spec, scope, source, prio, idem, ...(frame ? { frame } : {}) };
    list.push(e);
    signal.addEventListener('abort', () => { const i = list.indexOf(e); if (i >= 0) { list.splice(i, 1); mark(); } }, { once: true });
    return name;
  };

  return {
    tools: { get value() { return build(false); }, peek: () => (dirty ? build(false) : cur), subscribe: (f) => { if (!subs.size) sig0 = sigOf(dirty ? build(false) : cur); subs.add(f); return () => { subs.delete(f); }; } },
    registerCommand(sp, ro2) { add(sp as CommandSpec, ro2.scope ?? null, ro2.source ?? 'widget', ro2.priority ?? 0, ro2.idempotent ?? sp.door === 'read', ro2.signal, true); mark(); },
    registerFrameTools(scope, fid, specs, signal) {
      if (signal.aborted) return [];
      if (typeof fid !== 'string' || isProtoKey(fid) || !SEG_RE.test(fid)) throw new WebMcpError('E_INVALID_TOOL_NAME', typeof fid === 'string' ? fid : '');
      if (list.filter((e) => e.frame === fid).length + specs.length > MAX_FRAME_TOOLS) throw new WebMcpError('E_FRAME_TOOL_LIMIT', fid);
      const [ac, ns] = [new AbortController(), [] as string[]]; const ab = (): void => ac.abort(); signal.addEventListener('abort', ab, { once: true });
      try {
        for (const s of specs) {
          if (typeof s.name !== 'string' || isProtoKey(s.name) || !SEG_RE.test(s.name)) throw new WebMcpError('E_INVALID_TOOL_NAME', typeof s.name === 'string' ? s.name : '');
          if (typeof s.description !== 'string' || (s.title !== undefined && typeof s.title !== 'string') || !own(RANK, s.door) || (s.doorFloor !== undefined && !own(RANK, s.doorFloor)) || !Array.isArray(s.capabilities) || !s.capabilities.every(isValidCapability)) throw new WebMcpError('E_INVALID_SCHEMA', s.name);
          const capFl: DoorClass = s.capabilities.every(isReadOnlyCapability) ? 'read' : 'two-way';
          const fl = s.doorFloor ? maxDoor(s.doorFloor, capFl) : capFl;
          const [door, title, desc]: [DoorClass, string, string] = [maxDoor(s.door, fl), (s.title ?? s.name).slice(0, 80), stripDesc(s.description).slice(0, 180) || s.name];
          ns.push(add({ id: `pane.f_${fid}.t_${s.name}`, title, description: desc, door, capabilities: s.capabilities, ...(s.argsSchema ? { argsSchema: s.argsSchema } : {}), ...(door === 'one-way' ? { confirm: () => ({ title, summary: desc, target: `Sandbox ${fid}`, tone: 'warn' }) } : {}), run: (a, cx) => s.run(a, cx.signal) }, scope, 'frame', 0, s.idempotent ?? door === 'read', ac.signal, true, fid, `pane_${fid}_${s.name}`));
        }
        mark(); return ns;
      } catch (e) { ac.abort(); signal.removeEventListener('abort', ab); throw e; }
    },
    attachDrivable(el, sp, ao) {
      const [ac, tf] = [new AbortController(), sp.tainted];
      if (ao.signal.aborted) ac.abort();
      const h = drv.attachDrivable(el, { ...(sp as unknown as DrivableSpec), tainted: () => Boolean(tf?.() || (o.drivables ? tainted() : (o.isTainted?.() || o.getManifest?.()?.tainted))) }, { signal: ac.signal });
      const drop = (): void => { ac.abort(); mark(); };
      if (!ao.signal.aborted) ao.signal.addEventListener('abort', drop, { once: true });
      try {
        if (!ac.signal.aborted && sp.expose !== 'inspect') for (const c of sp.commands ?? []) if (c.expose?.webmcp !== 'never' && c.expose?.webmcp !== 'inspect') add(c, el, ao.source ?? 'component', 0, c.door === 'read', ac.signal, false);
        mark(); return h;
      } catch (e) { ao.signal.removeEventListener('abort', drop); drop(); throw e; }
    },
    inspect, act,
    async call(name, input, c) {
      const a = typeof name === 'string' && !isProtoKey(name) ? sanitizeRecord(input) : null; if (!a) return fail('E_INVALID_ARGS');
      const ts = build(false);
      const t = ts.find((x) => x.name === name) ?? (name === 'ui.inspect' ? ts[0] : /^ui(?:\.|__)(?:act|call)$/.test(name) ? ts[1] : undefined);
      return t ? t.execute(a, c) : act({ command: name, args: a, ...(c.batchId ? { batchId: c.batchId } : {}) }, c);
    },
    resolveDoor: findDoor,
    isSurfaceTainted: tainted,
    refresh: () => build(true),
  };
}
