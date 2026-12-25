// Capability-checked contribution host, UiDocument/UiPatch & depth-3 BindingExpr (ui/SPEC.md §6.1).

import { type CommandSpec, type DispatchResult, type Dispatcher, type JsonSchema, defaultDispatcher, validateJsonSchema } from './dispatch';
import { type Capability, type CapabilityManifest, type ConfirmIntent, type DoorClass, FIRST_PARTY_MANIFEST, can, canRead, canWrite, clampTaintedManifest, isReadOnlyCapability, projectPluginSync } from './doors';
import { type DrivableHandle, type DrivableRegistry, type DrivableSpec, type JsonObject, type JsonValue, defaultDrivableRegistry } from './drivable';
import { type FormatKind, formatValue, isSafeUrl } from './format';
import type { KeyBinding, KeyConflict, KeyEngine, ReadonlySignal } from './key';
import { ID_RE, dict, hasProtoKey, isPlainObject, isProtoKey, isValidDocId, isValidNodeId, own, validateKeys } from './layout';
import type { ToolSource, WebMcpRegistry } from './webmcp/registry';

export const createPluginSyncSignal = <S extends object>(raw: ReadonlySignal<S>): ReadonlySignal<PluginSyncStatus> => projectPluginSync<PluginSyncStatus>(raw);
export { ID_RE, dict, hasProtoKey, isPlainObject, isProtoKey, isValidDocId, isValidNodeId, own, validateKeys };
export type { DoorClass, FormatKind, JsonObject, JsonValue, ReadonlySignal };
export type JsonPrimitive = string | number | boolean | null;
export type BindingScope = 'query' | 'node' | 'item' | 'form' | 'param' | 'local' | 'args' | 'event' | 'sync';
export interface Signal<T> extends ReadonlySignal<T> { value: T; }
export type MountMode = 'inline' | 'widget' | 'layout';
export type MountErrorCode = 'E_INVALID_DOC' | 'E_PROTO_KEY' | 'E_UNKNOWN_KEY' | 'E_SIZE_LIMIT' | 'E_MAX_NODES' | 'E_MAX_DEPTH' | 'E_MAX_QUERIES' | 'E_DISALLOWED_TAG' | 'E_UNSAFE_URL' | 'E_INVALID_BINDING' | 'E_CYCLE' | 'E_DUPLICATE_ID' | 'E_DANGLING_CHILD' | 'E_CAPABILITY_DENIED' | 'E_TAINT_BLOCKED' | 'E_OFFLINE_ONE_WAY' | 'E_UNKNOWN_SLOT' | 'E_MOUNT_FAILED';
export class MountError extends Error { readonly code: MountErrorCode; constructor(code: MountErrorCode, m: string = code) { super(m); this.code = code; } }
export interface SyncStatus { readonly storeId: string; readonly phase: 'hydrating' | 'connecting' | 'live' | 'reconnecting' | 'offline' | 'paused_auth' | 'error'; readonly lastSeq: number; readonly pendingCount: number; readonly conflictCount: number; readonly unknownCount: number; readonly authRequired?: boolean; readonly lastSyncedAt?: number | null; readonly failedCount?: number; readonly visiblePendingCount?: number; readonly storageDegraded?: boolean; readonly storeEpoch?: number; }
export interface PluginSyncStatus extends Omit<SyncStatus, 'lastSeq'> { readonly storeEpoch?: number; readonly lastSeq?: undefined; }
export interface ChromeSummarySnapshot { readonly seq: number; readonly storeId: string; readonly waitingCount: number; readonly waitingForMeCount: number; readonly openApprovals: number; readonly activeTasks: number; readonly tasks: JsonObject | null; readonly extras?: JsonObject | null; }
export type SqlScalar = string | number | boolean | null;
export interface NodeQuerySpec { readonly kind: 'nodes'; readonly owner?: string; readonly tags?: readonly string[]; readonly anyTags?: readonly string[]; readonly excludeTags?: readonly string[]; readonly orderBy?: { readonly field: 'updated_at' | 'id' | `body.${string}`; readonly dir: 'asc' | 'desc' }; readonly limit?: number; readonly cursor?: string; }
export type TableFilter = { readonly op: 'eq' | 'ne' | 'lt' | 'lte' | 'gt' | 'gte' | 'like'; readonly col: string; readonly val: SqlScalar } | { readonly op: 'in'; readonly col: string; readonly vals: readonly SqlScalar[] } | { readonly op: 'is_null' | 'is_not_null'; readonly col: string };
export interface TableQuerySpec { readonly kind: 'table'; readonly table: string; readonly filters?: readonly TableFilter[]; readonly orderBy?: readonly { readonly col: string; readonly dir: 'asc' | 'desc' }[]; readonly limit?: number; readonly cursor?: string; }
export type QuerySpec = NodeQuerySpec | TableQuerySpec;
export type QueryCompleteness = 'loading' | 'partial-cache' | 'stale-offline' | 'complete';
export interface QueryResult<T = JsonObject> { readonly items: readonly T[]; readonly completeness: QueryCompleteness; readonly totalKnown?: number; readonly totalExact?: number | null; readonly hasMore?: boolean; readonly asOfSeq?: number; readonly nextCursor?: string | null; readonly loadMore?: () => Promise<void>; }
export type CommitOp = Readonly<Record<string, JsonValue>>;
export interface MutateTx { readonly clientOpId: string; readonly door: 'two-way' | 'one-way'; readonly ops: readonly CommitOp[]; readonly storeId?: string; }
export interface EdgeItem { readonly src: string; readonly dst: string; readonly kind: string; readonly created_at: number; }
export interface OutboxItem { readonly clientOpId: string; readonly status: string; readonly ops: readonly CommitOp[]; }
export interface UiState { readonly sync?: ReadonlySignal<SyncStatus | PluginSyncStatus>; readonly outbox?: ReadonlySignal<readonly OutboxItem[]>; node?(id: string, o?: { readonly signal?: AbortSignal }): ReadonlySignal<JsonObject | undefined>; row?(table: string, pk: string, o?: { readonly signal?: AbortSignal }): ReadonlySignal<JsonObject | undefined>; edges?(nodeId: string, dir?: 'out' | 'in', kind?: string): ReadonlySignal<readonly EdgeItem[]>; query?(spec: NodeQuerySpec, o?: { readonly signal?: AbortSignal }): ReadonlySignal<QueryResult>; queryTable?(spec: TableQuerySpec, o?: { readonly signal?: AbortSignal }): ReadonlySignal<QueryResult>; mutate(tx: MutateTx): Promise<unknown>; enqueue?(tx: MutateTx): Promise<unknown>; dismissOp?(clientOpId: string): void; local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T): Signal<T>; }
export interface PluginUiState extends Omit<UiState, 'sync'> { readonly sync?: ReadonlySignal<PluginSyncStatus>; }

export type BindingFn = 'eq' | 'ne' | 'gt' | 'gte' | 'lt' | 'lte' | 'in' | 'and' | 'or' | 'not' | 'if' | 'coalesce' | 'count' | 'get';
export type BindingExpr =
  | { readonly $ref: `${BindingScope}.${string}`; readonly fallback?: JsonValue; readonly format?: FormatKind; readonly unit?: string; readonly tz?: string }
  | { readonly $fn: BindingFn; readonly args: readonly (JsonValue | BindingExpr)[] };
