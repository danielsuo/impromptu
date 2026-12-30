// Capability-checked contribution host, UiDocument/UiPatch & depth-3 BindingExpr (clients/web/SPEC.md).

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
export interface SyncStatus { readonly storeId: string; readonly phase: 'hydrating' | 'connecting' | 'live' | 'reconnecting' | 'offline' | 'paused_auth' | 'error'; readonly lastSeq: number; readonly pendingCount: number; readonly conflictCount: number; readonly unknownCount: number; readonly authRequired?: boolean; readonly lastSyncedAt?: number | null; readonly failedCount?: number; readonly visiblePendingCount?: number; readonly visibleQueuedCount?: number; readonly storageDegraded?: boolean; readonly storeEpoch?: number; }
export interface PluginSyncStatus extends Omit<SyncStatus, 'lastSeq'> { readonly storeEpoch?: number; readonly lastSeq?: undefined; }
export interface ChromeSummarySnapshot { readonly seq: number; readonly storeId: string; readonly waitingCount: number; readonly waitingForMeCount: number; readonly openApprovals: number; readonly activeTasks: number; readonly tasks: JsonObject | null; readonly extras?: JsonObject | null; }
export type SqlScalar = string | number | boolean | null;
export interface NodeQuerySpec { readonly kind: 'nodes'; readonly owner?: string; readonly tags?: readonly string[]; readonly anyTags?: readonly string[]; readonly excludeTags?: readonly string[]; readonly omitBody?: readonly string[]; readonly orderBy?: { readonly field: 'updated_at' | 'id' | `body.${string}`; readonly dir: 'asc' | 'desc' }; readonly limit?: number; readonly cursor?: string; }
export type TableFilter = { readonly op: 'eq' | 'ne' | 'lt' | 'lte' | 'gt' | 'gte' | 'like'; readonly col: string; readonly val: SqlScalar } | { readonly op: 'in'; readonly col: string; readonly vals: readonly SqlScalar[] } | { readonly op: 'is_null' | 'is_not_null'; readonly col: string };
export interface TableQuerySpec { readonly kind: 'table'; readonly table: string; readonly filters?: readonly TableFilter[]; readonly orderBy?: readonly { readonly col: string; readonly dir: 'asc' | 'desc' }[]; readonly limit?: number; readonly cursor?: string; }
export type QuerySpec = NodeQuerySpec | TableQuerySpec;
export type QueryCompleteness = 'loading' | 'partial-cache' | 'stale-offline' | 'complete';
export interface QueryResult<T = JsonObject> { readonly items: readonly T[]; readonly completeness: QueryCompleteness; readonly totalKnown?: number; readonly totalExact?: number | null; readonly hasMore?: boolean; readonly asOfSeq?: number; readonly nextCursor?: string | null; readonly loadMore?: () => Promise<void>; }
export type CommitOp = Readonly<Record<string, JsonValue>>;
export interface MutateTx { readonly clientOpId: string; readonly door: 'two-way' | 'one-way'; readonly ops: readonly CommitOp[]; readonly storeId?: string; }
export interface EdgeItem { readonly src: string; readonly dst: string; readonly kind: string; readonly created_at: number; }
export interface OutboxItem { readonly clientOpId: string; readonly status: string; readonly ops: readonly CommitOp[]; }
export interface UiState { readonly sync?: ReadonlySignal<SyncStatus | PluginSyncStatus>; readonly outbox?: ReadonlySignal<readonly OutboxItem[]>; node?(id: string, o?: { readonly signal?: AbortSignal }): ReadonlySignal<JsonObject | undefined>; row?(table: string, pk: string, o?: { readonly signal?: AbortSignal }): ReadonlySignal<JsonObject | undefined>; edges?(nodeId: string, dir?: 'out' | 'in', kind?: string): ReadonlySignal<readonly EdgeItem[]>; query?(spec: NodeQuerySpec, o?: { readonly signal?: AbortSignal }): ReadonlySignal<QueryResult>; queryTable?(spec: TableQuerySpec, o?: { readonly signal?: AbortSignal }): ReadonlySignal<QueryResult>; mutate(tx: MutateTx): Promise<unknown>; enqueue?(tx: MutateTx): Promise<unknown>; dismissOp?(clientOpId: string): void; local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T): Signal<T>; clearLocalPrefix?(scope: 'transient' | 'persisted', prefix: string, exact?: boolean): number; }
export interface PluginUiState extends Omit<UiState, 'sync'> { readonly sync?: ReadonlySignal<PluginSyncStatus>; }

export type BindingFn = 'eq' | 'ne' | 'gt' | 'gte' | 'lt' | 'lte' | 'in' | 'and' | 'or' | 'not' | 'if' | 'coalesce' | 'count' | 'get';
export type BindingExpr = { readonly $ref: `${BindingScope}.${string}`; readonly fallback?: JsonValue; readonly format?: FormatKind; readonly unit?: string; readonly tz?: string } | { readonly $fn: BindingFn; readonly args: readonly (JsonValue | BindingExpr)[] };
export interface TwoWayBinding { readonly scope: 'form' | 'param' | 'local'; readonly key: string; readonly default?: JsonValue; readonly debounceMs?: number; }
export type ActionBinding = { readonly command: string; readonly args?: Readonly<Record<string, JsonValue | BindingExpr>>; readonly open?: never } | { readonly open: Readonly<Record<string, JsonValue | BindingExpr>>; readonly command?: never; readonly args?: never };
export interface UiNode { readonly id: string; readonly tag: `imp-${string}`; readonly slot?: string; readonly props?: Readonly<Record<string, JsonValue | BindingExpr>>; readonly bind?: TwoWayBinding; readonly on?: Readonly<Record<`imp-${string}`, ActionBinding>>; readonly when?: BindingExpr; readonly skeleton?: boolean; readonly each?: { readonly source: BindingExpr; readonly key?: string; readonly template: UiNode }; readonly children?: readonly UiNode[]; readonly childIds?: readonly string[]; }
export type DeclarativeCommandOp = CommitOp | { readonly call: { readonly method: string; readonly args?: Readonly<Record<string, JsonValue | BindingExpr>> } };
export interface DeclarativeCommand { readonly id: string; readonly title: string; readonly description: string; readonly door: 'read' | 'two-way' | 'one-way'; readonly capabilities: readonly Capability[]; readonly argsSchema?: JsonSchema; readonly op: DeclarativeCommandOp; readonly confirm?: Pick<ConfirmIntent, 'title' | 'summary'> & Partial<Pick<ConfirmIntent, 'target' | 'actionLabel' | 'tone'>>; }
export interface UiDocument { readonly schemaVersion: 1; readonly id: string; readonly title?: string; readonly capabilities?: CapabilityManifest; readonly queries?: Readonly<Record<string, QuerySpec>>; readonly form?: Readonly<Record<string, { readonly default: JsonValue; readonly schema?: JsonSchema }>>; readonly params?: Readonly<Record<string, { readonly default: string; readonly url?: boolean }>>; readonly commands?: readonly DeclarativeCommand[]; readonly root: UiNode | string; readonly nodes?: readonly UiNode[]; }
export type UiPatch = { readonly op: 'doc.init'; readonly id: string; readonly title?: string; readonly rootId: string; readonly capabilities?: CapabilityManifest } | { readonly op: 'query.set'; readonly name: string; readonly spec: QuerySpec } | { readonly op: 'form.set'; readonly key: string; readonly value: JsonValue } | { readonly op: 'command.upsert'; readonly command: DeclarativeCommand } | { readonly op: 'node.upsert'; readonly node: UiNode } | { readonly op: 'node.props'; readonly id: string; readonly props: Readonly<Record<string, JsonValue | BindingExpr | null>> } | { readonly op: 'node.children'; readonly id: string; readonly childIds: readonly string[] } | { readonly op: 'node.remove'; readonly id: string } | { readonly op: 'doc.commit' } | { readonly op: 'doc.error'; readonly code: string; readonly message: string; readonly nodeId?: string };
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
export type NavPinHandler = (pageId: string, pinned: boolean, signal: AbortSignal) => Promise<unknown> | void;
export type NavPinUndo = (signal: AbortSignal) => Promise<void> | void;
export interface NavProvisionalPage { readonly title: string; readonly icon: string; readonly widget: string; }
export interface NavPinOptions { readonly silent?: boolean; readonly index?: number; readonly provisional?: NavProvisionalPage; readonly commit?: (signal: AbortSignal) => Promise<NavPinUndo | void> | void; }
export interface NavPinResult { readonly changed: boolean; readonly pinned: boolean; readonly reason?: 'unchanged' | 'last_pinned' | 'unknown'; readonly settled?: Promise<boolean>; }
export interface NavDropTarget { readonly index: number; readonly slot: number; readonly overflow: boolean; readonly mode: 'rail' | 'bottom'; }
export interface NavDropSession { move(clientX: number, clientY: number): NavDropTarget | null; drop(clientX: number, clientY: number): NavDropTarget | null; cancel(): void; }
export interface NavHost { readonly pinned: ReadonlySignal<readonly string[]>; readonly unpinned?: ReadonlySignal<readonly string[]>; readonly canUnpin: ReadonlySignal<boolean>; setPinned(pageId: string, pinned: boolean, opts?: NavPinOptions): NavPinResult; switchSlot?(slot: number, target?: Element | null): { readonly switched: boolean; readonly view: string }; beginDrop?(pageId: string, signal?: AbortSignal): NavDropSession | null; onPin?(fn: NavPinHandler, signal?: AbortSignal): () => void; }

