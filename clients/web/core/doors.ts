// Headless action doors, write-once ConfirmGate seal, strict taint clamp & undo (clients/web/SPEC.md).

import { type ReadonlySignal, computed } from './reactive';

export type DoorClass = 'read' | 'two-way' | 'one-way';
export type Capability =
  | 'ui.read' | 'ui.navigate' | 'ui.select' | 'ui.layout' | 'ui.clipboard'
  | 'state.read' | `state.read:${string}`
  | 'state.write' | `state.write:${string}`
  | 'plugin.action' | `plugin.action:${string}`
  | 'agent.spawn' | 'shell';

export interface CapabilityManifest {
  readonly capabilities: readonly Capability[];
  readonly reads?: readonly string[];
  readonly writes?: readonly string[];
  readonly tainted?: boolean;
}

export type CommandSource = 'pointer' | 'keyboard' | 'omnibox' | 'webmcp' | 'server' | 'frame' | 'mount';
export type Handle = `${'human' | 'agent' | 'role' | 'node'}:${string}`;
export type EntityKey = `node:${string}` | `row:${string}:${string}` | `edge:${string}:${string}:${Handle}`;

export interface ConfirmIntent {
  readonly commandId: string;
  readonly title: string;
  readonly summary: string;
  readonly target?: string;
  readonly actionLabel: string;
  readonly tone: 'warn' | 'danger';
  readonly capabilities: readonly Capability[];
  readonly details?: readonly { readonly key: string; readonly value: string }[];
  readonly caller: {
    readonly source: CommandSource;
    readonly actorLabel: string;
    readonly paneId: string | null;
    readonly tainted: boolean;
  };
}