export interface TwoWayBinding { readonly scope: 'form' | 'param' | 'local'; readonly key: string; readonly default?: JsonValue; readonly debounceMs?: number; }
export type ActionBinding = { readonly command: string; readonly args?: Readonly<Record<string, JsonValue | BindingExpr>>; readonly open?: never } | { readonly open: Readonly<Record<string, JsonValue | BindingExpr>>; readonly command?: never; readonly args?: never };
export interface UiNode { readonly id: string; readonly tag: `imp-${string}`; readonly slot?: string; readonly props?: Readonly<Record<string, JsonValue | BindingExpr>>; readonly bind?: TwoWayBinding; readonly on?: Readonly<Record<`imp-${string}`, ActionBinding>>; readonly when?: BindingExpr; readonly skeleton?: boolean; readonly each?: { readonly source: BindingExpr; readonly key?: string; readonly template: UiNode }; readonly children?: readonly UiNode[]; readonly childIds?: readonly string[]; }
export type DeclarativeCommandOp = CommitOp | { readonly call: { readonly method: string; readonly args?: Readonly<Record<string, JsonValue | BindingExpr>> } };
export interface DeclarativeCommand { readonly id: string; readonly title: string; readonly description: string; readonly door: 'read' | 'two-way' | 'one-way'; readonly capabilities: readonly Capability[]; readonly argsSchema?: JsonSchema; readonly op: DeclarativeCommandOp; readonly confirm?: Pick<ConfirmIntent, 'title' | 'summary'> & Partial<Pick<ConfirmIntent, 'target' | 'actionLabel' | 'tone'>>; }
export interface UiDocument { readonly schemaVersion: 1; readonly id: string; readonly title?: string; readonly capabilities?: CapabilityManifest; readonly queries?: Readonly<Record<string, QuerySpec>>; readonly form?: Readonly<Record<string, { readonly default: JsonValue; readonly schema?: JsonSchema }>>; readonly params?: Readonly<Record<string, { readonly default: string; readonly url?: boolean }>>; readonly commands?: readonly DeclarativeCommand[]; readonly root: UiNode | string; readonly nodes?: readonly UiNode[]; }
export type UiPatch =
  | { readonly op: 'doc.init'; readonly id: string; readonly title?: string; readonly rootId: string; readonly capabilities?: CapabilityManifest }
  | { readonly op: 'query.set'; readonly name: string; readonly spec: QuerySpec } | { readonly op: 'form.set'; readonly key: string; readonly value: JsonValue }
  | { readonly op: 'command.upsert'; readonly command: DeclarativeCommand } | { readonly op: 'node.upsert'; readonly node: UiNode }
  | { readonly op: 'node.props'; readonly id: string; readonly props: Readonly<Record<string, JsonValue | BindingExpr | null>> }
  | { readonly op: 'node.children'; readonly id: string; readonly childIds: readonly string[] } | { readonly op: 'node.remove'; readonly id: string }
  | { readonly op: 'doc.commit' } | { readonly op: 'doc.error'; readonly code: string; readonly message: string; readonly nodeId?: string };
export interface VerifyDiagnostic { readonly code: MountErrorCode; readonly message: string; readonly nodeId?: string; }
export interface CallActionRequest { readonly clientOpId: string; readonly commandId: string; readonly method: string; readonly args: JsonObject; readonly door: DoorClass; readonly signal?: AbortSignal; }
export interface MountDocumentContext { readonly state: UiState; readonly manifest: CapabilityManifest; readonly scopeId: string; readonly mode: MountMode; readonly signal: AbortSignal; readonly dispatcher?: Dispatcher; readonly webmcp?: WebMcpRegistry; readonly allowedTags?: ReadonlySet<string>; readonly callAction?: (req: CallActionRequest) => unknown | Promise<unknown>; readonly open?: (intent: JsonObject) => unknown | Promise<unknown>; }
export type MountDocumentResult = { readonly ok: true; readonly root: HTMLElement; applyPatch(p: UiPatch | readonly UiPatch[]): readonly VerifyDiagnostic[]; snapshot(): UiDocument } | { readonly ok: false; readonly diagnostics: readonly VerifyDiagnostic[] };
export interface ContributionContext {
  readonly id: string; readonly manifest: CapabilityManifest; readonly signal: AbortSignal; readonly state?: PluginUiState;
  registerCommand<A = Record<string, unknown>, R = unknown>(spec: CommandSpec<A, R>, o?: { readonly scope?: Element | null; readonly source?: ToolSource; readonly priority?: number }): void;
  registerKeybinding(binding: KeyBinding): readonly KeyConflict[];
  attachDrivable<S extends JsonObject = JsonObject>(el: HTMLElement, spec: DrivableSpec<S>, o?: { readonly source?: ToolSource }): DrivableHandle;
  mountSlot(slot: string, el: HTMLElement): () => void;
  dispatch<R = unknown>(command: string, args?: Record<string, unknown>, target?: Element | null): Promise<DispatchResult<R>>;
}
export interface ContributionSpec { readonly id: string; readonly trust?: 'first-party' | 'sandboxed'; readonly manifest: CapabilityManifest; readonly requiredCapabilities?: readonly Capability[]; readonly mount: (ctx: ContributionContext) => void | (() => void) | Promise<void | (() => void)>; }
export interface ContributionHost { readonly signal: AbortSignal; readonly hostManifest?: CapabilityManifest; readonly allowFirstParty?: boolean; readonly tainted?: boolean; readonly dispatcher?: Dispatcher; readonly keys?: KeyEngine; readonly drivables?: DrivableRegistry; readonly webmcp?: WebMcpRegistry; readonly slots?: Readonly<Record<string, HTMLElement>>; readonly state?: UiState; readonly onError?: (err: unknown, contributionId: string) => void; }
export interface MountedContribution { readonly id: string; readonly manifest: CapabilityManifest; isActive(): boolean; isTainted(): boolean; setTainted(tainted: boolean): void; unmount(): void; }

export const utf8 = new TextEncoder();
export const unref = (t: ReturnType<typeof setTimeout>): void => { (t as unknown as { unref?: () => void }).unref?.(); };
const CAP_RE = /^(?:ui\.(?:read|navigate|select|layout|clipboard)|(?:state\.(?:read|write)|plugin\.action)(?::(?:[a-zA-Z0-9._-]+(?::[a-zA-Z0-9._-]+)*(?::\*)?|\*))?|agent\.spawn|shell)$/;
const URL_RE = /(?:^|[A-Z_-])(?:href|src|url|action|formaction|poster)$/i;
const MODES: Record<MountMode, readonly [number, number, number, number, RegExp]> = {
  inline: [32_768, 64, 8, 4, /^imp-(?:shell|pane|split|grid|frame|confirm-gate)$/],
  widget: [98_304, 256, 12, 12, /^imp-(?:shell|pane|frame|confirm-gate)$/],
  layout: [262_144, 1024, 16, 24, /^imp-(?:frame|confirm-gate)$/],
};

export const isValidCapability = (c: unknown): c is Capability => typeof c === 'string' && !isProtoKey(c) && CAP_RE.test(c);
const isScopes = (v: unknown): v is readonly string[] => Array.isArray(v) && v.every((s) => typeof s === 'string' && s.length > 0 && !isProtoKey(s));
const MANIFEST_KEYS = new Set(['capabilities', 'reads', 'writes', 'tainted']);
export const isValidManifest = (v: unknown): v is CapabilityManifest =>
  isPlainObject(v) && !validateKeys(v, MANIFEST_KEYS) && Array.isArray(v['capabilities']) && v['capabilities'].every((c) => typeof c === 'string' && !isProtoKey(c)) &&
  (v['reads'] === undefined || isScopes(v['reads'])) && (v['writes'] === undefined || isScopes(v['writes'])) && (v['tainted'] === undefined || typeof v['tainted'] === 'boolean');