export const utf8 = new TextEncoder();
export const unref = (t: ReturnType<typeof setTimeout>): void => { (t as unknown as { unref?: () => void }).unref?.(); };
const CAP_RE = /^(?:ui\.(?:read|navigate|select|layout|clipboard)|(?:state\.(?:read|write)|plugin\.action)(?::(?:[a-zA-Z0-9._-]+(?::[a-zA-Z0-9._-]+)*(?::\*)?|\*))?|agent\.spawn|shell)$/;
const URL_RE = /(?:^|[A-Z_-])(?:href|src|url|action|formaction|poster)$/i;
const MODES: Record<MountMode, readonly [number, number, number, number, RegExp]> = {
  inline: [32_768, 64, 8, 4, /^imp-(?:shell|pane|split|grid|frame|confirm-gate)$/],
  widget: [98_304, 256, 12, 12, /^imp-(?:shell|pane|frame|confirm-gate)$/],
  layout: [262_144, 1024, 16, 24, /^imp-(?:frame|confirm-gate)$/],
};

const isS = (v: unknown): v is string => typeof v === 'string', isA = Array.isArray, isO = isPlainObject, okS = (v: unknown): v is string => isS(v) && !isProtoKey(v), neS = (v: unknown): v is string => okS(v) && !!v,
  U = undefined, O = Object, ED = 'E_INVALID_DOC', EC = 'E_CAPABILITY_DENIED', ET = 'E_TAINT_BLOCKED', EP = 'E_PROTO_KEY', EB = 'E_INVALID_BINDING', EM = 'E_MOUNT_FAILED';
export const isValidCapability = (c: unknown): c is Capability => okS(c) && CAP_RE.test(c);
const iS = (v: unknown): v is readonly string[] => isA(v) && v.every(neS);
const MK = new Set(['capabilities', 'reads', 'writes', 'tainted']);
export const isValidManifest = (v: unknown): v is CapabilityManifest =>
  isO(v) && !validateKeys(v, MK) && isA(v['capabilities']) && v['capabilities'].every(okS) &&
  (v['reads'] === U || iS(v['reads'])) && (v['writes'] === U || iS(v['writes'])) && (v['tainted'] === U || typeof v['tainted'] === 'boolean');
export const freezeManifest = (m: CapabilityManifest): CapabilityManifest => {
  const c = m.tainted ? clampTaintedManifest(m) : m;
  return O.freeze<CapabilityManifest>({ capabilities: O.freeze([...c.capabilities]), ...(c.reads !== U && { reads: O.freeze([...c.reads]) }), ...(c.writes !== U && { writes: O.freeze([...c.writes]) }), ...(c.tainted !== U && { tainted: c.tainted }) });
};
const mS = (p: string, s: string): boolean => p === '*' || p === s || (p.endsWith(':*') && s.startsWith(p.slice(0, -1)));
export const checkManifestCeiling = (ceil: CapabilityManifest, sub: CapabilityManifest): 'E_TAINT_BLOCKED' | 'E_CAPABILITY_DENIED' | null => {
  const e = checkCapabilities(ceil, sub.capabilities);
  if (e) return e;
  if (sub.reads ? sub.reads.some((s) => !ceil.reads?.some((p) => mS(p, s))) : sub.capabilities.includes('state.read') && !canRead('*', ceil)) return EC;
  if (sub.writes?.length && ceil.tainted) return ET;
  if (sub.writes ? sub.writes.some((s) => !ceil.writes?.some((p) => mS(p, s))) : sub.capabilities.includes('state.write') && !canWrite('*', ceil)) return ceil.tainted ? ET : EC;
  return null;
};
const iPr = (v: unknown): v is JsonPrimitive => v === null || isS(v) || typeof v === 'boolean' || (typeof v === 'number' && Number.isFinite(v));
const scrub = (v: unknown, d: number, plain?: 1): unknown => {
  if (iPr(v)) return v;
  if (d > 16) return U;
  if (isA(v)) { const a = v.map((x) => scrub(x, d + 1, plain)); return a.includes(U) ? U : a; }
  if (!isO(v)) return U;
  const o = plain ? {} as Record<string, unknown> : dict();
  for (const k of O.getOwnPropertyNames(v)) { if (isProtoKey(k) || (v[k] !== U && (o[k] = scrub(v[k], d + 1, plain)) === U)) return U; }
  return o;
};
export const sanitizeRecord = (v: unknown): Record<string, unknown> | null => v === U ? dict() : isO(v) ? (scrub(v, 0) as Record<string, unknown> | undefined) ?? null : null;

