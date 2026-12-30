// Unified 5-trigger command dispatcher, JsonSchema gate, UUIDv7 clientOpId & E_HUMAN_ACTIVE (clients/web/SPEC.md).

import {
  type Capability, type CapabilityManifest, type CommandSource, type ConfirmIntent, type ConfirmSeal,
  type DoorClass, DoorError, FIRST_PARTY_MANIFEST, type UndoEntry, type UndoStack,
  can, canRead, canWrite, clampTaintedManifest, defaultUndoStack, isAgentSource,
  isReadOnlyCapability, requestConfirm,
} from './doors';
import { getResponderChain, isEditableElement, resolvePaneId, setDefaultCommandSink } from './focus';
import { type CompiledWhen, type ContextValue, type WhenExpr, compileWhen } from './key';

export interface JsonSchema {
  readonly type?: 'object' | 'array' | 'string' | 'number' | 'integer' | 'boolean' | 'null';
  readonly description?: string;
  readonly properties?: Readonly<Record<string, JsonSchema>>;
  readonly required?: readonly string[];
  readonly enum?: readonly (string | number | boolean)[];
  readonly items?: JsonSchema;
  readonly minimum?: number; readonly maximum?: number;
  readonly maxLength?: number; readonly maxItems?: number;
  readonly additionalProperties?: boolean;
}

export interface CommandContext {
  readonly target: Element | null;
  readonly scope: Element | null;
  readonly paneId: string | null;
  readonly source: CommandSource;
  readonly actorLabel: string;
  readonly batchId?: string;
  readonly manifest: CapabilityManifest;
  readonly signal: AbortSignal;
  readonly clientOpId: string;
  readonly prepare?: () => Promise<void> | void;
}

export interface CommandResult<T = unknown> {
  readonly value: T;
  readonly undo?: () => Promise<void> | void;
  readonly redo?: () => Promise<void> | void;
  readonly expectedVersion?: UndoEntry['expectedVersion'];
  readonly undoToast?: boolean;
  readonly outcome?: 'applied' | 'pending' | 'unknown';
}

export interface CommandSpec<TArgs = Record<string, unknown>, TResult = unknown> {
  readonly id: string;
  readonly title: string;
  readonly description: string;
  readonly category?: string;
  readonly icon?: string;
  readonly door: DoorClass;
  readonly capabilities: readonly Capability[];
  readonly argsSchema?: JsonSchema;
  readonly when?: WhenExpr;
  readonly confirm?: (args: TArgs, ctx: CommandContext) => {
    readonly title: string; readonly summary: string; readonly target?: string;
    readonly actionLabel?: string; readonly tone?: 'warn' | 'danger';
    readonly details?: ConfirmIntent['details'];
  };
  readonly expose?: { readonly omnibox?: boolean; readonly webmcp?: 'direct' | 'inspect' | 'never' };
  readonly run: (args: TArgs, ctx: CommandContext) => Promise<CommandResult<TResult> | TResult> | CommandResult<TResult> | TResult;
}

export type DispatchErrorCode =
  | 'E_NOT_FOUND' | 'E_DISABLED_WHEN' | 'E_INVALID_ARGS' | 'E_CAP_DENIED' | 'E_TAINT_BLOCKED'
  | 'E_STALE_TARGET' | 'E_HUMAN_ACTIVE' | 'E_OFFLINE_ONE_WAY' | 'E_CANCELLED'
  | 'E_CONFIRM_TIMEOUT' | 'E_ABORTED' | 'E_OUTCOME_UNKNOWN' | 'E_HANDLER_FAILED';

export type DispatchResult<T = unknown> =
  | { readonly ok: true; readonly value: T; readonly clientOpId: string; readonly outcome: 'applied' | 'pending' }
  | { readonly ok: false; readonly code: DispatchErrorCode; readonly message: string; readonly clientOpId: string; readonly snapshot?: unknown };