export const freezeManifest = (m: CapabilityManifest): CapabilityManifest => {
  const c = m.tainted ? clampTaintedManifest(m) : m;
  return Object.freeze<CapabilityManifest>({ capabilities: Object.freeze([...c.capabilities]), ...(c.reads !== undefined ? { reads: Object.freeze([...c.reads]) } : {}), ...(c.writes !== undefined ? { writes: Object.freeze([...c.writes]) } : {}), ...(c.tainted !== undefined ? { tainted: c.tainted } : {}) });
};
const matchScope = (p: string, s: string): boolean => p === '*' || p === s || (p.endsWith(':*') && s.startsWith(p.slice(0, -1)));
export const checkManifestCeiling = (ceil: CapabilityManifest, sub: CapabilityManifest): 'E_TAINT_BLOCKED' | 'E_CAPABILITY_DENIED' | null => {
  const e = checkCapabilities(ceil, sub.capabilities);
  if (e) return e;
  if (sub.reads ? sub.reads.some((s) => !ceil.reads?.some((p) => matchScope(p, s))) : sub.capabilities.includes('state.read') && !canRead('*', ceil)) return 'E_CAPABILITY_DENIED';
  if (sub.writes?.length && ceil.tainted) return 'E_TAINT_BLOCKED';
  if (sub.writes ? sub.writes.some((s) => !ceil.writes?.some((p) => matchScope(p, s))) : sub.capabilities.includes('state.write') && !canWrite('*', ceil)) return ceil.tainted ? 'E_TAINT_BLOCKED' : 'E_CAPABILITY_DENIED';
  return null;
};
const isPrim = (v: unknown): v is JsonPrimitive => v === null || typeof v === 'string' || typeof v === 'boolean' || (typeof v === 'number' && Number.isFinite(v));
const scrub = (v: unknown, d: number, plain?: 1): unknown => {
  if (isPrim(v)) return v;
  if (d > 16) return undefined;
  if (Array.isArray(v)) { const a = v.map((x) => scrub(x, d + 1, plain)); return a.includes(undefined) ? undefined : a; }
  if (!isPlainObject(v)) return undefined;
  const o = plain ? {} as Record<string, unknown> : dict();
  for (const k of Object.getOwnPropertyNames(v)) { if (isProtoKey(k) || (v[k] !== undefined && (o[k] = scrub(v[k], d + 1, plain)) === undefined)) return undefined; }
  return o;
};
export const sanitizeRecord = (v: unknown): Record<string, unknown> | null => v === undefined ? dict() : isPlainObject(v) ? (scrub(v, 0) as Record<string, unknown> | undefined) ?? null : null;

const opScopes = (op: unknown): readonly string[] => {
  if (!isPlainObject(op) || hasProtoKey(op, 12)) return ['*'];
  const ks = Object.getOwnPropertyNames(op);
  const [k, x] = ks.length === 1 ? [ks[0]!, op[ks[0]!]] : ['', null];
  if (!isPlainObject(x)) return ['*'];
  if (k === 'TablePut' || k === 'TablePatch' || k === 'TableDelete') return typeof x['table'] === 'string' && x['table'] && !isProtoKey(x['table']) ? [x['table']] : ['*'];
  if (k === 'PutNode' || k === 'AddTags' || k === 'RemoveTags') return isScopes(x['tags']) && x['tags'].length > 0 ? x['tags'] : ['*'];
  if (k === 'PutEdge' || k === 'DeleteEdge' || k === 'EmitEvent') return typeof x['kind'] === 'string' && x['kind'] && !isProtoKey(x['kind']) ? [x['kind']] : ['*'];
  return ['*'];
};
const nodeReadScopes = (s: NodeQuerySpec): readonly string[] => {
  if ((s.tags !== undefined && !isScopes(s.tags)) || (s.anyTags !== undefined && !isScopes(s.anyTags))) return ['*'];
  const out = [...(s.tags ?? []), ...(s.anyTags ?? [])];
  return out.length ? out : ['*'];
};
export const checkCapabilities = (m: CapabilityManifest, cs: readonly Capability[], d?: DoorClass): 'E_TAINT_BLOCKED' | 'E_CAPABILITY_DENIED' | null =>
  m.tainted && ((d && d !== 'read') || cs.some((c) => !isReadOnlyCapability(c))) ? 'E_TAINT_BLOCKED'
    : cs.every((c) => isValidCapability(c) && can(c, m)) ? null : 'E_CAPABILITY_DENIED';

const subSc = (hi?: readonly string[], lo?: readonly string[]): readonly string[] | undefined => {
  if (!hi || !lo) return undefined;
  if (lo.includes('*')) return [...hi];
  const out = new Set<string>();
  for (const s of lo) if (typeof s === 'string' && s.length > 0 && !isProtoKey(s)) {
    if (hi.some((p) => matchScope(p, s))) out.add(s);
    else if (s.endsWith(':*')) for (const p of hi) if (matchScope(s, p)) out.add(p);
  }
  return [...out];
};

export function intersectManifests(hi: CapabilityManifest, lo?: CapabilityManifest): CapabilityManifest {
  const t = Boolean(hi.tainted || lo?.tainted);
  if (!lo || (hi === FIRST_PARTY_MANIFEST && lo === FIRST_PARTY_MANIFEST)) return hi === FIRST_PARTY_MANIFEST && !t ? hi : freezeManifest(t ? { ...hi, tainted: true } : hi);
  const [reads, writes] = [subSc(hi.reads, lo.reads), subSc(hi.writes, lo.writes)];
  return freezeManifest({ capabilities: lo.capabilities.filter((c) => isValidCapability(c) && can(c, hi)), ...(reads !== undefined ? { reads } : {}), ...(writes !== undefined ? { writes } : {}), ...(t ? { tainted: true } : {}) });
}

export function guardState(raw: UiState, caps: () => CapabilityManifest, ns: string, die: (c: 'E_PROTO_KEY' | 'E_CAPABILITY_DENIED' | 'E_TAINT_BLOCKED') => never): PluginUiState {
  const rd = (ss: readonly string[]): void => { if ((ss.length ? ss : ['*']).some((s) => !s || isProtoKey(s) || !canRead(s, caps()))) die('E_CAPABILITY_DENIED'); };
  const wr = (ops: readonly CommitOp[]): boolean => ops.some((op) => opScopes(op).some((s) => !canWrite(s, caps())));
  const chk = (tx: MutateTx): MutateTx => {
    if (caps().tainted) die('E_TAINT_BLOCKED');
    const clean = sanitizeRecord(tx) as unknown as MutateTx | null;
    return !clean || !Array.isArray(clean.ops) || !clean.ops.length || wr(clean.ops) ? die('E_CAPABILITY_DENIED') : clean;
  };
  return Object.freeze<PluginUiState>({
    ...(raw.sync ? { sync: createPluginSyncSignal(raw.sync) } : {}),
    ...(raw.outbox ? { outbox: { get value() { rd(['*']); return raw.outbox!.value; }, peek: () => (rd(['*']), raw.outbox!.peek()) } } : {}),
    ...(raw.node ? { node: (id, o) => (rd(['*']), raw.node!(id, o)) } : {}),
    ...(raw.row ? { row: (t, pk, o) => (rd([typeof t === 'string' ? t : '']), raw.row!(t, pk, o)) } : {}),
    ...(raw.edges ? { edges: (id, d, k) => (rd(['*']), raw.edges!(id, d, k)) } : {}),
    ...(raw.query ? { query: (s, o) => { const q = sanitizeRecord(s) as NodeQuerySpec | null; if (!q || q.kind !== 'nodes') die('E_CAPABILITY_DENIED'); rd(nodeReadScopes(q)); return raw.query!(q, o); } } : {}),
    ...(raw.queryTable ? { queryTable: (s, o) => { const q = sanitizeRecord(s) as TableQuerySpec | null; if (!q || q.kind !== 'table' || typeof q.table !== 'string') die('E_CAPABILITY_DENIED'); rd([q.table]); return raw.queryTable!(q, o); } } : {}),
    mutate: async (tx) => raw.mutate(chk(tx)),
    ...(raw.enqueue ? { enqueue: async (tx) => raw.enqueue!(chk(tx)) } : {}),
    ...(raw.dismissOp ? { dismissOp(id) {
      if (caps().tainted) die('E_TAINT_BLOCKED');
      const e = raw.outbox?.peek().find((x) => x.clientOpId === id);
      if (e?.ops.length ? wr(e.ops) : !canWrite('*', caps())) die('E_CAPABILITY_DENIED');
      raw.dismissOp!(id);
    } } : {}),
    local<T extends JsonValue>(sc: 'transient' | 'persisted' | 'url', k: string, fb: T): Signal<T> {
      if (typeof k !== 'string' || isProtoKey(k)) die('E_PROTO_KEY');
      const s = raw.local(sc, `${ns}:${k}`, fb);
      return { get value() { return s.value; }, peek: () => s.peek(), set value(v: T) { if (sc !== 'transient' && caps().tainted) die('E_TAINT_BLOCKED'); s.value = v; } };
    },
  });
}

