// Drivable element & virtual collection registry with monotonic ref & mandatory expectEpoch (clients/web/SPEC.md).

import type { CommandSpec, DispatchResult, Dispatcher, JsonSchema } from './dispatch';
import type { CapabilityManifest, CommandSource, DoorClass } from './doors';
import {
  getActiveModalRoot, getDefaultCommandRuntime, getResponderChain, isElementInert,
  isElementVisible, isInConfirmScope, registerResponderCommand, resolvePaneId,
} from './focus';

export type JsonValue = string | number | boolean | null | readonly JsonValue[] | { readonly [k: string]: JsonValue };
export type JsonObject = { readonly [k: string]: JsonValue };

export interface DrivableSpec<TState extends JsonObject = JsonObject> {
  readonly kind: string;
  readonly key?: string | (() => string);
  readonly label: string | (() => string);
  readonly state: () => TState;
  readonly tainted?: () => boolean;
  readonly commands?: readonly CommandSpec[];
  readonly expose?: 'direct' | 'inspect';
}

export interface DrivableHandle { readonly ref: string; bumpEpoch(): void; }

export interface DrivableNodeSnapshot {
  readonly ref: string;
  readonly key?: string;
  readonly stateEpoch: number;
  readonly kind: string;
  readonly label: string;
  readonly paneId: string | null;
  readonly focused: boolean;
  readonly tainted?: boolean;
  readonly state: JsonObject;
  readonly commands: readonly { readonly id: string; readonly door: DoorClass; readonly description: string; readonly argsSchema?: JsonSchema }[];
  readonly children?: readonly DrivableNodeSnapshot[];
}

export interface UiActArgs {
  readonly ref?: string;
  readonly key?: string;
  readonly paneId?: string;
  readonly itemKey?: string;
  readonly command: string;
  readonly args?: Record<string, unknown>;
  readonly expectEpoch?: number;
  readonly batchId?: string;
}

export interface AgentCaller {
  readonly source: CommandSource;
  readonly actorLabel?: string;
  readonly manifest: CapabilityManifest;
  readonly signal?: AbortSignal;
  readonly batchId?: string;
}

export interface EnumerateDrivablesOptions { readonly paneId?: string; readonly key?: string; readonly depth?: number; }

export interface DrivableRegistry {
  attachDrivable<TState extends JsonObject>(el: HTMLElement, spec: DrivableSpec<TState>, opts: { readonly signal: AbortSignal }): DrivableHandle;
  enumerate(opts?: EnumerateDrivablesOptions): readonly DrivableNodeSnapshot[];
  inspectRef(ref: string): DrivableNodeSnapshot | null;
  isSurfaceTainted(el: Element | null): boolean;
  hasTaintedSurface(): boolean;
  act<T = unknown>(req: UiActArgs, caller: AgentCaller): Promise<DispatchResult<T>>;
}

export const MAX_STATE_BYTES = 4096;
const enc = new TextEncoder();
const val = (v?: string | (() => string)): string | undefined => (typeof v === 'function' ? v() : v)?.trim() || undefined;

interface Node { ref: string; el: HTMLElement; spec: DrivableSpec; epoch: number; }

const isLive = (n: Node): boolean => {
  if (!n.el.isConnected || isElementInert(n.el) || isInConfirmScope(n.el)) return false;
  for (let e: Element | null = n.el; e; e = e.parentElement) if (e.getAttribute('aria-hidden') === 'true') return false;
  const m = getActiveModalRoot(n.el.ownerDocument);
  if (m && !m.contains(n.el) && !getResponderChain(n.el).includes(m)) return false;
  return isElementVisible(n.el);
};

const safeJson = (v: unknown): string | undefined => { try { return JSON.stringify(v); } catch { return undefined; } };

function boundState(raw: JsonObject): JsonObject {
  const s = safeJson(raw);
  if (s && enc.encode(s).byteLength <= MAX_STATE_BYTES) return JSON.parse(s) as JsonObject;
  const out: Record<string, JsonValue> = { _truncated: true };
  let used = 20;
  for (const [k, v] of Object.entries(raw ?? {})) {
    if (k === '_truncated' || k === '__proto__') continue;
    const p = safeJson({ [k]: v });
    const n = p ? enc.encode(p).byteLength : 0;
    if (p && n && used + n <= MAX_STATE_BYTES) { out[k] = (JSON.parse(p) as JsonObject)[k]!; used += n; }
  }
  return out;
}