export interface DispatchOptions {
  readonly source?: CommandSource;
  readonly actorLabel?: string;
  readonly target?: Element | null;
  readonly paneId?: string | null;
  readonly manifest?: CapabilityManifest;
  readonly signal?: AbortSignal;
  readonly batchId?: string;
  readonly coalesceKey?: string;
  readonly coalesceWindowMs?: number;
  readonly readScopes?: readonly string[];
  readonly writeScopes?: readonly string[];
  readonly context?: Readonly<Record<string, ContextValue | undefined>>;
  readonly verifyBeforeRun?: () => { readonly code: DispatchErrorCode; readonly message: string; readonly snapshot?: unknown } | null;
  readonly prepare?: () => Promise<void> | void;
}

export type DispatchLifecycleEvent =
  | { readonly phase: 'before'; readonly commandId: string; readonly door: DoorClass; readonly source: CommandSource; readonly actorLabel: string; readonly paneId: string | null; readonly clientOpId: string; readonly batchId?: string }
  | { readonly phase: 'confirm'; readonly commandId: string; readonly intent: ConfirmIntent; readonly clientOpId: string }
  | { readonly phase: 'after'; readonly commandId: string; readonly door: DoorClass; readonly source: CommandSource; readonly actorLabel: string; readonly paneId: string | null; readonly clientOpId: string; readonly batchId?: string; readonly result: DispatchResult; readonly undoToast: boolean };

export interface DispatcherOptions {
  readonly undoStack?: UndoStack;
  readonly confirmSeal?: ConfirmSeal;
  readonly confirmTimeoutMs?: number;
  readonly evaluateWhen?: (expr: WhenExpr, target: Element | null) => boolean;
  readonly isOffline?: () => boolean;
  readonly now?: () => number;
  readonly humanActiveWindowMs?: number;
}

export interface Dispatcher {
  readonly undoStack: UndoStack;
  registerCommand<TArgs = Record<string, unknown>, TResult = unknown>(scope: Element | null, spec: CommandSpec<TArgs, TResult>, signal: AbortSignal): void;
  resolveCommand(id: string, target?: Element | null): { readonly spec: CommandSpec; readonly scope: Element | null } | null;
  listCommands(target?: Element | null): readonly CommandSpec[];
  getDoor(id: string, target?: Element | null): DoorClass | undefined;
  dispatch<T = unknown>(id: string, args?: unknown, opts?: DispatchOptions): Promise<DispatchResult<T>>;
  onDispatch(listener: (ev: DispatchLifecycleEvent) => void, signal: AbortSignal): void;
  noteHumanInput(paneId?: string | null): void;
  setHumanLock(kind: 'pointer' | 'composition', active: boolean, paneId?: string | null): void;
  isHumanActive(paneId?: string | null, focusChange?: boolean): boolean;
  observeHumanActivity(root: EventTarget, signal: AbortSignal): void;
  isAgentDriving(): boolean;
  stopAgentDriving(): number;
}

export const HUMAN_ACTIVE_WINDOW_MS = 3_000;
export const MAX_SCHEMA_DEPTH = 5;
const BAD = new Set(['__proto__', 'constructor', 'prototype']);
const RES = new Set(['value', 'undo', 'redo', 'expectedVersion', 'undoToast', 'outcome']);
const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const isPlain = (v: unknown): v is Record<string, unknown> => {
  if (!isRec(v)) return false;
  const p = Object.getPrototypeOf(v);
  return p === Object.prototype || p === null;
};