const oS = (op: unknown): readonly string[] => {
  if (!isO(op) || hasProtoKey(op, 12)) return ['*'];
  const ks = O.getOwnPropertyNames(op);
  const [k, x] = ks.length === 1 ? [ks[0]!, op[ks[0]!]] : ['', null];
  if (!isO(x)) return ['*'];
  if (k === 'TablePut' || k === 'TablePatch' || k === 'TableDelete') return neS(x['table']) ? [x['table']] : ['*'];
  if (k === 'PutNode' || k === 'AddTags' || k === 'RemoveTags') return iS(x['tags']) && x['tags'].length > 0 ? x['tags'] : ['*'];
  if (k === 'PutEdge' || k === 'DeleteEdge' || k === 'EmitEvent') return neS(x['kind']) ? [x['kind']] : ['*'];
  return ['*'];
};
const nR = (s: NodeQuerySpec): readonly string[] => {
  if ((s.tags !== U && !iS(s.tags)) || (s.anyTags !== U && !iS(s.anyTags))) return ['*'];
  const out = [...(s.tags ?? []), ...(s.anyTags ?? [])];
  return out.length ? out : ['*'];
};
export const checkCapabilities = (m: CapabilityManifest, cs: readonly Capability[], d?: DoorClass): 'E_TAINT_BLOCKED' | 'E_CAPABILITY_DENIED' | null =>
  m.tainted && ((d && d !== 'read') || cs.some((c) => !isReadOnlyCapability(c))) ? ET
    : cs.every((c) => isValidCapability(c) && can(c, m)) ? null : EC;

const subSc = (hi?: readonly string[], lo?: readonly string[]): readonly string[] | undefined => {
  if (!hi || !lo) return U;
  if (lo.includes('*')) return [...hi];
  const out = new Set<string>();
  for (const s of lo) if (neS(s)) {
    if (hi.some((p) => mS(p, s))) out.add(s);
    else if (s.endsWith(':*')) for (const p of hi) if (mS(s, p)) out.add(p);
  }
  return [...out];
};

export function intersectManifests(hi: CapabilityManifest, lo?: CapabilityManifest): CapabilityManifest {
  const t = Boolean(hi.tainted || lo?.tainted);
  if (!lo || (hi === FIRST_PARTY_MANIFEST && lo === FIRST_PARTY_MANIFEST)) return hi === FIRST_PARTY_MANIFEST && !t ? hi : freezeManifest(t ? { ...hi, tainted: true } : hi);
  const [reads, writes] = [subSc(hi.reads, lo.reads), subSc(hi.writes, lo.writes)];
  return freezeManifest({ capabilities: lo.capabilities.filter((c) => isValidCapability(c) && can(c, hi)), ...(reads !== U && { reads }), ...(writes !== U && { writes }), ...(t && { tainted: true }) });
}

export function guardState(raw: UiState, caps: () => CapabilityManifest, ns: string, die: (c: 'E_PROTO_KEY' | 'E_CAPABILITY_DENIED' | 'E_TAINT_BLOCKED') => never): PluginUiState {
  const rd = (ss: readonly string[]): void => { if ((ss.length ? ss : ['*']).some((s) => !s || isProtoKey(s) || !canRead(s, caps()))) die(EC); };
  const wr = (ops: readonly CommitOp[]): boolean => ops.some((op) => oS(op).some((s) => !canWrite(s, caps())));
  const okK = (k: unknown): void => { if (!okS(k)) die(EP); };
  const noT = (sc: string): void => { if (sc !== 'transient' && caps().tainted) die(ET); };
  const chk = (tx: MutateTx): MutateTx => {
    if (caps().tainted) die(ET);
    const clean = sanitizeRecord(tx) as unknown as MutateTx | null;
    return !clean || !isA(clean.ops) || !clean.ops.length || wr(clean.ops) ? die(EC) : clean;
  };
  return O.freeze<PluginUiState>({
    ...(raw.sync && { sync: createPluginSyncSignal(raw.sync) }),
    ...(raw.outbox && { outbox: { get value() { rd(['*']); return raw.outbox!.value; }, peek: () => (rd(['*']), raw.outbox!.peek()) } }),
    ...(raw.node && { node: (id, o) => (rd(['*']), raw.node!(id, o)) }),
    ...(raw.row && { row: (t, pk, o) => (rd([isS(t) ? t : '']), raw.row!(t, pk, o)) }),
    ...(raw.edges && { edges: (id, d, k) => (rd(['*']), raw.edges!(id, d, k)) }),
    ...(raw.query && { query: (s, o) => { const q = sanitizeRecord(s) as NodeQuerySpec | null; if (!q || q.kind !== 'nodes') die(EC); rd(nR(q)); return raw.query!(q, o); } }),
    ...(raw.queryTable && { queryTable: (s, o) => { const q = sanitizeRecord(s) as TableQuerySpec | null; if (!q || q.kind !== 'table' || !isS(q.table)) die(EC); rd([q.table]); return raw.queryTable!(q, o); } }),
    mutate: async (tx) => raw.mutate(chk(tx)),
    ...(raw.enqueue && { enqueue: async (tx) => raw.enqueue!(chk(tx)) }),
    ...(raw.dismissOp && { dismissOp(id) {
      if (caps().tainted) die(ET);
      const e = raw.outbox?.peek().find((x) => x.clientOpId === id);
      if (e?.ops.length ? wr(e.ops) : !canWrite('*', caps())) die(EC);
      raw.dismissOp!(id);
    } }),
    local<T extends JsonValue>(sc: 'transient' | 'persisted' | 'url', k: string, fb: T): Signal<T> {
      okK(k);
      const s = raw.local(sc, `${ns}:${k}`, fb);
      return { get value() { return s.value; }, peek: () => s.peek(), set value(v: T) { noT(sc); s.value = v; } };
    },
    ...(raw.clearLocalPrefix && { clearLocalPrefix: (sc, p, x) => (okK(p), noT(sc), p ? raw.clearLocalPrefix!(sc, `${ns}:${p}`, x) : 0) }),
  });
}