const isEx = (v: unknown): v is BindingExpr => isPlainObject(v) && (own(v, '$ref') || own(v, '$fn'));
const CALL_KEYS = new Set(['method', 'args']), CMD_ACT_KEYS = new Set(['command', 'args']), OPEN_ACT_KEYS = new Set(['open']);
const isMethod = (v: unknown): v is string => typeof v === 'string' && v.length <= 128 && /^[a-zA-Z][a-zA-Z0-9_-]*(?:\.[a-zA-Z][a-zA-Z0-9_-]*)+$/.test(v) && v.split('.').every((s) => !isProtoKey(s));
const hasAct = (m: CapabilityManifest, c: Capability): boolean => m === FIRST_PARTY_MANIFEST || m.capabilities.includes(c);
const dig = (r: unknown, ps: string[]): unknown => ps.reduce<unknown>((o, k) => Array.isArray(o) && /^\d+$/.test(k) ? o[+k] : isPlainObject(o) && own(o, k) && !isProtoKey(k) ? o[k] : undefined, r);
const putPath = (r: Record<string, unknown>, ps: string[], v: unknown): void => {
  let o = r;
  for (let i = 0; i < ps.length - 1; i++) { const k = ps[i]!; if (!isPlainObject(o[k])) o[k] = dict(); o = o[k] as Record<string, unknown>; }
  o[ps[ps.length - 1]!] = v;
};
const okP = (s: unknown, mx: number, rt?: 1): s is string => { const p = typeof s === 'string' ? s.split('.') : []; return p.length >= (rt ? 2 : 1) && p.length <= mx && (!rt || /^(?:query|node|item|form|param|local|args|event|sync)$/.test(p[0]!)) && p.every((x) => Boolean(x) && !isProtoKey(x)); };
const cmp = (f: (a: number, b: number) => boolean) => ([a, b]: unknown[]): boolean => typeof a === 'number' && typeof b === 'number' && f(a, b);
const FNS: Record<BindingFn, (a: unknown[]) => unknown> = {
  eq: ([a, b]) => a === b, ne: ([a, b]) => a !== b, gt: cmp((a, b) => a > b), gte: cmp((a, b) => a >= b),
  lt: cmp((a, b) => a < b), lte: cmp((a, b) => a <= b), in: ([a, b]) => Array.isArray(b) && b.includes(a),
  and: (a) => a.every(Boolean), or: (a) => a.some(Boolean), not: ([a]) => !a, if: ([c, t, f]) => c ? t : (f ?? null),
  coalesce: (a) => a.find((x) => x != null) ?? null, count: ([a]) => Array.isArray(a) ? a.length : 0,
  get: ([a, p]) => okP(p, 8) ? dig(a, p.split('.')) ?? null : null,
};
const PROP_KEY_RE = /^[a-zA-Z][a-zA-Z0-9_-]*$/;
const BLOCKED_PROP_RE = /^(?:on[a-z]+|innerhtml|outerhtml|srcdoc|srcset|style|sandbox|is|dataset|classlist|attributes|children|childnodes|part|shadowroot|ownerdocument|parentnode|parentelement|data-(?:pane-id|tainted|node-id|slot|skeleton|safe-work-rect|focus-layer))$/i;
const okEx = (v: unknown, d = 0): boolean => {
  if (!isEx(v)) return scrub(v, 8) !== undefined;
  const r = v as Record<string, unknown>;
  if (own(r, '$ref') && own(r, '$fn')) return false;
  if (own(r, '$ref')) return d <= 3 && okP(r['$ref'], 8, 1) && (r['fallback'] === undefined || scrub(r['fallback'], 8) !== undefined) && (r['format'] === undefined || typeof r['format'] === 'string') && (r['unit'] === undefined || typeof r['unit'] === 'string') && (r['tz'] === undefined || typeof r['tz'] === 'string');
  const fn = r['$fn'], args = r['args'];
  return d < 3 && typeof fn === 'string' && own(FNS, fn) && Array.isArray(args) && args.length <= 16 && args.every((x) => okEx(x, d + 1));
};
const okVal = (v: unknown, d = 0): boolean => isEx(v) ? okEx(v) : isPrim(v) || (d <= 8 && (Array.isArray(v) ? v.every((x) => okVal(x, d + 1)) : isPlainObject(v) && Object.getOwnPropertyNames(v).every((k) => !isProtoKey(k) && (v[k] === undefined || okVal(v[k], d + 1)))));
const okMap = (v: unknown): v is Record<string, unknown> => isPlainObject(v) && !isEx(v) && okVal(v);

export function evalBinding(e: BindingExpr, sc: Readonly<Record<string, unknown>>, d = 0): unknown {
  if (!isEx(e)) return null;
  const r = e as Record<string, unknown>;
  if (own(r, '$ref') && own(r, '$fn')) return null;
  if (own(r, '$fn')) {
    const fn = r['$fn'], args = r['args'];
    return d < 3 && typeof fn === 'string' && own(FNS, fn) && Array.isArray(args) ? FNS[fn as BindingFn](args.map((a) => isEx(a) ? evalBinding(a, sc, d + 1) : a)) : null;
  }
  const ref = e as Extract<BindingExpr, { readonly $ref: string }>;
  if (d > 3 || !okP(ref.$ref, 8, 1)) return null;
  const v = dig(sc, ref.$ref.split('.')) ?? ref.fallback ?? null;
  return typeof ref.format === 'string' ? formatValue(v, ref.format, { ...(typeof ref.unit === 'string' ? { unit: ref.unit } : {}), ...(typeof ref.tz === 'string' ? { tz: ref.tz } : {}) }) : v;
}
const ev = (v: unknown, s: Record<string, unknown>): unknown =>
  isEx(v) ? evalBinding(v, s) : Array.isArray(v) ? v.map((x) => ev(x, s)) : isPlainObject(v) ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, ev(x, s)])) : v;