interface ActRuntime {
  readonly defaultDispatcher: Dispatcher;
  readonly mintClientOpId: (ms?: number) => string;
  readonly clampTaintedManifest: (m: CapabilityManifest) => CapabilityManifest;
  readonly isAgentSource: (s: CommandSource) => boolean;
}
let actLoad: Promise<ActRuntime> | null = null;
function loadActRuntime(): Promise<ActRuntime> {
  return (actLoad ??= import('./dispatch.js')
    .then((d) => (getDefaultCommandRuntime() as ActRuntime | null) ?? Promise.reject(new Error(`Uninitialized ${typeof d.defaultDispatcher}`)))
    .catch((e: unknown) => { actLoad = null; throw e; }));
}

export function createDrivableRegistry(disp: Dispatcher | undefined = undefined): DrivableRegistry {
  let seq = 0;
  const byRef = new Map<string, Node>();
  const byEl = new WeakMap<Element, Node>();
  const isSurfaceTainted = (el: Element | null): boolean =>
    getResponderChain(el).some((e) => e.getAttribute('data-tainted') === 'true' || byEl.get(e)?.spec.tainted?.() === true);

  const snap = (n: Node, kids: Map<Node, Node[]>, d: number): DrivableNodeSnapshot => {
    const key = val(n.spec.key);
    const ae = n.el.ownerDocument?.activeElement ?? null;
    const ch = d > 0 ? kids.get(n)?.map((c) => snap(c, kids, d - 1)) : undefined;
    return {
      ref: n.ref, ...(key ? { key } : {}), stateEpoch: n.epoch, kind: n.spec.kind,
      label: val(n.spec.label) ?? (n.el.getAttribute('aria-label') ?? n.spec.kind),
      paneId: resolvePaneId(n.el), focused: Boolean(ae && (ae === n.el || n.el.contains(ae))),
      ...(isSurfaceTainted(n.el) ? { tainted: true } : {}), state: boundState(n.spec.state()),
      commands: (n.spec.commands ?? []).filter((c) => c.expose?.webmcp !== 'never').map((c) => ({
        id: c.id, door: c.door, description: c.description, ...(c.argsSchema ? { argsSchema: c.argsSchema } : {}),
      })),
      ...(ch?.length ? { children: ch } : {}),
    };
  };

  return {
    attachDrivable(el, spec, { signal }) {
      const ref = `d${++seq}`;
      if (signal.aborted) return { ref, bumpEpoch() {} };
      const cmdAc = new AbortController();
      const node: Node = { ref, el, spec: spec as unknown as DrivableSpec, epoch: 1 };
      const drop = (): void => { cmdAc.abort(); byRef.delete(ref); if (byEl.get(el) === node) byEl.delete(el); };
      try {
        for (const c of spec.commands ?? []) {
          if (disp) disp.registerCommand(el, c, cmdAc.signal);
          else registerResponderCommand(el, c, cmdAc.signal, drop);
        }
      }
      catch (e) { cmdAc.abort(); throw e; }
      byRef.set(ref, node); byEl.set(el, node);
      signal.addEventListener('abort', drop, { once: true });
      return { ref, bumpEpoch() { if (byRef.has(ref)) node.epoch++; } };
    },
    enumerate(o = {}) {
      const sub = [...byRef.values()].filter((n) => isLive(n) && (!o.paneId || resolvePaneId(n.el) === o.paneId));
      const set = new Set(sub);
      const kids = new Map<Node, Node[]>();
      const roots: Node[] = [];
      for (const n of sub) {
        const p = getResponderChain(n.el).slice(1).map((e) => byEl.get(e)).find((x) => x && set.has(x));
        if (p) kids.set(p, [...(kids.get(p) ?? []), n]); else roots.push(n);
      }
      const list = o.key !== undefined ? sub.filter((n) => val(n.spec.key) === o.key) : roots;
      return list.map((n) => snap(n, kids, Math.max(0, o.depth ?? 8)));
    },
    inspectRef(ref) { const n = byRef.get(ref); return n && isLive(n) ? snap(n, new Map(), 0) : null; },
    isSurfaceTainted,
    hasTaintedSurface() {
      for (const n of byRef.values()) if (n.el.isConnected && isSurfaceTainted(n.el) && isLive(n)) return true;
      return false;
    },
    async act<T = unknown>(req: UiActArgs, caller: AgentCaller): Promise<DispatchResult<T>> {
      const rt = (getDefaultCommandRuntime() as ActRuntime | null) ?? await loadActRuntime();
      const d = disp ?? rt.defaultDispatcher;
      const fail = (code: 'E_NOT_FOUND' | 'E_INVALID_ARGS' | 'E_STALE_TARGET', message: string, snapshot?: DrivableNodeSnapshot): DispatchResult<T> =>
        ({ ok: false, code, message, clientOpId: rt.mintClientOpId(), ...(snapshot ? { snapshot } : {}) });
      if (req.args !== undefined && (typeof req.args !== 'object' || req.args === null || Array.isArray(req.args))) {
        return fail('E_INVALID_ARGS', 'args must be an object');
      }
      let node: Node | undefined;
      if (req.ref !== undefined) {
        const h = byRef.get(req.ref);
        if (!h || !isLive(h) || (req.key !== undefined && val(h.spec.key) !== req.key) ||
            (req.paneId !== undefined && resolvePaneId(h.el) !== req.paneId)) return fail('E_NOT_FOUND', req.ref);
        node = h;
      } else if (req.key !== undefined) {
        const hits = [...byRef.values()].filter((n) => isLive(n) && val(n.spec.key) === req.key && (!req.paneId || resolvePaneId(n.el) === req.paneId));
        if (!hits.length) return fail('E_NOT_FOUND', req.key);
        if (hits.length > 1) return fail('E_INVALID_ARGS', `Ambiguous '${req.key}'`);
        node = hits[0]!;
      } else return fail('E_INVALID_ARGS', 'ref or key required');

      const cmd = (node.spec.commands ?? []).find((c) => c.id === req.command) ?? d.resolveCommand(req.command, node.el)?.spec;
      if (!cmd || (rt.isAgentSource(caller.source) && cmd.expose?.webmcp === 'never')) return fail('E_NOT_FOUND', req.command);
      if ((rt.isAgentSource(caller.source) && cmd.door !== 'read' && req.expectEpoch === undefined) ||
          (req.expectEpoch !== undefined && req.expectEpoch !== node.epoch)) {
        return fail('E_STALE_TARGET', `epoch ${node.epoch}`, snap(node, new Map(), 0));
      }
      const target = node;
      const manifest = isSurfaceTainted(target.el) ? rt.clampTaintedManifest({ ...caller.manifest, tainted: true }) : caller.manifest;
      const batchId = req.batchId ?? caller.batchId;
      return d.dispatch<T>(req.command, req.itemKey !== undefined ? { ...(req.args ?? {}), itemKey: req.itemKey } : req.args, {
        source: caller.source, target: target.el, paneId: req.paneId ?? resolvePaneId(target.el), manifest,
        ...(caller.actorLabel ? { actorLabel: caller.actorLabel } : {}),
        ...(caller.signal ? { signal: caller.signal } : {}),
        ...(batchId ? { batchId } : {}),
        verifyBeforeRun: () => {
          if (cmd.door !== 'read' && isSurfaceTainted(target.el)) return { code: 'E_TAINT_BLOCKED', message: req.command };
          if (req.expectEpoch === undefined) return null;
          if (!byRef.has(target.ref) || !isLive(target)) return { code: 'E_NOT_FOUND', message: target.ref };
          return target.epoch !== req.expectEpoch ? { code: 'E_STALE_TARGET', message: `epoch ${target.epoch}`, snapshot: snap(target, new Map(), 0) } : null;
        },
      });
    },
  };
}

export const defaultDrivableRegistry: DrivableRegistry = createDrivableRegistry();
export const attachDrivable: DrivableRegistry['attachDrivable'] = (el, s, o) => defaultDrivableRegistry.attachDrivable(el, s, o);
export const enumerateDrivables: DrivableRegistry['enumerate'] = (o) => defaultDrivableRegistry.enumerate(o);
export const actOnDrivable: DrivableRegistry['act'] = (r, c) => defaultDrivableRegistry.act(r, c);