let [lastMs, seq] = [0, 0];
export function mintClientOpId(ms = Date.now()): string {
  const b = new Uint8Array(16);
  globalThis.crypto.getRandomValues(b);
  let t = Math.max(lastMs, Math.trunc(ms));
  if (t === lastMs) { seq = (seq + 1) & 0xfff; if (!seq) t = ++lastMs; }
  else { lastMs = t; seq = ((b[6]! << 8) | b[7]!) & 0xfff; }
  for (let i = 5, x = t; i >= 0; i--, x = Math.floor(x / 256)) b[i] = x & 255;
  b[6] = 0x70 | (seq >> 8); b[7] = seq & 255; b[8] = 0x80 | (b[8]! & 0x3f);
  const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

const badKey = (v: unknown, d = 0): string | null => {
  if (typeof v !== 'object' || !v) return null;
  if (d > 16) return 'Args depth > 16';
  if (Array.isArray(v)) { for (const x of v) { const e = badKey(x, d + 1); if (e) return e; } return null; }
  for (const k of Object.keys(v)) { if (BAD.has(k)) return `Forbidden key ${k}`; const e = badKey((v as Record<string, unknown>)[k], d + 1); if (e) return e; }
  return null;
};

export function validateJsonSchema(s: JsonSchema, v: unknown, path = '$', d = 0): string | null {
  if (d > MAX_SCHEMA_DEPTH) return `${path}: depth > ${MAX_SCHEMA_DEPTH}`;
  const t = s.type;
  if (t && !(t === 'null' ? v === null : t === 'array' ? Array.isArray(v) : t === 'object' ? isRec(v)
      : t === 'integer' ? typeof v === 'number' && Number.isInteger(v)
      : t === 'number' ? typeof v === 'number' && Number.isFinite(v) : typeof v === t)) return `${path}: expected ${t}`;
  if (s.enum && !s.enum.includes(v as string | number | boolean)) return `${path}: invalid enum`;
  if (typeof v === 'string' && s.maxLength !== undefined && v.length > s.maxLength) return `${path}: too long`;
  if (typeof v === 'number' && (!Number.isFinite(v) || (s.minimum !== undefined && v < s.minimum) || (s.maximum !== undefined && v > s.maximum))) return `${path}: out of range`;
  if (Array.isArray(v)) {
    if (s.maxItems !== undefined && v.length > s.maxItems) return `${path}: too many items`;
    if (s.items) for (let i = 0; i < v.length; i++) { const e = validateJsonSchema(s.items, v[i], `${path}[${i}]`, d + 1); if (e) return e; }
  } else if (isRec(v)) {
    for (const r of s.required ?? []) if (!Object.hasOwn(v, r)) return `${path}.${r}: required`;
    for (const k of Object.keys(v)) {
      if (BAD.has(k)) return `${path}.${k}: forbidden`;
      const ps = s.properties && Object.hasOwn(s.properties, k) ? s.properties[k] : undefined;
      if (ps) { const e = validateJsonSchema(ps, v[k], `${path}.${k}`, d + 1); if (e) return e; }
      else if (s.additionalProperties === false) return `${path}.${k}: unexpected`;
    }
  }
  return null;
}

export const isFocusChanging = (s: CommandSpec): boolean =>
  /^(layout\.(switch_view|focus)|omnibox\.focus)$/.test(s.id) || s.capabilities.some((c) => c === 'ui.navigate' || c === 'ui.layout');

interface Reg { spec: CommandSpec; when: CompiledWhen; }

export function createDispatcher(opts: DispatcherOptions = {}): Dispatcher {
  const [undoStack, now, winMs] = [opts.undoStack ?? defaultUndoStack, opts.now ?? Date.now, opts.humanActiveWindowMs ?? HUMAN_ACTIVE_WINDOW_MS];
  const offline = opts.isOffline ?? (() => typeof navigator !== 'undefined' && navigator.onLine === false);
  const gmap = new Map<string, Reg[]>();
  const smap = new WeakMap<Element, Map<string, Reg[]>>();
  const subs = new Set<(e: DispatchLifecycleEvent) => void>();
  const agents = new Set<AbortController>();
  const typed = new Map<string, number>();
  const locks = { pointer: new Set<string>(), composition: new Set<string>() };
  let lastAny = -1e9;

  const emit = (e: DispatchLifecycleEvent): void => { for (const f of [...subs]) f(e); };
  const find = (id: string, t?: Element | null): { reg: Reg; scope: Element | null } | null => {
    for (const el of getResponderChain(t ?? null)) { const a = smap.get(el)?.get(id); if (a?.length) return { reg: a[a.length - 1]!, scope: el }; }
    const g = gmap.get(id);
    return g?.length ? { reg: g[g.length - 1]!, scope: null } : null;
  };
  const noteHumanInput = (p?: string | null): void => { typed.set(p || '*', (lastAny = now())); };
  const setHumanLock = (k: 'pointer' | 'composition', on: boolean, p?: string | null): void => {
    if (on) { locks[k].add(p || '*'); noteHumanInput(p); } else locks[k].delete(p || '*');
  };
  const isHumanActive = (p?: string | null, fc = false): boolean => {
    if ([locks.pointer, locks.composition].some((s) => s.size > 0 && (fc || !p || s.has('*') || s.has(p)))) return true;
    return now() - (fc || !p ? lastAny : Math.max(typed.get(p) ?? -1e9, typed.get('*') ?? -1e9)) < winMs;
  };

  return {
    undoStack,
    registerCommand(scope, raw, signal) {
      const spec = raw as CommandSpec;
      if (!/^[a-z][a-z0-9_-]*(\.[a-z][a-z0-9_-]*)+$/.test(spec.id)) throw new TypeError(`Bad id '${spec.id}'`);
      if (spec.description.length > 200 || /[\x00-\x1f\x7f]/.test(spec.description)) throw new TypeError(`Bad description '${spec.id}'`);
      if (spec.door === 'one-way' && typeof spec.confirm !== 'function') throw new TypeError(`one-way '${spec.id}' needs confirm`);
      const reg: Reg = { spec, when: compileWhen(spec.when) };
      if (signal.aborted) return;
      const m = scope ? (smap.get(scope) ?? (smap.set(scope, new Map()), smap.get(scope)!)) : gmap;
      const a = m.get(spec.id) ?? []; a.push(reg); m.set(spec.id, a);
      signal.addEventListener('abort', () => { const i = a.indexOf(reg); if (i >= 0) a.splice(i, 1); }, { once: true });
    },
    resolveCommand: (id, t) => { const h = find(id, t); return h ? { spec: h.reg.spec, scope: h.scope } : null; },
    listCommands(t) {
      const out = new Map<string, CommandSpec>();
      for (const el of getResponderChain(t ?? null)) for (const [id, a] of smap.get(el) ?? []) if (a.length && !out.has(id)) out.set(id, a[a.length - 1]!.spec);
      for (const [id, a] of gmap) if (a.length && !out.has(id)) out.set(id, a[a.length - 1]!.spec);
      return [...out.values()];
    },
    getDoor: (id, t) => find(id, t)?.reg.spec.door,
    async dispatch<T = unknown>(commandId: string, rawArgs?: unknown, o: DispatchOptions = {}): Promise<DispatchResult<T>> {
      const clientOpId = mintClientOpId(now());
      const fail = (code: DispatchErrorCode, message: string, snapshot?: unknown): DispatchResult<T> =>
        ({ ok: false, code, message, clientOpId, ...(snapshot !== undefined ? { snapshot } : {}) });
      if (o.signal?.aborted) return fail('E_ABORTED', commandId);
      const source: CommandSource = o.source ?? 'pointer';
      const actorLabel = (o.actorLabel ?? source).trim() || source;
      const target = o.target !== undefined ? o.target : (typeof document !== 'undefined' ? document.activeElement : null);
      const hit = find(commandId, target);
      if (!hit) return fail('E_NOT_FOUND', commandId);
      const { reg: { spec, when }, scope } = hit;
      const paneId = o.paneId !== undefined ? o.paneId : resolvePaneId(target ?? scope);
      const args = rawArgs === undefined ? {} : rawArgs;
      const bad = badKey(args) ?? (spec.argsSchema ? validateJsonSchema(spec.argsSchema, args) : null);
      if (bad) return fail('E_INVALID_ARGS', bad);
      if (spec.when) {
        const ok = o.context ? when.eval((k) => o.context![k]) : opts.evaluateWhen ? opts.evaluateWhen(spec.when, target)
          : when.eval((k) => (k === 'focus.editable' ? isEditableElement(target) : k === 'sync.offline' ? offline() : k === 'agent.driving' ? agents.size > 0 : undefined));
        if (!ok) return fail('E_DISABLED_WHEN', spec.when);
      }
      const human = source === 'pointer' || source === 'keyboard' || source === 'omnibox';
      const manifest = clampTaintedManifest(o.manifest ?? (human ? FIRST_PARTY_MANIFEST : { capabilities: [] }));
      if (manifest.tainted && (spec.door !== 'read' || spec.capabilities.some((c) => !isReadOnlyCapability(c)) || o.writeScopes?.length)) {
        return fail('E_TAINT_BLOCKED', commandId);
      }
      if (spec.capabilities.some((c) => !can(c, manifest)) || o.readScopes?.some((r) => !canRead(r, manifest)) || o.writeScopes?.some((w) => !canWrite(w, manifest))) {
        return fail('E_CAP_DENIED', commandId);
      }
      const agent = isAgentSource(source);
      if (agent && spec.expose?.webmcp === 'never') return fail('E_CAP_DENIED', commandId);
      if (agent && spec.door !== 'read' && isHumanActive(paneId, isFocusChanging(spec))) return fail('E_HUMAN_ACTIVE', commandId);

      const ac = new AbortController();
      const relay = (): void => ac.abort(o.signal?.reason);
      o.signal?.addEventListener('abort', relay, { once: true });
      if (agent) agents.add(ac);
      const base = { commandId, door: spec.door, source, actorLabel, paneId, clientOpId, ...(o.batchId ? { batchId: o.batchId } : {}) };
      let undoToast = false;
      const done = (result: DispatchResult<T>): DispatchResult<T> => (emit({ phase: 'after', ...base, result, undoToast }), result);
      try {
        emit({ phase: 'before', ...base });
        const ctx: CommandContext = { target, scope, paneId, source, actorLabel, manifest, signal: ac.signal, clientOpId, ...(o.batchId ? { batchId: o.batchId } : {}), ...(o.prepare ? { prepare: o.prepare } : {}) };
        if (spec.door === 'one-way') {
          if (offline()) return done(fail('E_OFFLINE_ONE_WAY', commandId));
          const c = spec.confirm!(args as Record<string, unknown>, ctx);
          const intent: ConfirmIntent = Object.freeze({
            commandId, title: c.title, summary: c.summary, ...(c.target !== undefined ? { target: c.target } : {}),
            actionLabel: (c.actionLabel ?? 'Confirm').slice(0, 24), tone: c.tone ?? 'warn', capabilities: spec.capabilities,
            ...(c.details ? { details: c.details } : {}), caller: Object.freeze({ source, actorLabel, paneId, tainted: Boolean(manifest.tainted) }),
          });
          emit({ phase: 'confirm', commandId, intent, clientOpId });
          try {
            const ok = await (opts.confirmSeal ? opts.confirmSeal.request(intent, ac.signal, opts.confirmTimeoutMs) : requestConfirm(intent, ac.signal, opts.confirmTimeoutMs));
            if (!ok) return done(fail(ac.signal.aborted ? 'E_ABORTED' : 'E_CANCELLED', commandId));
          } catch (e) {
            if (e instanceof DoorError && e.code === 'E_CONFIRM_TIMEOUT') return done(fail('E_CONFIRM_TIMEOUT', e.message));
            throw e;
          }
        }
        if (ac.signal.aborted) return done(fail('E_ABORTED', commandId));
        const stale = o.verifyBeforeRun?.();
        if (stale) return done(fail(stale.code, stale.message, stale.snapshot));
        const out = await spec.run(args as Record<string, unknown>, ctx);
        if (ac.signal.aborted) return done(fail('E_ABORTED', commandId));
        const res: CommandResult<T> = isPlain(out) && Object.hasOwn(out, 'value') && Object.keys(out).every((k) => RES.has(k)) ? (out as unknown as CommandResult<T>) : { value: out as T };
        const outcome = res.outcome ?? 'applied';
        if (outcome === 'unknown') return done(fail('E_OUTCOME_UNKNOWN', commandId));
        if (spec.door === 'two-way' && res.undo) {
          undoToast = Boolean(res.undoToast);
          undoStack.push({
            id: clientOpId, commandId, label: spec.title, timestamp: now(), source, undo: res.undo,
            ...(o.batchId ? { batchId: o.batchId } : {}), ...(res.redo ? { redo: res.redo } : {}),
            ...(res.expectedVersion ? { expectedVersion: res.expectedVersion } : {}),
          }, {
            ...(paneId ? { scopeId: paneId } : {}), ...(o.coalesceKey ? { coalesceKey: o.coalesceKey } : {}),
            ...(o.coalesceWindowMs !== undefined ? { coalesceWindowMs: o.coalesceWindowMs } : {}),
          });
        }
        return done({ ok: true, value: res.value, clientOpId, outcome });
      } catch (e) {
        return done(fail(ac.signal.aborted ? 'E_ABORTED' : isRec(e) && e['code'] === 'E_OFFLINE_ONE_WAY' ? 'E_OFFLINE_ONE_WAY' : 'E_HANDLER_FAILED', e instanceof Error ? e.message : String(e)));
      } finally {
        agents.delete(ac);
        o.signal?.removeEventListener('abort', relay);
      }
    },
    onDispatch(fn, signal) { if (!signal.aborted) { subs.add(fn); signal.addEventListener('abort', () => { subs.delete(fn); }, { once: true }); } },
    noteHumanInput, setHumanLock, isHumanActive,
    observeHumanActivity(root, signal) {
      if (signal.aborted) return;
      const pid = (e: Event): string | null => resolvePaneId(e.target as Element | null);
      const dropPtr = (e: Event): void => { if (locks.pointer.size) { noteHumanInput(pid(e)); locks.pointer.clear(); } };
      const dropAll = (): void => { locks.pointer.clear(); locks.composition.clear(); };
      const win = (root as Document).defaultView ?? (root as Node).ownerDocument?.defaultView ?? null;
      const evs: [string, (e: Event) => void][] = [
        ['keydown', (e) => { if (isEditableElement(e.target as Element | null)) noteHumanInput(pid(e)); }],
        ['input', (e) => noteHumanInput(pid(e))],
        ['pointerdown', (e) => setHumanLock('pointer', true, pid(e))],
        ['pointerup', dropPtr], ['pointercancel', dropPtr], ['lostpointercapture', dropPtr],
        ['compositionstart', (e) => setHumanLock('composition', true, pid(e))],
        ['compositionend', (e) => setHumanLock('composition', false, pid(e))],
        ['focusout', (e) => { if (locks.composition.size) setHumanLock('composition', false, pid(e)); }],
        ['blur', (e) => { if (e.target === root || e.target === win) dropAll(); }],
        ['visibilitychange', dropAll],
      ];
      for (const [t, f] of evs) root.addEventListener(t, f, true);
      win?.addEventListener('blur', dropAll);
      signal.addEventListener('abort', () => {
        for (const [t, f] of evs) root.removeEventListener(t, f, true);
        win?.removeEventListener('blur', dropAll);
        dropAll();
      }, { once: true });
    },
    isAgentDriving: () => agents.size > 0,
    stopAgentDriving() { const n = agents.size; for (const a of [...agents]) a.abort(); agents.clear(); return n; },
  };
}

export const defaultDispatcher: Dispatcher = createDispatcher();
setDefaultCommandSink((s, c, sig) => defaultDispatcher.registerCommand(s, c as CommandSpec, sig), {
  defaultDispatcher, mintClientOpId, clampTaintedManifest, isAgentSource,
});
export const registerCommand: Dispatcher['registerCommand'] = (s, c, sig) => defaultDispatcher.registerCommand(s, c, sig);
export const dispatch: Dispatcher['dispatch'] = (id, a, o) => defaultDispatcher.dispatch(id, a, o);
export const stopAgentDriving = (): number => defaultDispatcher.stopAgentDriving();