export function mountDocument(box: HTMLElement, doc: UiDocument, ctx: MountDocumentContext): MountDocumentResult {
  const dg = (code: MountErrorCode, nodeId?: string): VerifyDiagnostic => ({ code, message: code, ...(nodeId ? { nodeId } : {}) });
  const [maxB, maxN, maxD, maxQ, deny] = MODES[ctx.mode];
  if (!isPlainObject(doc) || doc.schemaVersion !== 1 || !isValidDocId(doc.id) || (doc.title !== undefined && typeof doc.title !== 'string')) return { ok: false, diagnostics: [dg('E_INVALID_DOC')] };
  if (hasProtoKey(doc, 48)) return { ok: false, diagnostics: [dg('E_PROTO_KEY')] };
  if (doc.capabilities !== undefined && !isValidManifest(doc.capabilities)) return { ok: false, diagnostics: [dg('E_INVALID_DOC')] };
  if (utf8.encode(JSON.stringify(doc)).byteLength > maxB) return { ok: false, diagnostics: [dg('E_SIZE_LIMIT')] };
  const initRoot = typeof doc.root === 'string' ? doc.root : isPlainObject(doc.root) && typeof doc.root.id === 'string' ? doc.root.id : '';
  let [eff, did, ttl, rid] = [intersectManifests(ctx.manifest, doc.capabilities), doc.id, doc.title, initRoot];
  const [disp, ac, nodes, form, param, qm, qu, cmdAc] = [ctx.dispatcher ?? defaultDispatcher, new AbortController(), dict<UiNode>(), dict(), dict<string>(), dict<ReadonlySignal<QueryResult> | undefined>(), dict<() => void>(), dict<{ ac: AbortController; sp: CommandSpec }>()];
  const gState = guardState(ctx.state, () => eff, `doc:${ctx.scopeId}`, (c) => { throw new MountError(c, did); });
  ac.signal.addEventListener('abort', () => { Object.values(qu).forEach((u) => u()); Object.values(cmdAc).forEach((x) => x.ac.abort()); }, { once: true });
  const sc = (x?: Record<string, unknown>): Record<string, unknown> => ({ query: Object.fromEntries(Object.entries(qm).map(([k, s]) => [k, s?.value.items ?? []])), form, param, sync: gState.sync?.value ?? null, ...x });
  const reg = (sp: CommandSpec, s: AbortSignal): void => ctx.webmcp ? ctx.webmcp.registerCommand(sp, { scope: box, signal: s }) : disp.registerCommand(box, sp, s);
  let ready = false;
  const putQ = (k: string, q: QuerySpec): MountErrorCode | null => {
    if (typeof k !== 'string' || !k || !isPlainObject(q) || (q.kind !== 'nodes' && q.kind !== 'table')) return 'E_INVALID_DOC';
    if (isProtoKey(k)) return 'E_PROTO_KEY';
    if (q.kind === 'table' && (typeof q.table !== 'string' || !q.table || isProtoKey(q.table))) return typeof q.table === 'string' && isProtoKey(q.table) ? 'E_PROTO_KEY' : 'E_INVALID_DOC';
    const ss = q.kind === 'table' ? [q.table] : nodeReadScopes(q);
    if (!own(qm, k) && Object.keys(qm).length >= maxQ) return 'E_MAX_QUERIES';
    if (ss.some((s) => !canRead(s, eff))) return 'E_CAPABILITY_DENIED';
    qu[k]?.(); delete qu[k];
    const sg = (qm[k] = q.kind === 'table' ? ctx.state.queryTable?.({ ...q }, { signal: ac.signal }) : ctx.state.query?.({ ...q }, { signal: ac.signal }));
    const sub = (sg as { subscribe?: (fn: () => void) => () => void } | undefined)?.subscribe;
    if (typeof sub === 'function') qu[k] = sub.call(sg, () => { if (ready) draw(); });
    return null;
  };
  const putC = (c: DeclarativeCommand): MountErrorCode | null => {
    if (!isPlainObject(c) || typeof c.id !== 'string' || !c.id || typeof c.title !== 'string' || typeof c.description !== 'string' ||
        (c.door !== 'read' && c.door !== 'two-way' && c.door !== 'one-way') || !Array.isArray(c.capabilities) || !isPlainObject(c.op)) return 'E_INVALID_DOC';
    if (isProtoKey(c.id) || hasProtoKey(c.op, 48)) return 'E_PROTO_KEY';
    const [id, title, description, door, cc, op0, cfm, argsSchema] = [c.id, c.title, c.description, c.door, [...c.capabilities], sanitizeRecord(c.op), c.confirm !== undefined ? sanitizeRecord(c.confirm) as unknown as ConfirmIntent | null : undefined, c.argsSchema];
    if (!op0 || cfm === null) return 'E_INVALID_DOC';
    const call = own(c.op, 'call') ? op0['call'] : undefined;
    if (own(c.op, 'call') && (Object.getOwnPropertyNames(c.op).length !== 1 || !isPlainObject(call) || validateKeys(call, CALL_KEYS) || !isMethod(call['method']) || (call['args'] !== undefined && (!isPlainObject(call['args']) || isEx(call['args']))))) return 'E_INVALID_DOC';
    const [method, callArgs] = isPlainObject(call) ? [call['method'] as string, call['args'] ?? {}] : ['', undefined];
    if (callArgs !== undefined && !okMap(callArgs)) return 'E_INVALID_BINDING';
    const actCap: Capability | '' = method ? `plugin.action:${method}` : '';
    const cmdMf = (): CapabilityManifest => ({ capabilities: cc, ...(eff.writes !== undefined ? { writes: eff.writes } : {}), ...(eff.tainted ? { tainted: true } : {}) });
    const chkRun = (op: unknown, caller?: CapabilityManifest): MountErrorCode | null => actCap
      ? ((eff.tainted || caller?.tainted) ? 'E_TAINT_BLOCKED' : (!cc.includes(actCap) || !hasAct(ctx.manifest, actCap) || !hasAct(eff, actCap) || (caller !== undefined && !hasAct(caller, actCap))) ? 'E_CAPABILITY_DENIED' : null)
      : (eff.tainted || caller?.tainted ? 'E_TAINT_BLOCKED' : opScopes(op).some((s) => !canWrite(s, eff) || !canWrite(s, cmdMf()) || (caller !== undefined && !canWrite(s, caller))) ? 'E_CAPABILITY_DENIED' : null);
    const badCap = (k: Capability): boolean => !isValidCapability(k) || /^(?:ui\.(?:layout|clipboard)|agent\.spawn|shell)/.test(k) || (k.startsWith('plugin.action') && k !== actCap) || (door === 'read' && k !== actCap && !isReadOnlyCapability(k));
    const e = cc.some(badCap) ? 'E_CAPABILITY_DENIED' : checkCapabilities(eff, cc, door) ?? (actCap || door !== 'read' ? chkRun(op0) : null) ?? (actCap && typeof ctx.callAction !== 'function' ? 'E_MOUNT_FAILED' : null);
    if (e) return e;
    const chkOff = (): void => { if (actCap && door === 'one-way' && ctx.state.sync?.value?.phase === 'offline') throw new MountError('E_OFFLINE_ONE_WAY'); };
    const regCaps = !actCap && door !== 'read' ? [...new Set([...cc, ...opScopes(op0).filter((s) => s !== '*' && isValidCapability(`state.write:${s}`)).map((s): Capability => `state.write:${s}`)])] : cc;
    const sp: CommandSpec = {
      id, title, description, door, capabilities: regCaps, ...(argsSchema ? { argsSchema } : {}),
      ...(door === 'one-way' ? { confirm: (_a, r) => { const ce = actCap ? chkRun(op0, r.manifest) : null; if (ce) throw new MountError(ce); chkOff(); return cfm ?? { title, summary: description }; } } : {}),
      run: (args, r) => {
        if (actCap) {
          const ce = chkRun(op0, r.manifest); if (ce) throw new MountError(ce); chkOff();
          const raw = ev(callArgs, sc({ args })), ca = scrub(raw, 0, 1) as JsonObject | undefined;
          if (!ca) throw new MountError(hasProtoKey(raw, 48) ? 'E_PROTO_KEY' : 'E_INVALID_BINDING');
          return ctx.callAction!({ clientOpId: r.clientOpId, commandId: id, method, args: ca, door, signal: r.signal });
        }
        const resolved = ev(op0, sc({ args }));
        if (door === 'read') return resolved;
        const we = chkRun(resolved, r.manifest); if (we) throw new MountError(we, id);
        return gState.mutate({ clientOpId: r.clientOpId, door: door === 'one-way' ? 'one-way' : 'two-way', ops: [resolved as CommitOp] });
      },
    };
    const prev = own(cmdAc, id) ? cmdAc[id] : undefined, cac = new AbortController(); prev?.ac.abort();
    try { reg(sp, cac.signal); cmdAc[id] = { ac: cac, sp }; return null; }
    catch { cac.abort(); if (prev) { const rac = new AbortController(); reg(prev.sp, rac.signal); cmdAc[id] = { ac: rac, sp: prev.sp }; } else delete cmdAc[id]; return 'E_INVALID_DOC'; }
  };
  const okN = (n: UiNode): VerifyDiagnostic | null => {
    if (!isPlainObject(n) || !isValidNodeId(n.id) || (n.children !== undefined && n.childIds !== undefined) ||
        (n.slot !== undefined && (typeof n.slot !== 'string' || isProtoKey(n.slot))) ||
        (n.props !== undefined && !isPlainObject(n.props))) return dg('E_INVALID_DOC', isPlainObject(n) && typeof n.id === 'string' ? n.id : undefined);
    if (typeof n.tag !== 'string' || !/^imp-[a-z][a-z0-9-]*$/.test(n.tag) || deny.test(n.tag) || (ctx.allowedTags && !ctx.allowedTags.has(n.tag))) return dg('E_DISALLOWED_TAG', n.id);
    for (const [k, v] of Object.entries(n.props ?? {})) {
      if (isProtoKey(k) || !PROP_KEY_RE.test(k) || BLOCKED_PROP_RE.test(k)) return dg('E_PROTO_KEY', n.id);
      if (isEx(v)) { if (!okEx(v)) return dg('E_INVALID_BINDING', n.id); }
      else if (URL_RE.test(k) && v !== null && (typeof v !== 'string' || !isSafeUrl(v))) return dg('E_UNSAFE_URL', n.id);
    }
    if ((n.when !== undefined && !okEx(n.when)) ||
        (n.bind !== undefined && (!isPlainObject(n.bind) || (n.bind.scope !== 'form' && n.bind.scope !== 'param' && n.bind.scope !== 'local') || !okP(n.bind.key, 4) || (n.bind.debounceMs !== undefined && (typeof n.bind.debounceMs !== 'number' || !Number.isFinite(n.bind.debounceMs) || n.bind.debounceMs < 0)))) ||
        (n.each !== undefined && (!isPlainObject(n.each) || !okEx(n.each.source))) || (n.on !== undefined && !isPlainObject(n.on))) return dg('E_INVALID_BINDING', n.id);
    if (n.each) { const te = okN(n.each.template); if (te) return te; }
    for (const [e, a] of Object.entries(n.on ?? {})) {
      if (!e.startsWith('imp-') || !isPlainObject(a)) return dg('E_INVALID_BINDING', n.id);
      if (own(a, 'open')) {
        if (validateKeys(a, OPEN_ACT_KEYS) || !okMap(a.open)) return dg(isPlainObject(a.open) && hasProtoKey(a.open, 48) ? 'E_PROTO_KEY' : 'E_INVALID_BINDING', n.id);
        const oe = checkCapabilities(eff, ['ui.navigate']) ?? (typeof ctx.open !== 'function' ? 'E_MOUNT_FAILED' : null);
        if (oe) return dg(oe, n.id);
      } else if (validateKeys(a, CMD_ACT_KEYS) || typeof a.command !== 'string' || !a.command || isProtoKey(a.command) || (a.args !== undefined && !okMap(a.args))) return dg('E_INVALID_BINDING', n.id);
    }
    return null;
  };
  const putN = (n: UiNode, up?: 1): VerifyDiagnostic | null => {
    const e = okN(n); if (e) return e;
    if (n.children !== undefined && !Array.isArray(n.children)) return dg('E_INVALID_DOC', n.id);
    if (n.childIds !== undefined && (!Array.isArray(n.childIds) || !n.childIds.every(isValidNodeId))) return dg('E_INVALID_DOC', n.id);
    if (!up && own(nodes, n.id)) return dg('E_DUPLICATE_ID', n.id);
    if (!own(nodes, n.id) && Object.keys(nodes).length >= maxN) return dg('E_MAX_NODES', n.id);
    const { children, ...rest } = n;
    if (children && children.some((c) => !isPlainObject(c) || !isValidNodeId(c.id))) return dg('E_INVALID_DOC', n.id);
    nodes[n.id] = children ? { ...rest, childIds: children.map((c) => c.id) } : rest;
    for (const c of children ?? []) { const ce = putN(c, up); if (ce) return ce; }
    return null;
  };
  const checkDag = (id: string, must?: 1): VerifyDiagnostic | null => {
    const [act, depth] = [new Set<string>(), dict<number>()];
    const step = (u: string, d: number): VerifyDiagnostic | null => {
      if (act.has(u)) return dg('E_CYCLE', u);
      if (d > maxD) return dg('E_MAX_DEPTH', u);
      if ((depth[u] ?? 0) >= d) return null;
      depth[u] = d; act.add(u);
      for (const c of nodes[u]?.childIds ?? []) { const e = own(nodes, c) ? step(c, d + 1) : must ? dg('E_DANGLING_CHILD', c) : null; if (e) return e; }
      act.delete(u); return null;
    };
    return step(id, 1);
  };
  const bail = (d: VerifyDiagnostic): MountDocumentResult => (ac.abort(), { ok: false, diagnostics: [d] });
  const formDefs = isPlainObject(doc.form) ? doc.form : dict<{ readonly default: JsonValue; readonly schema?: JsonSchema }>();
  const paramDefs = isPlainObject(doc.params) ? doc.params : dict<{ readonly default: string; readonly url?: boolean }>();
  for (const [k, f] of Object.entries(formDefs)) if (okP(k, 4) && isPlainObject(f)) putPath(form, k.split('.'), f.default);
  for (const [k, p] of Object.entries(paramDefs)) if (okP(k, 4) && isPlainObject(p) && typeof p.default === 'string') param[k] = p.default;
  if ((doc.queries !== undefined && !isPlainObject(doc.queries)) || (doc.commands !== undefined && !Array.isArray(doc.commands)) || (doc.nodes !== undefined && !Array.isArray(doc.nodes))) return bail(dg('E_INVALID_DOC'));
  for (const [k, q] of Object.entries(doc.queries ?? {})) { const e = putQ(k, q); if (e) return bail(dg(e)); }
  for (const c of doc.commands ?? []) { const e = putC(c); if (e) return bail(dg(e)); }
  for (const n of [...(doc.nodes ?? []), ...(typeof doc.root === 'string' ? [] : [doc.root])]) { const e = putN(n); if (e) return bail(e); }
  const de = own(nodes, rid) ? checkDag(rid, 1) : dg('E_DANGLING_CHILD', rid);
  if (de) return bail(de);

  const maxDom = Math.min(2048, maxN * 4);
  let [rac, rootEl, skT, domN] = [new AbortController(), null as HTMLElement | null, undefined as ReturnType<typeof setTimeout> | undefined, 0];
  const mk = (n: UiNode, s: Record<string, unknown>, d: number): HTMLElement => {
    domN++;
    const el = box.ownerDocument.createElement(n.tag);
    el.setAttribute('data-node-id', n.id);
    if (n.slot) el.setAttribute('data-slot', n.slot);
    if (n.skeleton) el.setAttribute('data-skeleton', 'true');
    el.hidden = el.inert = Boolean(n.when && !evalBinding(n.when, s));
    for (const [k, r] of Object.entries(n.props ?? {})) {
      const v = isEx(r) ? evalBinding(r, s) : r;
      if (v == null || v === false || (URL_RE.test(k) && (typeof v !== 'string' || !isSafeUrl(v)))) continue;
      if (typeof v === 'object') { try { (el as unknown as Record<string, unknown>)[k] = v; } catch { /* ignore read-only DOM prop */ } }
      else el.setAttribute(k, v === true ? '' : String(v));
    }
    if (n.bind) {
      const [b, kp] = [n.bind, n.bind.key.split('.')];
      const sg = b.scope === 'local' ? gState.local('persisted', `${did}:${b.key}`, b.default ?? null)
        : b.scope === 'param' && own(paramDefs, b.key) && paramDefs[b.key]?.url ? gState.local('url', b.key, String(b.default ?? param[b.key] ?? '')) : null;
      const v = sg ? sg.value : (b.scope === 'form' ? dig(form, kp) : own(param, b.key) ? param[b.key] : undefined) ?? b.default;
      if (v != null) el.setAttribute('value', String(v));
      let dbt: ReturnType<typeof setTimeout> | undefined;
      const apply = (nx: unknown): void => {
        if (b.scope === 'form') { const sh = own(formDefs, b.key) ? formDefs[b.key]?.schema : undefined; if (!sh || !validateJsonSchema(sh, nx)) putPath(form, kp, nx); }
        else if (sg) { if (!eff.tainted) sg.value = b.scope === 'param' ? String(nx ?? '') : nx as JsonValue; }
        else param[b.key] = String(nx ?? '');
      };
      if (b.debounceMs && b.debounceMs > 0) rac.signal.addEventListener('abort', () => clearTimeout(dbt), { once: true });
      el.addEventListener('imp-change', (e) => {
        const nx = scrub((e as CustomEvent).detail?.value, 8); if (nx === undefined) return;
        if (b.debounceMs && b.debounceMs > 0 && nx !== '') { clearTimeout(dbt); dbt = setTimeout(() => apply(nx), b.debounceMs); unref(dbt); } else { clearTimeout(dbt); apply(nx); }
      }, { signal: rac.signal });
    }
    for (const [en, a] of Object.entries(n.on ?? {})) el.addEventListener(en, (e) => {
      const es = { ...s, event: sanitizeRecord((e as CustomEvent).detail) };
      if (a.open) {
        const it = !ac.signal.aborted && typeof ctx.open === 'function' && !checkCapabilities(eff, ['ui.navigate']) ? scrub(ev(a.open, es), 0, 1) as JsonObject | undefined : undefined;
        if (it) { try { void Promise.resolve(ctx.open!(it)).catch(() => {}); } catch { /* ignore host open throw */ } }
      } else if (a.command) void disp.dispatch(a.command, ev(a.args ?? {}, es) as Record<string, unknown>, { source: 'mount', target: el, manifest: eff, signal: ac.signal });
    }, { signal: rac.signal });
    if (d < maxD && domN < maxDom) {
      if (n.each) { const xs = evalBinding(n.each.source, s); if (Array.isArray(xs)) for (const it of xs.slice(0, Math.min(200, maxN))) { if (domN >= maxDom) break; el.appendChild(mk(n.each.template, { ...s, item: it }, d + 1)); } }
      else for (const c of n.childIds ?? []) { if (domN >= maxDom) break; if (own(nodes, c)) el.appendChild(mk(nodes[c]!, s, d + 1)); }
    }
    return el;
  };
  const unskel = (): void => { for (const k of Object.keys(nodes)) if (nodes[k]!.skeleton) nodes[k] = { ...nodes[k]!, skeleton: false }; draw(); };
  const draw = (): void => {
    if (ac.signal.aborted || !own(nodes, rid)) return;
    rac.abort(); rac = new AbortController(); domN = 0; rootEl = mk(nodes[rid]!, sc(), 1); box.replaceChildren(rootEl);
    if (skT === undefined && Object.keys(nodes).some((k) => nodes[k]!.skeleton)) { skT = setTimeout(() => { skT = undefined; unskel(); }, 30_000); unref(skT); }
  };
  const stop = (): void => { clearTimeout(skT); skT = undefined; rac.abort(); ac.abort(); box.replaceChildren(); };
  ready = true;
  if (ctx.signal.aborted) stop(); else { draw(); ctx.signal.addEventListener('abort', stop, { once: true }); }
  return {
    ok: true, get root() { return rootEl!; },
    applyPatch(ps) {
      if (ac.signal.aborted) return [dg('E_MOUNT_FAILED')];
      const out: VerifyDiagnostic[] = [];
      for (const raw of (Array.isArray(ps) ? ps : [ps]) as readonly UiPatch[]) {
        if (!isPlainObject(raw) || hasProtoKey(raw, 48)) { out.push(dg('E_PROTO_KEY')); continue; }
        const p: UiPatch = raw;
        if (p.op === 'doc.init') {
          if (!isValidDocId(p.id) || !isValidNodeId(p.rootId) || (p.title !== undefined && typeof p.title !== 'string') || (p.capabilities !== undefined && !isValidManifest(p.capabilities))) out.push(dg('E_INVALID_DOC'));
          else { did = p.id; ttl = p.title; rid = p.rootId; if (p.capabilities) eff = intersectManifests(eff, p.capabilities); }
        }
        else if (p.op === 'query.set') { const e = putQ(p.name, p.spec); if (e) out.push(dg(e)); else draw(); }
        else if (p.op === 'form.set') {
          if (!okP(p.key, 4) || scrub(p.value, 8) === undefined) out.push(dg('E_INVALID_BINDING'));
          else { const sh = own(formDefs, p.key) ? formDefs[p.key]?.schema : undefined; if (sh && validateJsonSchema(sh, p.value)) out.push(dg('E_INVALID_BINDING')); else { putPath(form, p.key.split('.'), p.value); draw(); } }
        }
        else if (p.op === 'command.upsert') { const e = putC(p.command); if (e) out.push(dg(e)); }
        else if (p.op === 'node.upsert') {
          const snap = Object.assign(dict<UiNode>(), nodes);
          const e = putN(p.node, 1) ?? (own(nodes, rid) ? checkDag(rid) : null);
          if (e) { for (const k of Object.keys(nodes)) delete nodes[k]; Object.assign(nodes, snap); out.push(e); } else draw();
        }
        else if (p.op === 'node.props') {
          if (!isValidNodeId(p.id) || !own(nodes, p.id) || !isPlainObject(p.props)) { out.push(dg('E_INVALID_DOC', typeof p.id === 'string' ? p.id : undefined)); continue; }
          const nx = { ...nodes[p.id]!.props };
          for (const [k, v] of Object.entries(p.props)) if (v === null) delete nx[k]; else if (v !== undefined) nx[k] = v;
          const u = { ...nodes[p.id]!, props: nx }; const e = okN(u); if (e) out.push(e); else { nodes[p.id] = u; draw(); }
        }
        else if (p.op === 'node.children') {
          if (!isValidNodeId(p.id) || !own(nodes, p.id) || !Array.isArray(p.childIds) || !p.childIds.every(isValidNodeId)) { out.push(dg('E_INVALID_DOC', typeof p.id === 'string' ? p.id : undefined)); continue; }
          const pv = nodes[p.id]!; nodes[p.id] = { ...pv, childIds: [...p.childIds] };
          const e = own(nodes, rid) ? checkDag(rid) : null; if (e) { nodes[p.id] = pv; out.push(e); } else draw();
        }
        else if (p.op === 'node.remove') {
          if (!isValidNodeId(p.id) || p.id === rid || !own(nodes, p.id)) out.push(dg('E_INVALID_DOC', typeof p.id === 'string' ? p.id : undefined));
          else { delete nodes[p.id]; draw(); }
        }
        else if (p.op === 'doc.commit') { const e = own(nodes, rid) ? checkDag(rid, 1) : dg('E_DANGLING_CHILD', rid); if (e) out.push(e); else { clearTimeout(skT); skT = undefined; unskel(); } }
        else if (p.op === 'doc.error') out.push({ code: 'E_INVALID_DOC', message: typeof p.message === 'string' ? p.message : 'E_INVALID_DOC', ...(typeof p.nodeId === 'string' ? { nodeId: p.nodeId } : {}) });
        else out.push(dg('E_INVALID_DOC'));
      }
      return out;
    },
    snapshot: () => ({ schemaVersion: 1, id: did, ...(ttl !== undefined ? { title: ttl } : {}), root: rid, nodes: Object.keys(nodes).map((k) => ({ ...nodes[k]! })) }),
  };
}