const isEx = (v: unknown): v is BindingExpr => isO(v) && (own(v, '$ref') || own(v, '$fn'));
const CK = new Set(['method', 'args']), AK = new Set(['command', 'args']), OK = new Set(['open']), EK = new Set(['source', 'key', 'template']), RK = new Set(['$ref', 'fallback', 'format', 'unit', 'tz']), FK = new Set(['$fn', 'args']), PMK = new Set(['default', 'url']), FMK = new Set(['default', 'schema']);
const hasD = (v: unknown, d = 0): boolean => d <= 8 && (isA(v) ? v.some((x) => hasD(x, d + 1)) : isO(v) && O.getOwnPropertyNames(v).some((k) => k[0] === '$' || hasD(v[k], d + 1)));
const iM = (v: unknown): v is string => isS(v) && v.length <= 128 && /^[a-zA-Z][a-zA-Z0-9_-]*(?:\.[a-zA-Z][a-zA-Z0-9_-]*)+$/.test(v) && v.split('.').every((s) => !isProtoKey(s));
const hasAct = (m: CapabilityManifest, c: Capability): boolean => m === FIRST_PARTY_MANIFEST || m.capabilities.includes(c);
const dig = (r: unknown, ps: string[]): unknown => ps.reduce<unknown>((o, k) => isA(o) && /^\d+$/.test(k) ? o[+k] : isO(o) && own(o, k) && !isProtoKey(k) ? o[k] : undefined, r);
const pP = (r: Record<string, unknown>, ps: string[], v: unknown): void => {
  let o = r;
  for (let i = 0; i < ps.length - 1; i++) { const k = ps[i]!; if (!isO(o[k])) o[k] = dict(); o = o[k] as Record<string, unknown>; }
  o[ps[ps.length - 1]!] = v;
};
const okP = (s: unknown, mx: number, rt?: 1): s is string => { const p = isS(s) ? s.split('.') : []; return p.length >= (rt ? 2 : 1) && p.length <= mx && (!rt || /^(?:query|node|item|form|param|local|args|event|sync)$/.test(p[0]!)) && p.every((x) => Boolean(x) && !isProtoKey(x)); };
const cmp = (f: (a: number, b: number) => boolean) => ([a, b]: unknown[]): boolean => typeof a === 'number' && typeof b === 'number' && f(a, b);
const FNS: Record<BindingFn, (a: unknown[]) => unknown> = {
  eq: ([a, b]) => a === b, ne: ([a, b]) => a !== b, gt: cmp((a, b) => a > b), gte: cmp((a, b) => a >= b),
  lt: cmp((a, b) => a < b), lte: cmp((a, b) => a <= b), in: ([a, b]) => isA(b) && b.includes(a),
  and: (a) => a.every(Boolean), or: (a) => a.some(Boolean), not: ([a]) => !a, if: ([c, t, f]) => c ? t : (f ?? null),
  coalesce: (a) => a.find((x) => x != null) ?? null, count: ([a]) => isA(a) ? a.length : 0,
  get: ([a, p]) => okP(p, 8) ? dig(a, p.split('.')) ?? null : null,
};
const PK = /^[a-zA-Z][a-zA-Z0-9_-]*$/;
const BP = /^(?:on[a-z]+|innerhtml|outerhtml|srcdoc|srcset|style|sandbox|is|dataset|classlist|attributes|children|childnodes|part|shadowroot|ownerdocument|parentnode|parentelement|data-(?:pane-id|tainted|node-id|slot|skeleton|safe-work-rect|focus-layer))$/i;
const okEx = (v: unknown, d = 0): boolean => {
  if (!isEx(v)) return scrub(v, 8) !== U && !hasD(v);
  const r = v as Record<string, unknown>;
  if (own(r, '$ref')) return d <= 3 && !validateKeys(r, RK) && okP(r['$ref'], 8, 1) && (r['fallback'] === U || (scrub(r['fallback'], 8) !== U && !hasD(r['fallback']))) && (r['format'] === U || isS(r['format'])) && (r['unit'] === U || isS(r['unit'])) && (r['tz'] === U || isS(r['tz']));
  const fn = r['$fn'], args = r['args'];
  return d < 3 && !validateKeys(r, FK) && isS(fn) && own(FNS, fn) && isA(args) && args.length <= 16 && args.every((x) => okEx(x, d + 1));
};
const okVal = (v: unknown, d = 0): boolean => isEx(v) ? okEx(v) : iPr(v) || (d <= 8 && (isA(v) ? v.every((x) => okVal(x, d + 1)) : isO(v) && O.getOwnPropertyNames(v).every((k) => !isProtoKey(k) && k[0] !== '$' && (v[k] === U || okVal(v[k], d + 1)))));
const okMap = (v: unknown): v is Record<string, unknown> => isO(v) && !isEx(v) && okVal(v);

export function evalBinding(e: BindingExpr, sc: Readonly<Record<string, unknown>>, d = 0): unknown {
  if (!isEx(e)) return null;
  const r = e as Record<string, unknown>;
  if (own(r, '$ref') && own(r, '$fn')) return null;
  if (own(r, '$fn')) {
    const fn = r['$fn'], args = r['args'];
    return d < 3 && isS(fn) && own(FNS, fn) && isA(args) ? FNS[fn as BindingFn](args.map((a) => isEx(a) ? evalBinding(a, sc, d + 1) : a)) : null;
  }
  const ref = e as Extract<BindingExpr, { readonly $ref: string }>;
  if (d > 3 || !okP(ref.$ref, 8, 1)) return null;
  const v = dig(sc, ref.$ref.split('.')) ?? ref.fallback ?? null;
  return isS(ref.format) ? formatValue(v, ref.format, { ...(isS(ref.unit) ? { unit: ref.unit } : {}), ...(isS(ref.tz) ? { tz: ref.tz } : {}) }) : v;
}
const ev = (v: unknown, s: Record<string, unknown>): unknown =>
  isEx(v) ? evalBinding(v, s) : isA(v) ? v.map((x) => ev(x, s)) : isO(v) ? O.fromEntries(O.entries(v).map(([k, x]) => [k, ev(x, s)])) : v;

export interface PresentsOverlayMeta { readonly display: JsonObject; readonly source_rev: number; readonly stale: boolean; readonly view_id?: string; readonly ref?: string; readonly canonical_version?: number; }
const ODK = 'title_override summary bullets group_key sort_rank visual'.split(' ');
export function joinPresents(rows: readonly unknown[], ovRows: readonly unknown[] = [], items: readonly unknown[] = [], viewId = ''): unknown[] {
  const mp = new Map<string, [number, JsonObject, number]>();
  [items, ovRows].forEach((xs, st) => { for (const o of xs) { if (!isO(o) || o['deleted'] === !0) continue; const b = isO(o['body']) ? o['body'] : o, r = b['ref'], sr = b['source_rev'], d0 = b['display']; if (!isS(r) || !r || r.startsWith('view_overlay:') || b['lifecycle'] === 'trashed' || !Number.isSafeInteger(sr) || (sr as number) < 1 || !isO(d0)) continue; const pv = mp.get(r); if (pv && (pv[0] > (sr as number) || (pv[0] === sr && pv[2] >= st))) continue; const d = dict<JsonValue>(); for (const k of ODK) if (own(d0, k) && d0[k] !== U) d[k] = d0[k] as JsonValue; mp.set(r, [sr as number, d, st]); } });
  return rows.flatMap((r) => { if (!isO(r) || r['deleted'] === !0 || !isS(r['id']) || !r['id']) return []; const ov = mp.get(r['id']); if (!ov) return [r]; const cv = typeof r['version'] === 'number' ? r['version'] : 0, stale = cv !== ov[0], m: PresentsOverlayMeta = { display: cv < ov[0] ? {} : ov[1], source_rev: ov[0], stale, ...(stale && { view_id: viewId, ref: r['id'], canonical_version: cv }) }; return [{ ...r, _overlay: m, $overlay: m }]; });
}