export type ConfirmHandler = (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>;
export type DoorErrorCode = 'E_CONFIRM_SEALED' | 'E_CONFIRM_TIMEOUT' | 'E_VERSION_CONFLICT';

export class DoorError extends Error {
  readonly code: DoorErrorCode;
  constructor(code: DoorErrorCode, msg: string) { super(msg); this.name = 'DoorError'; this.code = code; }
}

export const CONFIRM_TIMEOUT_MS = 120_000;
export const HUMAN_UNDO_LIMIT = 50;
export const AGENT_BATCH_LIMIT = 32;
export const DEFAULT_COALESCE_MS = 600;

export const CONFIRM_MAX_QUEUED = 4;

const freeze = Object.freeze;
export const FIRST_PARTY_MANIFEST: CapabilityManifest = freeze({
  capabilities: freeze<Capability[]>([
    'ui.read', 'ui.navigate', 'ui.select', 'ui.layout', 'ui.clipboard',
    'state.read', 'state.write', 'plugin.action', 'agent.spawn', 'shell',
  ]),
  reads: freeze(['*']),
  writes: freeze(['*']),
});

const clean = (s: string, n: number): string => s.replace(/[\x00-\x1f\x7f]/g, ' ').trim().slice(0, n);

export interface ConfirmSeal {
  seal(handler: ConfirmHandler): void;
  isSealed(): boolean;
  request(intent: ConfirmIntent, signal: AbortSignal, timeoutMs?: number): Promise<boolean>;
}

export function createConfirmSeal(): ConfirmSeal {
  let fn: ConfirmHandler | null = null;
  let [tail, depth]: [Promise<void>, number] = [Promise.resolve(), 0];
  return {
    seal(h) {
      if (fn) throw new DoorError('E_CONFIRM_SEALED', 'Sealed');
      if (typeof h !== 'function') throw new TypeError('Expected function');
      fn = h;
    },
    isSealed: () => fn !== null,
    async request(raw, signal, ms = CONFIRM_TIMEOUT_MS) {
      if (!fn || raw.caller.tainted || signal.aborted || depth > CONFIRM_MAX_QUEUED) return false;
      const details = raw.details?.map((d) => freeze({ key: clean(d.key, 64), value: clean(d.value, 256) }));
      const intent: ConfirmIntent = freeze({
        commandId: clean(raw.commandId, 128),
        title: clean(raw.title, 160),
        summary: clean(raw.summary, 512),
        ...(raw.target !== undefined ? { target: clean(raw.target, 256) } : {}),
        actionLabel: clean(raw.actionLabel, 24) || 'Confirm',
        tone: raw.tone === 'danger' ? 'danger' : 'warn',
        capabilities: freeze([...raw.capabilities]),
        ...(details ? { details: freeze(details) } : {}),
        caller: freeze({
          source: raw.caller.source,
          actorLabel: clean(raw.caller.actorLabel, 96) || raw.caller.source,
          paneId: raw.caller.paneId,
          tainted: false,
        }),
      });
      const prev = tail;
      depth++;
      let release!: () => void;
      const slot = new Promise<void>((r) => { release = r; });
      tail = prev.then(() => slot);
      const ac = new AbortController();
      const relay = (): void => ac.abort(signal.reason);
      signal.addEventListener('abort', relay, { once: true });
      let t: ReturnType<typeof setTimeout> | undefined;
      let onAbort!: () => void;
      const aborted = new Promise<false>((res) => { onAbort = () => res(false); ac.signal.addEventListener('abort', onAbort, { once: true }); });
      try {
        const ready = await Promise.race([prev.then(() => true), aborted]);
        if (!ready || ac.signal.aborted) return false;
        const job = Promise.resolve().then(() => fn!(intent, ac.signal)).catch(() => false);
        const race: Promise<boolean>[] = [job, aborted];
        if (ms > 0 && Number.isFinite(ms)) {
          race.push(new Promise<never>((_, rej) => {
            t = setTimeout(() => { rej(new DoorError('E_CONFIRM_TIMEOUT', intent.commandId)); ac.abort(); }, ms);
          }));
        }
        const ok = await Promise.race(race);
        return !signal.aborted && ok === true;
      } finally {
        depth--;
        clearTimeout(t);
        ac.signal.removeEventListener('abort', onAbort);
        signal.removeEventListener('abort', relay);
        release();
      }
    },
  };
}

const rootSeal = createConfirmSeal();
export const sealConfirmHandler = (h: ConfirmHandler): void => rootSeal.seal(h);
export const isConfirmSealed = (): boolean => rootSeal.isSealed();
export const requestConfirm = (i: ConfirmIntent, s: AbortSignal, ms?: number): Promise<boolean> => rootSeal.request(i, s, ms);

export const isAgentSource = (s: CommandSource): boolean => s === 'webmcp' || s === 'server';
export const isReadOnlyCapability = (c: Capability): boolean =>
  c === 'ui.read' || c === 'state.read' || c.startsWith('state.read:');

export function clampTaintedManifest(m: CapabilityManifest): CapabilityManifest {
  if (!m.tainted) return m;
  return freeze({
    capabilities: freeze(m.capabilities.filter(isReadOnlyCapability)),
    ...(m.reads ? { reads: freeze([...m.reads]) } : {}),
    tainted: true,
  });
}

const inScope = (s: string, list?: readonly string[]): boolean =>
  Boolean(s && list?.some((p) => p === '*' || p === s || (p.endsWith(':*') && s.startsWith(p.slice(0, -1)))));
const hasScoped = (caps: readonly string[], b: string, s: string): boolean =>
  caps.some((c) => c === `${b}:${s}` || (c.startsWith(`${b}:`) && c.endsWith(':*') && s.startsWith(c.slice(b.length + 1, -1))));
const hasCap = (caps: readonly string[], b: string, s: string): boolean => caps.includes(b) || hasScoped(caps, b, s);

export const canRead = (scope: string, m: CapabilityManifest): boolean => {
  const e = clampTaintedManifest(m);
  return hasCap(e.capabilities, 'state.read', scope) && inScope(scope, e.reads);
};
export const canWrite = (scope: string, m: CapabilityManifest): boolean =>
  !m.tainted && hasCap(m.capabilities, 'state.write', scope) && inScope(scope, m.writes);

export function can(cap: Capability, m: CapabilityManifest | null | undefined): boolean {
  if (!m) return false;
  const e = clampTaintedManifest(m);
  const i = cap.indexOf(':');
  if (i < 0) {
    if ((cap === 'state.read' && !e.reads?.length) || (cap === 'state.write' && !e.writes?.length)) return false;
    return e.capabilities.includes(cap);
  }
  const [b, s] = [cap.slice(0, i), cap.slice(i + 1)];
  if (!s) return false;
  if (b === 'state.read') return canRead(s, e);
  if (b === 'state.write') return canWrite(s, e);
  return b === 'plugin.action' && hasCap(e.capabilities, b, s);
}

export interface UndoEntry {
  readonly id: string;
  readonly batchId?: string;
  readonly commandId: string;
  readonly label: string;
  readonly timestamp: number;
  readonly source: CommandSource;
  readonly expectedVersion?: { readonly key: EntityKey; readonly version: number };
  readonly undo: () => Promise<void> | void;
  readonly redo?: () => Promise<void> | void;
}

export interface UndoPushOptions { readonly scopeId?: string; readonly coalesceKey?: string; readonly coalesceWindowMs?: number; }
export interface UndoFilter { readonly source?: CommandSource; readonly scopeId?: string; }
export interface AgentUndoBatch { readonly batchId: string; readonly source: CommandSource; readonly timestamp: number; readonly entries: readonly UndoEntry[]; }
export interface UndoStackOptions { readonly humanLimit?: number; readonly agentBatchLimit?: number; readonly getVersion?: (key: EntityKey) => number | undefined; }

export interface UndoStack {
  push(entry: UndoEntry, opts?: UndoPushOptions): void;
  undo(filter?: UndoFilter): Promise<UndoEntry | null>;
  redo(filter?: UndoFilter): Promise<UndoEntry | null>;
  undoAgentBatch(batchId?: string): Promise<AgentUndoBatch | null>;
  humanEntries(): readonly UndoEntry[];
  redoEntries(): readonly UndoEntry[];
  agentBatches(): readonly AgentUndoBatch[];
  pruneScope(scopeId: string): void;
  pruneEntity(key: EntityKey): void;
  clear(): void;
}

interface Slot { e: UndoEntry; s?: string; k?: string; v?: number; }

export function createUndoStack(opts: UndoStackOptions = {}): UndoStack {
  const [maxH, maxB] = [Math.max(1, opts.humanLimit ?? HUMAN_UNDO_LIMIT), Math.max(1, opts.agentBatchLimit ?? AGENT_BATCH_LIMIT)];
  let [undo, redo]: [Slot[], Slot[]] = [[], []];
  const batches = new Map<string, Slot[]>();

  const chk = (x: Slot): void => {
    const ev = x.e.expectedVersion;
    const want = x.v ?? ev?.version;
    const cur = ev ? opts.getVersion?.(ev.key) : undefined;
    if (ev && cur !== undefined && cur !== want) throw new DoorError('E_VERSION_CONFLICT', ev.key);
  };
  const pop = async (from: Slot[], to: Slot[], f: UndoFilter | undefined, re: boolean): Promise<UndoEntry | null> => {
    for (let i = from.length - 1; i >= 0; i--) {
      const x = from[i]!;
      if ((!f?.source || x.e.source === f.source) && (!f?.scopeId || x.s === f.scopeId) && (!re || x.e.redo)) {
        chk(x);
        from.splice(i, 1);
        await (re ? x.e.redo!() : x.e.undo());
        if (re || x.e.redo) {
          const nv = x.e.expectedVersion ? opts.getVersion?.(x.e.expectedVersion.key) : undefined;
          to.push({ e: x.e, ...(x.s ? { s: x.s } : {}), ...(nv !== undefined ? { v: nv } : {}) });
        }
        return x.e;
      }
    }
    return null;
  };
  const drop = (p: (x: Slot) => boolean): void => {
    undo = undo.filter((x) => !p(x));
    redo = redo.filter((x) => !p(x));
    for (const [k, a] of batches) { const r = a.filter((x) => !p(x)); if (r.length) batches.set(k, r); else batches.delete(k); }
  };
  const toBatch = (batchId: string, a: Slot[]): AgentUndoBatch =>
    ({ batchId, source: a[0]!.e.source, timestamp: a[a.length - 1]!.e.timestamp, entries: a.map((x) => x.e) });

  return {
    push(e, o = {}) {
      const x: Slot = { e, ...(o.scopeId ? { s: o.scopeId } : {}), ...(o.coalesceKey ? { k: o.coalesceKey } : {}) };
      if (isAgentSource(e.source)) {
        const id = e.batchId || e.id;
        const a = batches.get(id) ?? [];
        batches.delete(id);
        if (!a.length && batches.size >= maxB) batches.delete(batches.keys().next().value!);
        a.push(x);
        batches.set(id, a);
        return;
      }
      redo = [];
      const top = undo[undo.length - 1];
      if (top && o.coalesceKey && top.k === o.coalesceKey && top.s === o.scopeId &&
          top.e.source === e.source && top.e.commandId === e.commandId &&
          e.timestamp - top.e.timestamp <= (o.coalesceWindowMs ?? DEFAULT_COALESCE_MS)) {
        top.e = { ...e, id: top.e.id, undo: top.e.undo };
        delete top.v;
      } else if (undo.push(x) > maxH) undo.shift();
    },
    undo: (f) => pop(undo, redo, f, false),
    redo: (f) => pop(redo, undo, f, true),
    async undoAgentBatch(id = Array.from(batches.keys()).pop()) {
      const a = id ? batches.get(id) : undefined;
      if (!id || !a?.length) return null;
      const seen = new Set<EntityKey>();
      for (let i = a.length - 1; i >= 0; i--) {
        const key = a[i]!.e.expectedVersion?.key;
        if (key && !seen.has(key)) { seen.add(key); chk(a[i]!); }
      }
      batches.delete(id);
      for (let i = a.length - 1; i >= 0; i--) await a[i]!.e.undo();
      return toBatch(id, a);
    },
    humanEntries: () => undo.map((x) => x.e),
    redoEntries: () => redo.map((x) => x.e),
    agentBatches: () => Array.from(batches, ([id, a]) => toBatch(id, a)),
    pruneScope: (id) => drop((x) => x.s === id),
    pruneEntity: (key) => drop((x) => x.e.expectedVersion?.key === key),
    clear() { undo = []; redo = []; batches.clear(); },
  };
}

export const defaultUndoStack: UndoStack = createUndoStack();
export const undoAgentBatch = (batchId?: string): Promise<AgentUndoBatch | null> => defaultUndoStack.undoAgentBatch(batchId);

/** Strips global `lastSeq` (and non-offline `lastSyncedAt`) for plugins while projecting resets into `storeEpoch`. */
export function projectPluginSync<T>(raw: ReadonlySignal<object>): ReadonlySignal<T> {
  type B = Readonly<Record<string, unknown>>;
  let c: B | undefined, ps = -1, pe: unknown, se = 0;
  return computed(() => {
    const { lastSeq: q, lastSyncedAt: t, ...r } = raw.value as B, nq = typeof q === 'number';
    if (!c || r.storeId !== c.storeId) { ps = -1; pe = r.storeEpoch; se = 0; }
    else if (nq && q < ps && r.storeEpoch === pe) se++;
    if (nq) ps = q;
    pe = r.storeEpoch;
    const n: B = { ...r, ...(r.phase === 'offline' && typeof t === 'number' && { lastSyncedAt: t }), storeEpoch: (typeof pe === 'number' ? pe : 0) + se }, k = Object.keys(n);
    return (c && k.length === Object.keys(c).length && k.every((x) => Object.is(c![x], n[x])) ? c : (c = freeze(n))) as unknown as T;
  });
}