export async function mountContribution(spec: ContributionSpec, host: ContributionHost): Promise<MountedContribution> {
  if (!isPlainObject(spec) || typeof spec.id !== 'string' || !isPlainObject(spec.manifest) || typeof spec.mount !== 'function') throw new MountError('E_INVALID_DOC');
  if (isProtoKey(spec.id) || hasProtoKey(spec.manifest)) throw new MountError('E_PROTO_KEY');
  if (!isValidDocId(spec.id) || !isValidManifest(spec.manifest)) throw new MountError('E_INVALID_DOC', spec.id);
  if (host.signal.aborted) throw new MountError('E_MOUNT_FAILED', 'aborted');
  const trust = spec.trust ?? 'sandboxed';
  if (trust !== 'first-party' && trust !== 'sandboxed') throw new MountError('E_CAPABILITY_DENIED', spec.id);
  if (trust === 'first-party' && host.allowFirstParty === false) throw new MountError('E_CAPABILITY_DENIED', spec.id);
  const sm = spec.manifest;
  const hasWild = (a?: readonly string[]): boolean => Boolean(a?.some((s) => s === '*' || s.endsWith(':*')));
  if (trust === 'sandboxed' && (sm.capabilities.some((c) => !isValidCapability(c) || /^(?:agent\.spawn|shell|plugin\.action)$|:\*$/.test(c) || (c === 'state.read' && !sm.reads?.length) || (c === 'state.write' && !sm.writes?.length)) || hasWild(sm.reads) || hasWild(sm.writes))) throw new MountError('E_CAPABILITY_DENIED', spec.id);
  const [ceil, reqCaps] = [host.hostManifest ?? FIRST_PARTY_MANIFEST, spec.requiredCapabilities ?? []];
  const base = intersectManifests(ceil, sm);
  const ge = checkManifestCeiling(ceil, sm) ?? checkCapabilities(ceil, reqCaps) ?? checkCapabilities(base, reqCaps);
  if (ge) throw new MountError(ge, spec.id);
  const pinnedTaint = Boolean(host.tainted || base.tainted);
  let [tainted, on, clean] = [pinnedTaint, true, undefined as (() => void) | undefined];
  const [ac, els, disp, drv] = [new AbortController(), new Set<HTMLElement>(), host.dispatcher ?? defaultDispatcher, host.drivables ?? defaultDrivableRegistry];
  const mf = (): CapabilityManifest => tainted ? freezeManifest({ ...base, tainted: true }) : base;
  const gate = (cs: readonly Capability[], d?: DoorClass): void => { const e = checkCapabilities(mf(), cs, d); if (e) throw new MountError(e, spec.id); };
  const runClean = (): void => { const fn = clean; clean = undefined; try { fn?.(); } catch (e) { host.onError?.(e, spec.id); } };
  const unmount = (): void => {
    if (!on) { runClean(); return; }
    on = false; host.signal.removeEventListener('abort', unmount); ac.abort();
    els.forEach((e) => e.remove()); els.clear(); runClean(); host.webmcp?.refresh();
  };
  host.signal.addEventListener('abort', unmount, { once: true });
  const state = host.state ? guardState(host.state, mf, `contrib:${spec.id}`, (c) => { throw new MountError(c, spec.id); }) : undefined;
  try {
    const td = await spec.mount({
      id: spec.id, get manifest() { return mf(); }, signal: ac.signal, ...(state ? { state } : {}),
      registerCommand(c, o) {
        gate(c.capabilities, c.door);
        if (host.webmcp) host.webmcp.registerCommand(c, { scope: o?.scope ?? null, source: o?.source ?? 'widget', priority: o?.priority ?? 0, signal: ac.signal });
        else disp.registerCommand(o?.scope ?? null, c, ac.signal);
      },
      registerKeybinding(b) {
        if (b.command !== null && isProtoKey(b.command)) throw new MountError('E_PROTO_KEY', b.command);
        if (!host.keys) throw new MountError('E_CAPABILITY_DENIED', spec.id);
        if (tainted && b.command !== null && (disp.getDoor(b.command) ?? 'two-way') !== 'read') throw new MountError('E_TAINT_BLOCKED', b.command);
        return host.keys.register([b], { signal: ac.signal });
      },
      attachDrivable(el, ds, o) {
        (ds.commands ?? []).forEach((c) => gate(c.capabilities, c.door));
        const tf = ds.tainted;
        const w = { ...ds, tainted: () => Boolean(tf?.() || tainted) };
        return host.webmcp ? host.webmcp.attachDrivable(el, w, { signal: ac.signal, ...(o?.source ? { source: o.source } : {}) }) : drv.attachDrivable(el, w, { signal: ac.signal });
      },
      mountSlot(sl, el) {
        const b = host.slots && !isProtoKey(sl) && own(host.slots, sl) ? host.slots[sl] : undefined;
        if (!b) throw new MountError('E_UNKNOWN_SLOT', sl);
        if (tainted) el.setAttribute('data-tainted', 'true');
        b.appendChild(el); els.add(el);
        return () => { if (els.delete(el)) el.remove(); };
      },
      dispatch: (c, a, t) => disp.dispatch(c, a, { source: trust === 'sandboxed' ? 'frame' : 'mount', actorLabel: spec.id, target: t ?? null, manifest: mf(), signal: ac.signal }),
    });
    if (typeof td === 'function') clean = td;
    if (!on || host.signal.aborted) unmount();
    return {
      id: spec.id, get manifest() { return mf(); }, isActive: () => on, isTainted: () => tainted,
      setTainted(v) { const nx = Boolean(v || pinnedTaint); tainted = nx; els.forEach((e) => nx ? e.setAttribute('data-tainted', 'true') : e.removeAttribute('data-tainted')); host.webmcp?.refresh(); },
      unmount,
    };
  } catch (e) {
    unmount(); host.onError?.(e, spec.id);
    throw e instanceof MountError ? e : new MountError('E_MOUNT_FAILED', e instanceof Error ? e.message : String(e));
  }
}