export function mountDocument(box: HTMLElement, doc: UiDocument, ctx: MountDocumentContext): MountDocumentResult {
  const dg = (code: MountErrorCode, nodeId?: string): VerifyDiagnostic => ({ code, message: code, ...(nodeId ? { nodeId } : {}) });
  const [maxB, maxN, maxD, maxQ, deny] = MODES[ctx.mode];
  if (!isO(doc) || doc.schemaVersion !== 1 || !isValidDocId(doc.id) || (doc.title !== U && !isS(doc.title))) return { ok: false, diagnostics: [dg(ED)] };
  if (hasProtoKey(doc, 48)) return { ok: false, diagnostics: [dg(EP)] };
  if (doc.capabilities !== U && !isValidManifest(doc.capabilities)) return { ok: false, diagnostics: [dg(ED)] };
  if (utf8.encode(JSON.stringify(doc)).byteLength > maxB) return { ok: false, diagnostics: [dg('E_SIZE_LIMIT')] };
  const iR = isS(doc.root) ? doc.root : isO(doc.root) && isS(doc.root.id) ? doc.root.id : '';
  let [eff, did, ttl, rid] = [intersectManifests(ctx.manifest, doc.capabilities), doc.id, doc.title, iR];
  const [disp, ac, nodes, form, param, qm, qu, cmdAc] = [ctx.dispatcher ?? defaultDispatcher, new AbortController(), dict<UiNode>(), dict(), dict<string>(), dict<ReadonlySignal<QueryResult> | undefined>(), dict<() => void>(), dict<{ ac: AbortController; sp: CommandSpec }>()];
  const gState = guardState(ctx.state, () => eff, `doc:${ctx.scopeId}`, (c) => { throw new MountError(c, did); });
  ac.signal.addEventListener('abort', () => { O.values(qu).forEach((u) => u()); O.values(cmdAc).forEach((x) => x.ac.abort()); }, { once: true });
  const sc = (x?: Record<string, unknown>): Record<string, unknown> => { const q: Record<string, unknown> = O.fromEntries(O.entries(qm).map(([k, s]) => [k, s?.value.items ?? []])), ps = form['_presents']; let f: Record<string, unknown> = form; if (isO(ps) && isS(ps['source'])) { const sk = ps['source'], ok = ps['overlay_source'], inQ = own(q, sk), rw = inQ ? q[sk] : form[sk]; if (isA(rw)) { const ov = isS(ok) ? (own(q, ok) ? q[ok] : form[ok]) : U, jn = joinPresents(rw, isA(ov) ? ov : [], isA(ps['items']) ? ps['items'] : [], isS(ps['view_id']) ? ps['view_id'] : ''); if (inQ) q[sk] = jn; else f = { ...form, [sk]: jn }; } } return { query: q, form: f, param, sync: gState.sync?.value ?? null, ...x }; };
  const reg = (sp: CommandSpec, s: AbortSignal): void => ctx.webmcp ? ctx.webmcp.registerCommand(sp, { scope: box, signal: s }) : disp.registerCommand(box, sp, s);
  let ready = false;
  const putQ = (k: string, q: QuerySpec): MountErrorCode | null => {
    if (!isS(k) || !k || !isO(q) || (q.kind !== 'nodes' && q.kind !== 'table')) return ED;
    if (isProtoKey(k)) return EP;
    if (q.kind === 'table' && (!isS(q.table) || !q.table || isProtoKey(q.table))) return isS(q.table) && isProtoKey(q.table) ? EP : ED;
    const ss = q.kind === 'table' ? [q.table] : nR(q);
    if (!own(qm, k) && O.keys(qm).length >= maxQ) return 'E_MAX_QUERIES';
    if (ss.some((s) => !canRead(s, eff))) return EC;
    qu[k]?.(); delete qu[k];
    const sg = (qm[k] = q.kind === 'table' ? ctx.state.queryTable?.({ ...q }, { signal: ac.signal }) : ctx.state.query?.({ ...q }, { signal: ac.signal }));
    const sub = (sg as { subscribe?: (fn: () => void) => () => void } | undefined)?.subscribe;
    if (typeof sub === 'function') qu[k] = sub.call(sg, () => { if (ready) draw(); });
    return null;
  };
  const putC = (c: DeclarativeCommand): MountErrorCode | null => {
    if (!isO(c) || !isS(c.id) || !c.id || !isS(c.title) || !isS(c.description) ||
        (c.door !== 'read' && c.door !== 'two-way' && c.door !== 'one-way') || !isA(c.capabilities) || !isO(c.op)) return ED;
    if (isProtoKey(c.id) || hasProtoKey(c.op, 48)) return EP;
    const [id, title, description, door, cc, op0, cfm, argsSchema] = [c.id, c.title, c.description, c.door, [...c.capabilities], sanitizeRecord(c.op), c.confirm !== U ? sanitizeRecord(c.confirm) as unknown as ConfirmIntent | null : undefined, c.argsSchema];
    if (!op0 || cfm === null) return ED;
    const call = own(c.op, 'call') ? op0['call'] : undefined;
    if (own(c.op, 'call') && (O.getOwnPropertyNames(c.op).length !== 1 || !isO(call) || validateKeys(call, CK) || !iM(call['method']) || (call['args'] !== U && (!isO(call['args']) || isEx(call['args']))))) return ED;
    const [method, cA] = isO(call) ? [call['method'] as string, call['args'] ?? {}] : ['', undefined];
    if (cA !== U && !okMap(cA)) return EB;
    const aC: Capability | '' = method ? `plugin.action:${method}` : '';
    const cM = (): CapabilityManifest => ({ capabilities: cc, ...(eff.writes !== U ? { writes: eff.writes } : {}), ...(eff.tainted ? { tainted: true } : {}) });
    const cR = (op: unknown, caller?: CapabilityManifest): MountErrorCode | null => aC
      ? ((eff.tainted || caller?.tainted) ? ET : (!cc.includes(aC) || !hasAct(ctx.manifest, aC) || !hasAct(eff, aC) || (caller !== U && !hasAct(caller, aC))) ? EC : null)
      : (eff.tainted || caller?.tainted ? ET : oS(op).some((s) => !canWrite(s, eff) || !canWrite(s, cM()) || (caller !== U && !canWrite(s, caller))) ? EC : null);
    const bC = (k: Capability): boolean => !isValidCapability(k) || /^(?:ui\.(?:layout|clipboard)|agent\.spawn|shell)/.test(k) || (k.startsWith('plugin.action') && k !== aC) || (door === 'read' && k !== aC && !isReadOnlyCapability(k));
    const e = cc.some(bC) ? EC : checkCapabilities(eff, cc, door) ?? (aC || door !== 'read' ? cR(op0) : null) ?? (aC && typeof ctx.callAction !== 'function' ? EM : null);
    if (e) return e;
    const cO = (): void => { if (aC && door === 'one-way' && ctx.state.sync?.value?.phase === 'offline') throw new MountError('E_OFFLINE_ONE_WAY'); };
    const rG = !aC && door !== 'read' ? [...new Set([...cc, ...oS(op0).filter((s) => s !== '*' && isValidCapability(`state.write:${s}`)).map((s): Capability => `state.write:${s}`)])] : cc;
    const sp: CommandSpec = {
      id, title, description, door, capabilities: rG, ...(argsSchema ? { argsSchema } : {}),
      ...(door === 'one-way' ? { confirm: (a, r) => { const ce = aC ? cR(op0, r.manifest) : null; if (ce) throw new MountError(ce); cO(); const bs = cfm ?? { title, summary: description }, ps = form['_presents']; if (isO(ps) && isS(ps['source'])) { const sk = ps['source'], rw = qm[sk]?.value.items ?? form[sk], ca = aC ? ev(cA, sc({ args: a })) : a, tid = isO(ca) ? (ca['target_ref'] ?? ca['id']) : U, row = isA(rw) && isS(tid) ? rw.find((x) => isO(x) && x['id'] === tid) : U; if (isO(row)) { const b = isO(row['body']) ? row['body'] : row, ct = b['title'] ?? b['headline'] ?? b['prompt'] ?? b['preview_summary'] ?? row['id'], cs = b['summary'] ?? b['preview_summary'] ?? b['context'] ?? b['reason'] ?? b['description'] ?? bs.summary; return { ...bs, title: isS(ct) ? ct : bs.title, summary: isS(cs) ? cs : bs.summary, target: String(row['id']) }; } } return bs; } } : {}),
      run: (args, r) => {
        if (aC) {
          const ce = cR(op0, r.manifest); if (ce) throw new MountError(ce); cO();
          const raw = ev(cA, sc({ args })), ca = scrub(raw, 0, 1) as JsonObject | undefined;
          if (!ca) throw new MountError(hasProtoKey(raw, 48) ? EP : EB);
          return ctx.callAction!({ clientOpId: r.clientOpId, commandId: id, method, args: ca, door, signal: r.signal });
        }
        const resolved = ev(op0, sc({ args }));
        if (door === 'read') return resolved;
        const we = cR(resolved, r.manifest); if (we) throw new MountError(we, id);
        return gState.mutate({ clientOpId: r.clientOpId, door: door === 'one-way' ? 'one-way' : 'two-way', ops: [resolved as CommitOp] });
      },
    };
    const prev = own(cmdAc, id) ? cmdAc[id] : undefined, cac = new AbortController(); prev?.ac.abort();
    try { reg(sp, cac.signal); cmdAc[id] = { ac: cac, sp }; return null; }
    catch { cac.abort(); if (prev) { const rac = new AbortController(); reg(prev.sp, rac.signal); cmdAc[id] = { ac: rac, sp: prev.sp }; } else delete cmdAc[id]; return ED; }
  };
  const okN = (n: UiNode, td = 0): VerifyDiagnostic | null => {
    if (td > maxD) return dg('E_MAX_DEPTH', isO(n) && isS(n.id) ? n.id : U);
    if (!isO(n) || !isValidNodeId(n.id) || (n.children !== U && n.childIds !== U) ||
        (n.slot !== U && (!isS(n.slot) || isProtoKey(n.slot))) ||
        (n.props !== U && !isO(n.props))) return dg(ED, isO(n) && isS(n.id) ? n.id : undefined);
    if (!isS(n.tag) || !/^imp-[a-z][a-z0-9-]*$/.test(n.tag) || deny.test(n.tag) || (ctx.allowedTags && !ctx.allowedTags.has(n.tag))) return dg('E_DISALLOWED_TAG', n.id);
    for (const [k, v] of O.entries(n.props ?? {})) {
      if (isProtoKey(k) || !PK.test(k) || BP.test(k)) return dg(EP, n.id);
      if (isEx(v) || hasD(v)) { if (!okEx(v)) return dg(EB, n.id); }
      else if (URL_RE.test(k) && v !== null && (!isS(v) || !isSafeUrl(v))) return dg('E_UNSAFE_URL', n.id);
    }
    if ((n.when !== U && (!isEx(n.when) || !okEx(n.when))) ||
        (n.bind !== U && (!isO(n.bind) || (n.bind.scope !== 'form' && n.bind.scope !== 'param' && n.bind.scope !== 'local') || !okP(n.bind.key, 4) || (n.bind.debounceMs !== U && (typeof n.bind.debounceMs !== 'number' || !Number.isFinite(n.bind.debounceMs) || n.bind.debounceMs < 0)))) ||
        (n.each !== U && (!isO(n.each) || validateKeys(n.each, EK) || !isEx(n.each.source) || !okEx(n.each.source) || (n.each.key !== U && !okP(n.each.key, 8)))) || (n.on !== U && !isO(n.on))) return dg(EB, n.id);
    if (n.each) { const te = okN(n.each.template, td + 1); if (te) return te; }
    if (td && n.children !== U) { if (!isA(n.children)) return dg(ED, n.id); for (const c of n.children) { const ce = okN(c, td + 1); if (ce) return ce; } }
    if (td && n.childIds !== U && (!isA(n.childIds) || !n.childIds.every(isValidNodeId))) return dg(ED, n.id);
    for (const [e, a] of O.entries(n.on ?? {})) {
      if (!e.startsWith('imp-') || !isO(a)) return dg(EB, n.id);
      if (own(a, 'open')) {
        if (validateKeys(a, OK) || !okMap(a.open)) return dg(isO(a.open) && hasProtoKey(a.open, 48) ? EP : EB, n.id);
        const oe = checkCapabilities(eff, ['ui.navigate']) ?? (typeof ctx.open !== 'function' ? EM : null);
        if (oe) return dg(oe, n.id);
      } else if (validateKeys(a, AK) || !isS(a.command) || !a.command || isProtoKey(a.command) || (a.args !== U && !okMap(a.args))) return dg(EB, n.id);
    }
    return null;
  };
  const putN = (n: UiNode, up?: 1): VerifyDiagnostic | null => {
    const e = okN(n); if (e) return e;
    if (n.children !== U && !isA(n.children)) return dg(ED, n.id);
    if (n.childIds !== U && (!isA(n.childIds) || !n.childIds.every(isValidNodeId))) return dg(ED, n.id);
    if (!up && own(nodes, n.id)) return dg('E_DUPLICATE_ID', n.id);
    if (!own(nodes, n.id) && O.keys(nodes).length >= maxN) return dg('E_MAX_NODES', n.id);
    const { children, ...rest } = n;
    if (children && children.some((c) => !isO(c) || !isValidNodeId(c.id))) return dg(ED, n.id);
    nodes[n.id] = children ? { ...rest, childIds: children.map((c) => c.id) } : rest;
    for (const c of children ?? []) { const ce = putN(c, up); if (ce) return ce; }
    return null;
  };
  const tD = (n?: UiNode): number => !n ? 0 : Math.max(n.each ? 1 + tD(n.each.template) : 0, ...(n.children?.map((c) => 1 + tD(c)) ?? [0]));
  const cD = (id: string, must?: 1): VerifyDiagnostic | null => {
    const [act, depth] = [new Set<string>(), dict<number>()];
    const step = (u: string, d: number): VerifyDiagnostic | null => {
      if (act.has(u)) return dg('E_CYCLE', u);
      if (d + tD(nodes[u]) > maxD) return dg('E_MAX_DEPTH', u);
      if ((depth[u] ?? 0) >= d) return null;
      depth[u] = d; act.add(u);
      for (const c of nodes[u]?.childIds ?? []) { const e = own(nodes, c) ? step(c, d + 1) : must ? dg('E_DANGLING_CHILD', c) : null; if (e) return e; }
      act.delete(u); return null;
    };
    return step(id, 1);
  };
  const bail = (d: VerifyDiagnostic): MountDocumentResult => (ac.abort(), { ok: false, diagnostics: [d] });
  if ((doc.form !== U && !isO(doc.form)) || (doc.params !== U && !isO(doc.params)) || (doc.queries !== U && !isO(doc.queries)) || (doc.commands !== U && !isA(doc.commands)) || (doc.nodes !== U && !isA(doc.nodes))) return bail(dg(ED));
  const fD = doc.form ?? dict<{ readonly default: JsonValue; readonly schema?: JsonSchema }>(), pD = doc.params ?? dict<{ readonly default: string; readonly url?: boolean }>();
  for (const [k, f] of O.entries(fD)) { if (!okP(k, 4)) return bail(dg(EB)); if (!isO(f) || !own(f, 'default') || f.default === U || validateKeys(f, FMK) || (f.schema !== U && !isO(f.schema))) return bail(dg(ED)); pP(form, k.split('.'), f.default); }
  for (const [k, p] of O.entries(pD)) { if (!okP(k, 4)) return bail(dg(EB)); if (!isO(p) || !isS(p.default) || validateKeys(p, PMK) || (p.url !== U && typeof p.url !== 'boolean')) return bail(dg(ED)); param[k] = p.default; }
  for (const [k, q] of O.entries(doc.queries ?? {})) { const e = putQ(k, q); if (e) return bail(dg(e)); }
  for (const c of doc.commands ?? []) { const e = putC(c); if (e) return bail(dg(e)); }
  for (const n of [...(doc.nodes ?? []), ...(isS(doc.root) ? [] : [doc.root])]) { const e = putN(n); if (e) return bail(e); }
  const de = own(nodes, rid) ? cD(rid, 1) : dg('E_DANGLING_CHILD', rid);
  if (de) return bail(de);

  type Up = (s: Record<string, unknown>) => void;
  const mD = Math.min(2048, maxN * 4), sync = (): void => { if (!ac.signal.aborted && rUps.length) { const cs = sc(); for (const f of rUps) f(cs); } };
  let [rac, rootEl, skT, domN, rUps, dirty] = [new AbortController(), null as HTMLElement | null, undefined as ReturnType<typeof setTimeout> | undefined, 0, [] as Up[], false];
  const setP = (el: HTMLElement, k: string, v: unknown, up?: 1): void => {
    if (v == null || v === false || (URL_RE.test(k) && (!isS(v) || !isSafeUrl(v)))) { if (up && el.getAttribute(k) !== null) el.removeAttribute(k); }
    else if (typeof v === 'object') { try { (el as unknown as Record<string, unknown>)[k] = v; } catch { /* ignore read-only DOM prop */ } }
    else { const sv = v === true ? '' : String(v); if (!up || el.getAttribute(k) !== sv) el.setAttribute(k, sv); }
  };
  const mk = (n: UiNode, s: Record<string, unknown>, d: number, ups: Up[]): HTMLElement => {
    domN++; const el = box.ownerDocument.createElement(n.tag), dp: [string, BindingExpr][] = [];
    el.setAttribute('data-node-id', n.id); if (n.slot) el.setAttribute('data-slot', n.slot); if (n.skeleton) el.setAttribute('data-skeleton', 'true');
    for (const [k, r] of O.entries(n.props ?? {})) if (isEx(r)) dp.push([k, r]); else setP(el, k, r);
    const ap = (cs: Record<string, unknown>, up?: 1): void => { if (n.when) el.hidden = el.inert = !evalBinding(n.when, cs); for (const [k, r] of dp) setP(el, k, evalBinding(r, cs), up); };
    ap(s); if (n.when || dp.length) ups.push((cs) => ap(cs, 1));
    if (n.bind) {
      const [b, kp] = [n.bind, n.bind.key.split('.')], isP = b.scope === 'param';
      const sg = b.scope === 'local' ? gState.local('persisted', `${did}:${b.key}`, b.default ?? null) : isP && own(pD, b.key) && pD[b.key]?.url ? gState.local('url', b.key, String(b.default ?? param[b.key] ?? '')) : null;
      const v = sg && !(eff.tainted && isP) ? sg.value : (b.scope === 'form' ? dig(form, kp) : own(param, b.key) ? param[b.key] : U) ?? b.default;
      if (isP && sg && v != null && param[b.key] !== String(v)) { param[b.key] = String(v); dirty = true; }
      if (v != null) el.setAttribute('value', String(v));
      let dbt: ReturnType<typeof setTimeout> | undefined;
      const apply = (nx: unknown): void => {
        if (b.scope === 'form') { const sh = own(fD, b.key) ? fD[b.key]?.schema : U; if (sh && validateJsonSchema(sh, nx)) return; pP(form, kp, nx); }
        else if (isP) { const sv = String(nx ?? ''); param[b.key] = sv; if (sg && !eff.tainted) sg.value = sv; }
        else if (sg && !eff.tainted) sg.value = nx as JsonValue; else return;
        sync();
      };
      if (b.debounceMs && b.debounceMs > 0) rac.signal.addEventListener('abort', () => clearTimeout(dbt), { once: true });
      el.addEventListener('imp-change', (e) => {
        const nx = e.target && e.target !== el ? U : scrub((e as CustomEvent).detail?.value, 8); if (nx === U) return;
        if (b.debounceMs && b.debounceMs > 0 && nx !== '') { clearTimeout(dbt); dbt = setTimeout(() => apply(nx), b.debounceMs); unref(dbt); } else { clearTimeout(dbt); apply(nx); }
      }, { signal: rac.signal });
    }
    for (const [en, a] of O.entries(n.on ?? {})) el.addEventListener(en, (e) => {
      const es = { ...s, ...sc(), event: sanitizeRecord((e as CustomEvent).detail) };
      if (a.open) {
        const it = !ac.signal.aborted && typeof ctx.open === 'function' && !checkCapabilities(eff, ['ui.navigate']) ? scrub(ev(a.open, es), 0, 1) as JsonObject | undefined : undefined;
        if (it) { try { void Promise.resolve(ctx.open!(it)).catch(() => {}); } catch { /* ignore host open throw */ } }
      } else if (a.command) void disp.dispatch(a.command, ev(a.args ?? {}, es) as Record<string, unknown>, { source: 'mount', target: el, manifest: eff, signal: ac.signal });
    }, { signal: rac.signal });
    if (d < maxD && domN < mD) {
      if (n.each) {
        const ea = n.each; let pv: unknown[] | null = null, eu: [unknown, Up[]][] = [], ee: HTMLElement[] = [], en = 0;
        const fill = (cs: Record<string, unknown>, up?: 1): void => {
          const raw = evalBinding(ea.source, cs), xs = isA(raw) ? raw.slice(0, Math.min(200, maxN)) : [];
          if (up && pv?.length === xs.length && pv.every((x, i) => x === xs[i])) { const b0 = domN; for (const [it, iu] of eu) { const is = { ...cs, item: it }; for (const f of iu) f(is); } en += domN - b0; return; }
          for (const k of ee) k.remove(); domN -= en; const b0 = domN; ee = []; eu = []; pv = xs;
          for (const it of xs) { if (domN >= mD) break; const iu: Up[] = [], k = mk(ea.template, { ...cs, item: it }, d + 1, iu); ee.push(k); eu.push([it, iu]); el.appendChild(k); }
          en = domN - b0;
        };
        fill(s); ups.push((cs) => fill(cs, 1));
      } else for (const c of n.children ?? (n.childIds ?? []).flatMap((i) => own(nodes, i) ? [nodes[i]!] : [])) { if (domN >= mD) break; el.appendChild(mk(c, s, d + 1, ups)); }
    }
    return el;
  };
  const uS = (): void => { for (const k of O.keys(nodes)) if (nodes[k]!.skeleton) nodes[k] = { ...nodes[k]!, skeleton: false }; draw(); };
  const draw = (): void => {
    if (ac.signal.aborted || !own(nodes, rid)) return;
    rac.abort(); rac = new AbortController(); domN = 0; rUps = []; dirty = false; rootEl = mk(nodes[rid]!, sc(), 1, rUps); if (dirty) sync(); box.replaceChildren(rootEl);
    if (skT === U && O.keys(nodes).some((k) => nodes[k]!.skeleton)) { skT = setTimeout(() => { skT = undefined; uS(); }, 30_000); unref(skT); }
  };
  const stop = (): void => { clearTimeout(skT); skT = undefined; rac.abort(); ac.abort(); box.replaceChildren(); };
  ready = true;
  if (ctx.signal.aborted) stop(); else { draw(); ctx.signal.addEventListener('abort', stop, { once: true }); }
  return {
    ok: true, get root() { return rootEl!; },
    applyPatch(ps) {
      if (ac.signal.aborted) return [dg(EM)];
      const out: VerifyDiagnostic[] = [];
      for (const raw of (isA(ps) ? ps : [ps]) as readonly UiPatch[]) {
        if (!isO(raw) || hasProtoKey(raw, 48)) { out.push(dg(EP)); continue; }
        const p: UiPatch = raw;
        if (p.op === 'doc.init') {
          if (!isValidDocId(p.id) || !isValidNodeId(p.rootId) || (p.title !== U && !isS(p.title)) || (p.capabilities !== U && !isValidManifest(p.capabilities))) out.push(dg(ED));
          else { did = p.id; ttl = p.title; rid = p.rootId; if (p.capabilities) eff = intersectManifests(eff, p.capabilities); }
        }
        else if (p.op === 'query.set') { const e = putQ(p.name, p.spec); if (e) out.push(dg(e)); else draw(); }
        else if (p.op === 'form.set') {
          if (!okP(p.key, 4) || scrub(p.value, 8) === U) out.push(dg(EB));
          else { const sh = own(fD, p.key) ? fD[p.key]?.schema : undefined; if (sh && validateJsonSchema(sh, p.value)) out.push(dg(EB)); else { pP(form, p.key.split('.'), p.value); draw(); } }
        }
        else if (p.op === 'command.upsert') { const e = putC(p.command); if (e) out.push(dg(e)); }
        else if (p.op === 'node.upsert') {
          const snap = Object.assign(dict<UiNode>(), nodes);
          const e = putN(p.node, 1) ?? (own(nodes, rid) ? cD(rid) : null);
          if (e) { for (const k of O.keys(nodes)) delete nodes[k]; Object.assign(nodes, snap); out.push(e); } else draw();
        }
        else if (p.op === 'node.props') {
          if (!isValidNodeId(p.id) || !own(nodes, p.id) || !isO(p.props)) { out.push(dg(ED, isS(p.id) ? p.id : undefined)); continue; }
          const nx = { ...nodes[p.id]!.props };
          for (const [k, v] of O.entries(p.props)) if (v === null) delete nx[k]; else if (v !== U) nx[k] = v;
          const u = { ...nodes[p.id]!, props: nx }; const e = okN(u); if (e) out.push(e); else { nodes[p.id] = u; draw(); }
        }
        else if (p.op === 'node.children') {
          if (!isValidNodeId(p.id) || !own(nodes, p.id) || !isA(p.childIds) || !p.childIds.every(isValidNodeId)) { out.push(dg(ED, isS(p.id) ? p.id : undefined)); continue; }
          const pv = nodes[p.id]!; nodes[p.id] = { ...pv, childIds: [...p.childIds] };
          const e = own(nodes, rid) ? cD(rid) : null; if (e) { nodes[p.id] = pv; out.push(e); } else draw();
        }
        else if (p.op === 'node.remove') {
          if (!isValidNodeId(p.id) || p.id === rid || !own(nodes, p.id)) out.push(dg(ED, isS(p.id) ? p.id : undefined));
          else { delete nodes[p.id]; draw(); }
        }
        else if (p.op === 'doc.commit') { const e = own(nodes, rid) ? cD(rid, 1) : dg('E_DANGLING_CHILD', rid); if (e) out.push(e); else { clearTimeout(skT); skT = undefined; uS(); } }
        else if (p.op === 'doc.error') out.push({ code: ED, message: isS(p.message) ? p.message : ED, ...(isS(p.nodeId) ? { nodeId: p.nodeId } : {}) });
        else out.push(dg(ED));
      }
      return out;
    },
    snapshot: () => ({ schemaVersion: 1, id: did, ...(ttl !== U ? { title: ttl } : {}), root: rid, nodes: O.keys(nodes).map((k) => ({ ...nodes[k]! })) }),
  };
}

export async function mountContribution(spec: ContributionSpec, host: ContributionHost): Promise<MountedContribution> {
  if (!isO(spec) || !isS(spec.id) || !isO(spec.manifest) || typeof spec.mount !== 'function') throw new MountError(ED);
  if (isProtoKey(spec.id) || hasProtoKey(spec.manifest)) throw new MountError(EP);
  if (!isValidDocId(spec.id) || !isValidManifest(spec.manifest)) throw new MountError(ED, spec.id);
  if (host.signal.aborted) throw new MountError(EM, 'aborted');
  const trust = spec.trust ?? 'sandboxed';
  if (trust !== 'first-party' && trust !== 'sandboxed') throw new MountError(EC, spec.id);
  if (trust === 'first-party' && host.allowFirstParty === false) throw new MountError(EC, spec.id);
  const sm = spec.manifest;
  const hW = (a?: readonly string[]): boolean => Boolean(a?.some((s) => s === '*' || s.endsWith(':*')));
  if (trust === 'sandboxed' && (sm.capabilities.some((c) => !isValidCapability(c) || /^(?:agent\.spawn|shell|plugin\.action)$|:\*$/.test(c) || (c === 'state.read' && !sm.reads?.length) || (c === 'state.write' && !sm.writes?.length)) || hW(sm.reads) || hW(sm.writes))) throw new MountError(EC, spec.id);
  const [ceil, rQ] = [host.hostManifest ?? FIRST_PARTY_MANIFEST, spec.requiredCapabilities ?? []];
  const base = intersectManifests(ceil, sm);
  const ge = checkManifestCeiling(ceil, sm) ?? checkCapabilities(ceil, rQ) ?? checkCapabilities(base, rQ);
  if (ge) throw new MountError(ge, spec.id);
  const pT = Boolean(host.tainted || base.tainted);
  let [tainted, on, clean] = [pT, true, undefined as (() => void) | undefined];
  const [ac, els, disp, drv] = [new AbortController(), new Set<HTMLElement>(), host.dispatcher ?? defaultDispatcher, host.drivables ?? defaultDrivableRegistry];
  const mf = (): CapabilityManifest => tainted ? freezeManifest({ ...base, tainted: true }) : base;
  const gate = (cs: readonly Capability[], d?: DoorClass): void => { const e = checkCapabilities(mf(), cs, d); if (e) throw new MountError(e, spec.id); };
  const rC = (): void => { const fn = clean; clean = undefined; try { fn?.(); } catch (e) { host.onError?.(e, spec.id); } };
  const unmount = (): void => {
    if (!on) { rC(); return; }
    on = false; host.signal.removeEventListener('abort', unmount); ac.abort();
    els.forEach((e) => e.remove()); els.clear(); rC(); host.webmcp?.refresh();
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
        if (b.command !== null && isProtoKey(b.command)) throw new MountError(EP, b.command);
        if (!host.keys) throw new MountError(EC, spec.id);
        if (tainted && b.command !== null && (disp.getDoor(b.command) ?? 'two-way') !== 'read') throw new MountError(ET, b.command);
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
      setTainted(v) { const nx = Boolean(v || pT); tainted = nx; els.forEach((e) => nx ? e.setAttribute('data-tainted', 'true') : e.removeAttribute('data-tainted')); host.webmcp?.refresh(); },
      unmount,
    };
  } catch (e) {
    unmount(); host.onError?.(e, spec.id);
    throw e instanceof MountError ? e : new MountError(EM, e instanceof Error ? e.message : String(e));
  }
}
