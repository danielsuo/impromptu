// Fail-closed Unified Blocks plugin provenance/block gate & `<imp-frame>` host (specs/blocks.md, OD-5(A)).
import type { ImpClient } from '@imp/core/host/client';
import type { JsonSchema } from '@imp/core/dispatch';
import { type Capability, type CapabilityManifest, type DoorClass, clampTaintedManifest, isReadOnlyCapability } from '@imp/core/doors';
import {
  type JsonObject,
  type JsonValue,
  type UiDocument,
  type UiNode,
  freezeManifest,
  hasProtoKey,
  isPlainObject,
  isProtoKey,
  isValidCapability,
  isValidDocId,
  sanitizeRecord,
  validateKeys,
} from '@imp/core/mount';
import {
  type RegisterWidgetOptions,
  type SandboxFrameFactory,
  type SandboxFrameRequest,
  WidgetError,
  type WidgetManifest,
  type WidgetRecord,
  type WidgetRegistry,
  type WidgetTrust,
} from '@imp/core/widgets';
import type {
  FramePresencePayload,
  FrameSendRequest,
  VerifiedFrameDownload,
  WidgetCapability,
} from '@imp/core/transports/frame';
const frz = Object.freeze, isA = Array.isArray, isS = (v: unknown): v is string => typeof v === 'string',
  isValidWidgetCapability = (c: unknown): c is WidgetCapability =>
    isS(c) && /^widget\.(?:send|download|(?:state\.(?:read|write)|presence):(?:\*|[\w.-]{1,128}))$/.test(c) && !/__proto__|prototype/.test(c),
  isReadOnlyWidgetCapability = (c: string): boolean => c.startsWith('widget.state.read:') && !c.endsWith(':*') && isValidWidgetCapability(c),
  wErr = (c: ConstructorParameters<typeof WidgetError>[0], m: string): never => { throw new WidgetError(c, m); },
  clampCaps = (caps: CapabilityManifest, tainted: boolean): CapabilityManifest => tainted ? freezeManifest(clampTaintedManifest({ ...caps, tainted: true })) : caps;
import type {
  FrameChordEventDetail,
  FrameCommandDoor,
  FrameCommitPolicy,
  FrameHostBridge,
  FrameTrustRing,
  ImpFrame,
} from '@imp/components/frame';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';

const IMP_FRAME_TAG = 'imp-frame';
let frameModPromise: Promise<unknown> | null = null;

/** Lazily loads `@imp/components/frame` only when a sandboxed `<imp-frame>` is actually mounted. */
export function ensureFrameComponentDefined(): Promise<void> {
  if (typeof customElements === 'undefined' || customElements.get(IMP_FRAME_TAG)) {
    return Promise.resolve();
  }
  const p = (frameModPromise ??= import('@imp/components/frame').catch((err: unknown) => {
    if (frameModPromise === p) frameModPromise = null;
    throw err;
  }));
  return p.then(() => undefined);
}

export type PluginTrustRing = 'ring1a' | 'ring1b' | 'ring2' | 'ring3a' | 'ring3b';
export type BlockOfflineMode = 'interactive' | 'snapshot' | 'online_only';

export const PARADIGM_MODULE_V1 = 'imp.module@1';
export const PARADIGM_FRAME_V1 = 'imp.frame@1';
export const PARADIGM_MCP_APP = 'mcp.app@2026-01-26';
export const PARADIGM_DOC_V1 = 'imp.doc@1';
export const PARADIGM_VIEW_V1 = 'imp.view@1';
export const PARADIGM_MARKDOWN_V1 = 'imp.markdown@1';
export const PARADIGM_A2UI_V1 = 'a2ui@1';
export const MAX_BLOCKS_PER_PLUGIN = 64;

export interface BlockRepresentationOffer {
  readonly paradigm: string;
  readonly minVersion: number;
  readonly maxVersion: number;
  readonly offline: BlockOfflineMode;
  readonly entry?: string;
  readonly specRef?: string;
  readonly resourceUri?: string;
  readonly requiredFeatures?: readonly string[];
  readonly optionalFeatures?: readonly string[];
  readonly catalogIds?: readonly string[];
  readonly displayModes?: readonly string[];
  readonly sizeSlots?: readonly string[];
}

export interface BlockKindDescriptor {
  readonly kind: string;
  readonly title: string;
  readonly description?: string;
  readonly icon?: string;
  readonly capabilities: CapabilityManifest;
  readonly paramsSchema?: JsonSchema;
  readonly representations: readonly BlockRepresentationOffer[];
}

export interface PluginProvenanceEntry {
  readonly name: string;
  readonly sha16?: string;
  readonly trust?: WidgetTrust;
  readonly ring?: PluginTrustRing;
  readonly tainted?: boolean;
  readonly emitAllow?: readonly string[];
  readonly entryUrl?: string;
  readonly bootUrl?: string;
  readonly styleUrls?: readonly string[];
  readonly styleBundleUrl?: string;
  readonly assetUrls?: readonly string[];
  readonly blocks?: readonly BlockKindDescriptor[];
}

export interface PluginAssetRecord {
  readonly name: string;
  readonly sha16: string;
  readonly trust: WidgetTrust;
  readonly ring: PluginTrustRing;
  readonly tainted: boolean;
  readonly emitAllow?: readonly string[];
}

export interface ResolveFrameSrcUrlOptions {
  readonly kind: string;
  readonly entry: string;
  readonly basePath?: string;
  readonly boundPlugin?: PluginAssetRecord;
  readonly pluginsByPrefix?: ReadonlyMap<string, PluginAssetRecord>;
  readonly userAssetsSha16?: string;
}

export interface ParsePluginBlocksOptions {
  readonly firstParty: boolean;
  readonly ring?: PluginTrustRing;
  readonly tainted?: boolean;
}

export interface WorkbenchFrameHostOptions {
  readonly document: Document;
  readonly client: ImpClient;
  readonly basePath?: string;
  readonly signal: AbortSignal;
  readonly getRegistry: () => WidgetRegistry;
  readonly getBridge: (kind?: string) => FrameHostBridge;
  readonly isOffline: () => boolean;
  readonly userAssetsSha16?: string;
  readonly offlineDescription?: string;
  readonly onFrameChord?: (detail: FrameChordEventDetail, frame: ImpFrame) => void;
  readonly onBlockRegistered?: (kind: string, record: WidgetRecord, signal: AbortSignal) => void | (() => void);
  readonly onSend?: (req: FrameSendRequest, signal: AbortSignal) => Promise<unknown> | unknown;
  readonly onDownload?: (req: VerifiedFrameDownload, signal: AbortSignal) => Promise<boolean> | boolean;
  readonly onPresence?: (req: FramePresencePayload, signal: AbortSignal) => Promise<void> | void;
  readonly onError?: (message: string) => void;
}

export interface WorkbenchFrameHost {
  readonly frameFactory: SandboxFrameFactory;
  resolveFrameSrcUrl(kind: string, entry: string): string;
  registerSandboxedWidget(manifest: WidgetManifest, opts?: Partial<RegisterWidgetOptions>): void;
  reconcileManifest(entries: readonly PluginProvenanceEntry[], disabled?: readonly string[]): Promise<void>;
  reconcileDisabled(disabled: readonly string[]): void;
  managedBlockKinds(): readonly string[];
  getPluginRecord(nameOrPrefix: string): PluginAssetRecord | undefined;
  dispose(): void;
}

const PLUGIN_NAME_RE = /^[a-z0-9][\w-]{0,63}$/i;
const SHA16_RE = /^[0-9a-f]{16}$/;
const HEX128_RE = /^[0-9a-f]{32}$/;
const BLOCK_KIND_RE = /^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$/;
const SLUG32_RE = /^[a-z][a-z0-9_-]{0,31}$/;
const PARADIGM_VER_RE = /^[a-z0-9](?:[a-z0-9.-]{0,30}[a-z0-9])?$/;
const REL_SEG_RE = /^[\w.-]+$/;
const MODULE_EXT_RE = /\.m?js$/;
const EXEC_EXT_RE = /\.(?:[cm]?js|wasm|css|html?)$/i;
const CTRL_RE = /[\x00-\x1f\x7f]/;
const TOKEN_RE = /^[\w.:-]{1,128}$/;
const FORBIDDEN_SANDBOX_CAP_RE = /^(?:agent\.spawn|shell|plugin\.action)$|:\*$/;
const CAP_MANIFEST_KEYS: ReadonlySet<string> = new Set(['capabilities', 'reads', 'writes', 'tainted']);
const DECLARATIVE_PARADIGMS: ReadonlySet<string> = new Set([
  PARADIGM_DOC_V1,
  PARADIGM_VIEW_V1,
  PARADIGM_MARKDOWN_V1,
  PARADIGM_A2UI_V1,
]);
const DEFAULT_OFFLINE_DESC = 'This sandboxed block loads when your connection is restored.';

const isFpRing = (v: unknown): v is 'ring1a' | 'ring1b' => v === 'ring1a' || v === 'ring1b',
  isSbxRing = (v: unknown): v is 'ring2' | 'ring3a' | 'ring3b' => v === 'ring2' || v === 'ring3a' || v === 'ring3b';
export const isPluginTrustRing = (v: unknown): v is PluginTrustRing => isFpRing(v) || isSbxRing(v);
export const isPluginSha16 = (v: unknown): v is string => isS(v) && SHA16_RE.test(v);
export const isValidPluginIdent = (v: unknown): v is string => isS(v) && PLUGIN_NAME_RE.test(v) && !isProtoKey(v);
export const pluginBlockPrefix = (pluginName: string): string => pluginName.trim().toLowerCase().replace(/-/g, '_');

/**
 * Strict G1 main-frame boundary predicate (`specs/blocks.md` §6.1, `OD-5(A)`):
 * returns `true` iff server-stamped provenance is compiled-in Ring 1 (`first-party` + `ring1a|ring1b`, untainted).
 */
export const isFirstPartyPluginEntry = (e: Pick<PluginProvenanceEntry, 'trust' | 'ring' | 'tainted'> | null | undefined): boolean =>
  Boolean(e && e.trust === 'first-party' && isFpRing(e.ring) && e.tainted !== true);

/** Returns `true` iff server-stamped provenance is a valid non-1P sandboxed ring (`ring2|ring3a|ring3b`). */
export const isSandboxedPluginEntry = (e: Pick<PluginProvenanceEntry, 'trust' | 'ring' | 'tainted'> | null | undefined): boolean =>
  Boolean(e && e.trust === 'sandboxed' && isSbxRing(e.ring));

/** Returns `true` when an entry is Ring 3b or carries server-stamped `tainted: true`. */
export const isTaintedPluginEntry = (e: Pick<PluginProvenanceEntry, 'ring' | 'tainted'> | null | undefined): boolean =>
  Boolean(e && (e.ring === 'ring3b' || e.tainted === true));

export const isDeclarativeBlockParadigm = (paradigm: string): boolean => DECLARATIVE_PARADIGMS.has(paradigm);

export function isValidBlockKind(kind: unknown): kind is string {
  if (!isS(kind) || !BLOCK_KIND_RE.test(kind) || isProtoKey(kind)) return false;
  const dot = kind.indexOf('.');
  return dot > 0 && !isProtoKey(kind.slice(0, dot)) && !isProtoKey(kind.slice(dot + 1));
}

export function isValidBlockRelPath(raw: unknown): raw is string {
  return isS(raw) && raw.length <= 256
    && raw.split('/').every((s) => !s.startsWith('.') && !isProtoKey(s) && REL_SEG_RE.test(s));
}

const isModuleRelPath = (raw: unknown): raw is string =>
    isValidBlockRelPath(raw) && MODULE_EXT_RE.test(raw) && !HEX128_RE.test(raw.split('/', 1)[0] ?? ''),
  isSpecRelPath = (raw: unknown): raw is string => isValidBlockRelPath(raw) && !EXEC_EXT_RE.test(raw);

function isValidParadigmId(raw: unknown): raw is string {
  if (!isS(raw) || !raw || raw.length > 96) return false;
  const at = raw.indexOf('@');
  if (at <= 0 || at !== raw.lastIndexOf('@')) return false;
  const ver = raw.slice(at + 1);
  return PARADIGM_VER_RE.test(ver) && !ver.includes('..') && raw.slice(0, at).split('.').every((seg) => SLUG32_RE.test(seg) && !isProtoKey(seg));
}

function isValidResourceUri(raw: unknown): raw is string {
  if (!isS(raw) || raw.length > 512 || !raw.startsWith('ui://')) return false;
  const rest = raw.slice(5);
  if (!rest || /[^\x21-\x7e]|\\/.test(rest)) return false;
  const pathPart = rest.split(/[?#]/, 1)[0] ?? '';
  return Boolean(pathPart && !/%2[ef]|%5c/i.test(pathPart) && pathPart.split('/').every((s) => s !== '.' && s !== '..'));
}

const isBlockOfflineMode = (raw: unknown): raw is BlockOfflineMode => raw === 'interactive' || raw === 'snapshot' || raw === 'online_only';

function normalizeBasePath(raw?: string): string {
  const t = (raw ?? '').trim().replace(/\/+$/, '');
  if (!t) return '';
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(t)) {
    try { const p = new URL(t).pathname.replace(/\/+$/, ''); return p === '/' ? '' : p; } catch { return ''; }
  }
  return t.startsWith('/') ? t : `/${t}`;
}

const parseTokenList = (raw: unknown): readonly string[] | undefined =>
  isA(raw) && raw.length && raw.every((x) => isS(x) && TOKEN_RE.test(x) && !isProtoKey(x)) ? frz([...raw]) : undefined;

const isWildcardScope = (scope: string): boolean => scope === '*' || scope.endsWith(':*'),
  okSegs = (s: string): boolean => s.split(/[:.]/).every((seg) => Boolean(seg) && !isProtoKey(seg) && !CTRL_RE.test(seg));

function isValidScopeToken(scope: unknown): scope is string {
  if (!isS(scope) || !scope || scope.length > 98 || isProtoKey(scope)) return false;
  if (scope === '*') return true;
  const body = scope.endsWith(':*') ? scope.slice(0, -2) : scope;
  return body.length > 0 && body.length <= 96 && okSegs(body);
}

export function parseBlockCapabilityManifest(
  raw: unknown,
  opts: { readonly firstParty: boolean; readonly forceTainted: boolean },
): CapabilityManifest | null {
  if (raw === undefined) return freezeManifest({ capabilities: [], ...(opts.forceTainted ? { tainted: true } : {}) });
  if (!isPlainObject(raw) || validateKeys(raw, CAP_MANIFEST_KEYS) || !isA(raw['capabilities'])) return null;
  if (raw['tainted'] !== undefined && typeof raw['tainted'] !== 'boolean') return null;
  const tainted = opts.forceTainted || raw['tainted'] === true;
  const parseScopes = (k: string): string[] | undefined | null => {
    const v = raw[k];
    if (v === undefined) return undefined;
    if (!isA(v) || !v.every(isValidScopeToken) || (!opts.firstParty && v.some(isWildcardScope))) return null;
    return [...v];
  };
  const reads = parseScopes('reads'), writes = tainted ? undefined : parseScopes('writes');
  if (reads === null || writes === null) return null;
  const caps: Capability[] = [];
  for (const c of raw['capabilities']) {
    const isStd = isValidCapability(c), isWgt = !isStd && isValidWidgetCapability(c);
    if (!isStd && !isWgt) return null;
    if (tainted && !(isStd ? isReadOnlyCapability(c) : isReadOnlyWidgetCapability(c))) continue;
    if (!opts.firstParty && FORBIDDEN_SANDBOX_CAP_RE.test(c)) return null;
    caps.push(c as Capability);
  }
  if (!opts.firstParty && ((caps.includes('state.read') && !reads?.length) || (!tainted && caps.includes('state.write') && !writes?.length))) return null;
  const base: CapabilityManifest = {
    capabilities: caps,
    ...(reads?.length ? { reads } : {}),
    ...(!tainted && writes?.length ? { writes } : {}),
    ...(tainted ? { tainted: true } : {}),
  };
  return freezeManifest(tainted ? clampTaintedManifest(base) : base);
}

/**
 * Resolves the validated Stage-A capability manifest for a `mode = "frame"` page
 * whose `frameUrl` matches one of its owning plugin's `imp.frame@1` block entries.
 * Clamped strictly by plugin/block provenance taint (never agent turn taint).
 */
export function resolveFramePageCapabilities(
  entry: PluginProvenanceEntry | undefined,
  frameUrl: string,
): CapabilityManifest | undefined {
  if (!entry?.blocks?.length || !frameUrl) return undefined;
  const fp = isFirstPartyPluginEntry(entry);
  if (!fp && !isSandboxedPluginEntry(entry)) return undefined;
  const forceTainted = !fp && isTaintedPluginEntry(entry);
  const path = frameUrl.split(/[?#]/, 1)[0] ?? '';
  const pfx = `${pluginBlockPrefix(entry.name)}.`;
  const base = entry.sha16 ? `/${entry.name}/${entry.sha16}/` : '/';
  for (const blk of entry.blocks) {
    if (!blk.kind.startsWith(pfx)) continue;
    const hit = blk.representations.some(
      (r) => r.paradigm === PARADIGM_FRAME_V1 && r.entry && path.endsWith(`${base}${r.entry}`),
    );
    if (hit) return parseBlockCapabilityManifest(blk.capabilities, { firstParty: fp, forceTainted }) ?? undefined;
  }
  return undefined;
}

/** Validates optional server-stamped `emit_allow` patterns scoped to `pluginName`'s namespace (fail-closed). */
export function parsePluginEmitAllow(raw: unknown, pluginName: string): readonly string[] | undefined {
  if (!isA(raw) || !raw.length || raw.length > 64 || !isValidPluginIdent(pluginName)) return;
  const ns = pluginBlockPrefix(pluginName), ib = `inbox:${ns}:`;
  return raw.every((x) => isS(x) && x.length <= 128 && x === x.trim() && okSegs(x)
    && (x === ns || x.startsWith(`${ns}.`) || x.startsWith(ib))
    && (x.startsWith(ib) ? x === `${ib}*` || /^[a-z0-9][\w.-]{0,127}$/i.test(x.slice(ib.length))
      : !x.includes('*') || (x.endsWith('.*') && /^[a-z0-9][\w.-]{0,63}$/i.test(x.slice(0, -2)))))
    ? frz([...new Set(raw)]) : undefined;
}

/** Derives a frozen `FrameCommitPolicy` strictly from server-stamped provenance & validated capabilities. */
export function resolveFrameCommitPolicy(
  entry: Pick<PluginProvenanceEntry, 'name' | 'trust' | 'ring' | 'tainted' | 'emitAllow'> | undefined,
  caps?: CapabilityManifest,
  fallbackKind?: string,
): FrameCommitPolicy {
  const fp = isFirstPartyPluginEntry(entry),
    name = (fp || isSandboxedPluginEntry(entry)) && entry && isValidPluginIdent(entry.name) ? entry.name : '',
    namespace = pluginBlockPrefix(name || (fallbackKind?.split('.', 1)[0] ?? '')),
    tainted = !name || (!fp && isTaintedPluginEntry(entry)) || !caps || caps.tainted === true,
    ring: FrameTrustRing = tainted ? 'ring3b' : entry!.ring!,
    emitAllow = tainted ? undefined : parsePluginEmitAllow(entry?.emitAllow, name);
  return frz<FrameCommitPolicy>({ ring, namespace, ...(name && { packageName: name }), ...(emitAllow && { emitAllow }) });
}

/** Normalizes the host's authenticated `human:<id>` approver; never falls back past a non-human principal. */
export function resolveFrameApprover(principal?: string | null, userName?: string | null): `human:${string}` | undefined {
  const raw = principal?.trim() || userName?.trim() || '', p = raw.includes(':') ? raw : `human:${raw}`;
  return raw && /^human:[\w.-]{1,128}$/.test(p) && okSegs(p) ? p as `human:${string}` : undefined;
}

/** Maps two optional host `DoorClass` values to their strictest `FrameCommandDoor` (or `undefined` if unknown). */
export function resolveFrameDoor(a?: DoorClass, b?: DoorClass): FrameCommandDoor | undefined {
  const ds = ['read', 'two-way', 'one-way'];
  return ds[Math.max(ds.indexOf(a!), ds.indexOf(b!))]?.replace('-', '_') as FrameCommandDoor | undefined;
}

function isNonFirstPartyParadigmAllowed(
  paradigm: string,
  ring: PluginTrustRing | undefined,
  tainted: boolean,
): boolean {
  return !paradigm.startsWith('imp.module@') && (tainted || ring === 'ring3b'
    ? isDeclarativeBlockParadigm(paradigm)
    : (ring === 'ring2' || ring === 'ring3a') && (isDeclarativeBlockParadigm(paradigm) || paradigm === PARADIGM_FRAME_V1 || paradigm === PARADIGM_MCP_APP));
}

const REP_LIST_MAP = [['optionalFeatures', 'optional_features'], ['catalogIds', 'catalog_ids'], ['displayModes', 'display_modes'], ['sizeSlots', 'size_slots']] as const,
  REP_MAP = [['entry', 'entry'], ['specRef', 'spec_ref'], ['resourceUri', 'resource_uri'], ['requiredFeatures', 'required_features'], ...REP_LIST_MAP] as const;

function parseRepresentationOffer(
  raw: unknown,
  opts: { readonly firstParty: boolean; readonly ring?: PluginTrustRing; readonly tainted: boolean },
): BlockRepresentationOffer | null {
  if (!isPlainObject(raw)) return null;
  const paradigm = raw['paradigm'], minVersion = raw['min_version'] as number, maxVersion = raw['max_version'] as number, offline = raw['offline'];
  if (!isValidParadigmId(paradigm) || !Number.isSafeInteger(minVersion) || !Number.isSafeInteger(maxVersion) || minVersion < 1 || minVersion > maxVersion || !isBlockOfflineMode(offline)) return null;
  if (!opts.firstParty && !isNonFirstPartyParadigmAllowed(paradigm, opts.ring, opts.tainted)) return null;
  if ((paradigm === PARADIGM_FRAME_V1 || paradigm === PARADIGM_MCP_APP) && offline !== 'online_only') return null;
  const optChk = (v: unknown, fn: (x: unknown) => boolean): string | null | undefined => v === undefined ? undefined : fn(v) ? v as string : null,
    entry = optChk(raw['entry'], isValidBlockRelPath),
    specRef = optChk(raw['spec_ref'], isSpecRelPath),
    resourceUri = optChk(raw['resource_uri'], isValidResourceUri);
  if (entry === null || specRef === null || resourceUri === null || (paradigm === PARADIGM_FRAME_V1 && !isModuleRelPath(entry))) return null;
  const requiredFeatures = parseTokenList(raw['required_features']);
  if (isA(raw['required_features']) && raw['required_features'].length && !requiredFeatures) return null;
  const o: Record<string, unknown> = { paradigm, minVersion, maxVersion, offline, ...(entry && { entry }), ...(specRef && { specRef }), ...(resourceUri && { resourceUri }), ...(requiredFeatures && { requiredFeatures }) };
  for (const [k, wk] of REP_LIST_MAP) { const v = parseTokenList(raw[wk]); if (v) o[k] = v; }
  return frz(o) as unknown as BlockRepresentationOffer;
}

const optStr = (v: unknown, max: number): string | undefined | null =>
  v === undefined ? undefined : !isS(v) || v.length > max || CTRL_RE.test(v) ? null : (v.trim() || undefined);

export function parsePluginBlocks(
  raw: unknown,
  pluginName: string,
  opts: ParsePluginBlocksOptions,
): readonly BlockKindDescriptor[] {
  if (!isA(raw) || !isValidPluginIdent(pluginName) || (!opts.firstParty && !isSbxRing(opts.ring))) return frz([]);
  const ownedPrefix = `${pluginBlockPrefix(pluginName)}.`, forceTainted = !opts.firstParty && isTaintedPluginEntry(opts);
  const out: BlockKindDescriptor[] = [], seen = new Set<string>();
  for (const item of raw) {
    if (out.length >= MAX_BLOCKS_PER_PLUGIN) break;
    if (!isPlainObject(item)) continue;
    const kind = item['kind'], title = optStr(item['title'], 160);
    if (!isValidBlockKind(kind) || seen.has(kind) || (!opts.firstParty && !kind.startsWith(ownedPrefix)) || !title) continue;
    const description = optStr(item['description'], 512), icon = optStr(item['icon'], 64);
    if (description === null || icon === null) continue;
    let paramsSchema: JsonSchema | undefined;
    if (item['params_schema'] !== undefined) {
      if (!isPlainObject(item['params_schema']) || hasProtoKey(item['params_schema'])) continue;
      const clean = sanitizeRecord(item['params_schema']);
      if (!clean) continue;
      paramsSchema = frz(clean) as unknown as JsonSchema;
    }
    const capabilities = parseBlockCapabilityManifest(item['capabilities'], { firstParty: opts.firstParty, forceTainted });
    if (!capabilities) continue;
    const blockTainted = forceTainted || capabilities.tainted === true, rawReps = isA(item['representations']) ? item['representations'] : [], reps: BlockRepresentationOffer[] = [];
    for (const r of rawReps) {
      const offer = parseRepresentationOffer(r, { firstParty: opts.firstParty, ...(opts.ring ? { ring: opts.ring } : {}), tainted: blockTainted });
      if (offer) reps.push(offer);
    }
    if (rawReps.length > 0 && reps.length === 0) continue;
    seen.add(kind);
    out.push(frz<BlockKindDescriptor>({
      kind, title, ...(description && { description }), ...(icon && { icon }),
      capabilities, ...(paramsSchema && { paramsSchema }), representations: frz(reps),
    }));
  }
  return frz(out);
}

/** Serializes parsed `BlockKindDescriptor[]` back into canonical `/api/mvp/plugins` wire JSON for offline cache parity. */
export function serializePluginBlocksForCache(blocks: readonly BlockKindDescriptor[]): JsonValue {
  return blocks.map((b) => ({
    kind: b.kind, title: b.title, ...(b.description !== undefined && { description: b.description }), ...(b.icon !== undefined && { icon: b.icon }),
    capabilities: { capabilities: [...b.capabilities.capabilities], ...(b.capabilities.reads && { reads: [...b.capabilities.reads] }), ...(b.capabilities.writes && { writes: [...b.capabilities.writes] }), ...(b.capabilities.tainted !== undefined && { tainted: b.capabilities.tainted }) },
    ...(b.paramsSchema !== undefined && { params_schema: b.paramsSchema }),
    representations: b.representations.map((r) => {
      const o: Record<string, unknown> = { paradigm: r.paradigm, min_version: r.minVersion, max_version: r.maxVersion, offline: r.offline };
      for (const [k, wk] of REP_MAP) if (r[k] !== undefined) o[wk] = isA(r[k]) ? [...(r[k] as readonly string[])] : r[k];
      return o;
    }),
  })) as unknown as JsonValue;
}

/**
 * Filters a non-1P plugin's `assetUrls` so only confined, non-executable declarative `spec_ref`
 * assets owned by `<basePath>/plugin-assets/<name>/<sha16>/` may enter SW / native precache (`G1`).
 */
export function filterSandboxedPrecacheUrls(
  entry: Pick<PluginProvenanceEntry, 'name' | 'sha16' | 'blocks'>,
  urls: readonly string[] | undefined,
  basePath = '',
): readonly string[] {
  if (!urls?.length || !isValidPluginIdent(entry.name) || !isPluginSha16(entry.sha16) || !entry.blocks?.length) return frz([]);
  const allowed = new Set<string>(), pfx = `${normalizeBasePath(basePath)}/plugin-assets/${entry.name}/${entry.sha16}/`;
  for (const blk of entry.blocks) for (const rep of blk.representations) if (isDeclarativeBlockParadigm(rep.paradigm) && rep.specRef && !EXEC_EXT_RE.test(rep.specRef)) allowed.add(`${pfx}${rep.specRef}`);
  return allowed.size ? frz([...new Set(urls.filter((r) => isS(r) && allowed.has(r)))]) : frz([]);
}

/**
 * Resolves a sandboxed frame widget's `entry` into an uncapped immutable
 * `<basePath>/plugin-assets/<plugin>/<sha16>/<rel>` or `<basePath>/user-assets/<sha16>/<rel>` URL
 * so `POST /api/frame` (`clients/web/src/frame.rs`) validates provenance and mints the per-frame `<cap>` prefix.
 */
export function resolveSandboxFrameSrcUrl(opts: ResolveFrameSrcUrlOptions): string {
  const { kind, entry } = opts;
  if (!isValidBlockKind(kind)) wErr('E_INVALID_MANIFEST', `invalid frame block kind: ${String(kind)}`);
  const base = normalizeBasePath(opts.basePath);
  const checkPl = (p: PluginAssetRecord) => {
    if (p.tainted || p.ring === 'ring3b') wErr('E_TAINT_BLOCKED', `${kind}: tainted ${p.ring} plugin cannot mount frame`);
    if (!isValidPluginIdent(p.name) || !isPluginSha16(p.sha16)) wErr('E_INVALID_MANIFEST', `${kind}: invalid plugin`);
    return `${base}/plugin-assets/${p.name}/${p.sha16}/`;
  };
  if (opts.boundPlugin) {
    const pfx = checkPl(opts.boundPlugin);
    if (!isModuleRelPath(entry)) wErr('E_INVALID_MANIFEST', `${kind}: invalid plugin frame entry`);
    return `${pfx}${entry}`;
  }
  if (isS(entry) && entry.startsWith('user-assets/')) {
    const rest = entry.slice(12), slash = rest.indexOf('/'), sha16 = slash > 0 ? rest.slice(0, slash) : '', rel = slash > 0 ? rest.slice(slash + 1) : '';
    if (!isPluginSha16(sha16) || !isModuleRelPath(rel)) wErr('E_INVALID_MANIFEST', `${kind}: invalid user-assets frame entry`);
    return `${base}/user-assets/${sha16}/${rel}`;
  }
  if (!isModuleRelPath(entry)) wErr('E_INVALID_MANIFEST', `${kind}: frame entry must be relative .js/.mjs`);
  const prefix = kind.slice(0, kind.indexOf('.')), plugin = opts.pluginsByPrefix?.get(prefix);
  if (plugin) return `${checkPl(plugin)}${entry}`;
  if (prefix === 'user' && isPluginSha16(opts.userAssetsSha16)) return `${base}/user-assets/${opts.userAssetsSha16}/${entry}`;
  return wErr('E_INVALID_MANIFEST', `${kind}: unknown frame asset scope`);
}

/**
 * Registers a widget on `registry` under the non-1P G1 ceiling (`allowFirstParty: false`):
 * any attempt to self-assert `trust: 'first-party'` fails closed with `E_CAPABILITY_DENIED`,
 * and any `mode: 'module'` manifest fails closed with `E_TRUST_DENIED`.
 */
export function registerNonFirstPartyWidget(
  registry: WidgetRegistry,
  manifest: WidgetManifest,
  opts?: Partial<RegisterWidgetOptions>,
): void {
  const trust: WidgetTrust = opts?.trust ?? 'sandboxed';
  registry.register(manifest, {
    ...opts,
    trust,
    allowFirstParty: false,
  });
}

type SelectedBlockOffer =
  | { readonly mode: 'frame'; readonly offer: BlockRepresentationOffer; readonly entry: string }
  | { readonly mode: 'spec'; readonly offer: BlockRepresentationOffer; readonly specRef?: string };

function selectNonFirstPartyOffer(
  block: BlockKindDescriptor,
  tainted: boolean,
  hasSha16: boolean,
): SelectedBlockOffer | null {
  for (const offer of block.representations) {
    if (offer.paradigm.startsWith('imp.module@')) continue;
    if (offer.minVersion > 1 || offer.maxVersion < 1) continue;
    if (!tainted && offer.paradigm === PARADIGM_FRAME_V1) {
      if (hasSha16 && isModuleRelPath(offer.entry)) {
        return { mode: 'frame', offer, entry: offer.entry };
      }
      continue;
    }
    if (offer.paradigm === PARADIGM_DOC_V1 || offer.paradigm === PARADIGM_VIEW_V1) {
      if (offer.specRef !== undefined) {
        if (hasSha16 && isSpecRelPath(offer.specRef)) {
          return { mode: 'spec', offer, specRef: offer.specRef };
        }
        continue;
      }
      return { mode: 'spec', offer };
    }
  }
  return null;
}

const mkEmptyDoc = (id: string, title: string, capabilities: CapabilityManifest, description = ''): UiDocument => frz<UiDocument>({
  schemaVersion: 1, id, title, capabilities,
  root: frz<UiNode>({ id: 'root', tag: 'imp-state-card', props: frz({ kind: 'empty', title, ...(description ? { description } : {}) }) }),
});

function buildFallbackDeclarativeDocument(block: BlockKindDescriptor, tainted: boolean): UiDocument {
  return mkEmptyDoc(block.kind, block.title, clampCaps(block.capabilities, tainted), block.description);
}

function normalizeUiDocumentJson(raw: unknown, block: BlockKindDescriptor, tainted: boolean): UiDocument | null {
  if (!isPlainObject(raw) || raw['schemaVersion'] !== 1 || hasProtoKey(raw) || !isValidDocId(raw['id']) || (raw['title'] !== undefined && !isS(raw['title']))) return null;
  if (!isS(raw['root']) && !isPlainObject(raw['root'])) return null;
  const clean = sanitizeRecord(raw);
  if (!clean) return null;
  let docCaps: CapabilityManifest | undefined;
  if (clean['capabilities'] !== undefined) {
    const parsed = parseBlockCapabilityManifest(clean['capabilities'], { firstParty: false, forceTainted: tainted });
    if (!parsed) return null;
    docCaps = parsed;
  } else if (tainted) docCaps = clampCaps(block.capabilities, true);
  let commands = clean['commands'];
  if (tainted && isA(commands)) {
    commands = commands.filter((c) => isPlainObject(c) && c['door'] === 'read' && !(isPlainObject(c['op']) && Object.hasOwn(c['op'], 'call')) && isA(c['capabilities']) && c['capabilities'].every((k) => isValidCapability(k) && isReadOnlyCapability(k)));
  }
  return frz({ ...clean, ...(docCaps !== undefined ? { capabilities: docCaps } : {}), ...(commands !== undefined ? { commands } : {}) }) as unknown as UiDocument;
}

function lowerViewSpecSummaryDocument(raw: unknown, block: BlockKindDescriptor, tainted: boolean): UiDocument | null {
  if (!isPlainObject(raw) || raw['v'] !== 1 || hasProtoKey(raw)) return null;
  const rawTitle = optStr(raw['title'], 160);
  if (!rawTitle) return null;
  const rawId = isS(raw['id']) && isValidDocId(raw['id']) ? raw['id'] : block.kind;
  const specTainted = tainted || raw['tainted'] === true || raw['surface_tainted'] === true || raw['surfaceTainted'] === true;
  let description = block.description ?? '';
  if (isA(raw['atoms'])) for (const atom of raw['atoms']) if (isPlainObject(atom)) {
    const text = optStr(atom['template'], Infinity);
    if (text) { description = text.slice(0, 512); break; }
  }
  return mkEmptyDoc(rawId, rawTitle, clampCaps(block.capabilities, specTainted), description);
}

function resolveDeclarativeDocument(
  paradigm: string,
  raw: unknown,
  block: BlockKindDescriptor,
  tainted: boolean,
): UiDocument | null {
  return paradigm === PARADIGM_DOC_V1 || (paradigm === PARADIGM_VIEW_V1 && isPlainObject(raw) && raw['schemaVersion'] === 1)
    ? normalizeUiDocumentJson(raw, block, tainted)
    : paradigm === PARADIGM_VIEW_V1 ? lowerViewSpecSummaryDocument(raw, block, tainted) : null;
}

function blockSignature(
  plugin: PluginAssetRecord,
  block: BlockKindDescriptor,
  selected: SelectedBlockOffer,
  tainted: boolean,
): string {
  return JSON.stringify([
    plugin.name,
    plugin.sha16,
    plugin.ring,
    plugin.emitAllow ?? [],
    tainted,
    block.kind,
    block.title,
    block.description ?? '',
    block.icon ?? '',
    block.capabilities,
    block.paramsSchema ?? null,
    selected.mode,
    selected.offer.paradigm,
    selected.mode === 'frame' ? selected.entry : (selected.specRef ?? ''),
  ]);
}

interface ManagedSandboxedBlock {
  readonly kind: string;
  readonly plugin: PluginAssetRecord;
  readonly signature: string;
  readonly title: string;
  readonly ac: AbortController;
  registered: boolean;
  hostCleanup: (() => void) | null;
}

/** Grace window before revoking a download `blob:` URL so Safari/iOS downloads finish reading it. */
export const HOST_BLOB_DOWNLOAD_REVOKE_MS = 60_000;

/** Triggers a verified `<imp-frame>` `blob:` download and revokes its URL after the grace window. */
export function triggerHostBlobDownload(doc: Document, req: VerifiedFrameDownload): boolean {
  if (typeof Blob !== 'function' || typeof URL?.createObjectURL !== 'function') return false;
  const url = URL.createObjectURL(new Blob([new Uint8Array(req.bytes)], { type: req.mime })), anchor = doc.createElement('a');
  anchor.href = url; anchor.download = req.filename; anchor.rel = 'noopener'; anchor.style.display = 'none';
  (doc.body ?? doc.documentElement)?.appendChild(anchor);
  try { anchor.click(); } finally {
    anchor.remove();
    const t = setTimeout(() => { try { URL.revokeObjectURL(url); } catch {} }, HOST_BLOB_DOWNLOAD_REVOKE_MS);
    (t as unknown as { unref?: () => void } | null)?.unref?.();
  }
  return true;
}

/** Creates Workbench's fail-closed `<imp-frame>` factory and non-1P Stage-A block reconciler. */
export function createWorkbenchFrameHost(opts: WorkbenchFrameHostOptions): WorkbenchFrameHost {
  const pluginsByName = new Map<string, PluginAssetRecord>();
  const pluginsByPrefix = new Map<string, PluginAssetRecord>();
  const managedBlocks = new Map<string, ManagedSandboxedBlock>();
  const disabledNames = new Set<string>();
  let disposed = false;
  let reconcileSeq = 0;

  const failManaged = (m: ManagedSandboxedBlock, msg: string): void => {
    managedBlocks.delete(m.kind);
    m.ac.abort();
    opts.onError?.(`block ${m.kind}: ${msg}`);
  };

  const dropManagedBlock = (kind: string): void => {
    const rec = managedBlocks.get(kind);
    if (!rec) return;
    managedBlocks.delete(kind);
    const cleanup = rec.hostCleanup;
    rec.hostCleanup = null;
    try {
      cleanup?.();
    } catch {
      /* isolate host cleanup */
    }
    rec.ac.abort();
    if (rec.registered) {
      rec.registered = false;
      try {
        opts.getRegistry().unregister(kind);
      } catch {
        /* ignore post-dispose unregister */
      }
    }
  };

  const resolveFrameSrcUrl = (kind: string, entry: string): string => {
    const managed = managedBlocks.get(kind);
    if (managed && disabledNames.has(managed.plugin.name)) wErr('E_UNKNOWN_WIDGET', `${kind}: owning plugin is disabled`);
    return resolveSandboxFrameSrcUrl({
      kind,
      entry,
      ...(opts.basePath !== undefined ? { basePath: opts.basePath } : {}),
      ...(managed ? { boundPlugin: managed.plugin } : {}),
      pluginsByPrefix,
      ...(opts.userAssetsSha16 !== undefined ? { userAssetsSha16: opts.userAssetsSha16 } : {}),
    });
  };

  const resolveTitle = (kind: string): string =>
    managedBlocks.get(kind)?.title
    ?? opts.getRegistry().get(kind)?.manifest.title
    ?? kind;

  const isMountOffline = (req: SandboxFrameRequest): boolean => {
    if (opts.isOffline()) return true;
    const sync = req.state.sync?.peek();
    return Boolean(sync && (sync.phase === 'offline' || sync.authRequired === true));
  };

  const frameFactory: SandboxFrameFactory = async (root: HTMLElement, req: SandboxFrameRequest): Promise<void> => {
    if (disposed || req.signal.aborted || opts.signal.aborted) return;
    const doc = root.ownerDocument ?? opts.document;
    const title = resolveTitle(req.kind);

    // Cold offline mount (`specs/blocks.md` §8 #2): render `<imp-state-card kind="offline">`
    // with 0 `POST /api/frame` requests. Already-mounted `<imp-frame>` elements stay mounted
    // across transient `live -> offline` transitions.
    if (isMountOffline(req)) {
      defineStateCard();
      const card = doc.createElement('imp-state-card') as ImpStateCard;
      card.kind = 'offline';
      card.title = title;
      card.description = opts.offlineDescription ?? DEFAULT_OFFLINE_DESC;
      card.dataset['frameOffline'] = req.kind;
      root.replaceChildren(card);
      req.signal.addEventListener('abort', () => {
        card.remove();
      }, { once: true });
      return;
    }

    const srcUrl = resolveFrameSrcUrl(req.kind, req.entry);
    await ensureFrameComponentDefined();
    if (disposed || req.signal.aborted || opts.signal.aborted) return;
    const frame = doc.createElement(IMP_FRAME_TAG) as ImpFrame;
    frame.dataset['blockKind'] = req.kind;
    frame.title = title;
    frame.protocol = 'imp';
    frame.maxHeight = 'fill';
    const fpPl = req.entry.startsWith('user-assets/') || opts.getRegistry().get(req.kind)?.trust !== 'first-party'
      ? undefined : pluginsByPrefix.get(req.kind.slice(0, req.kind.indexOf('.')));
    const plugin = managedBlocks.get(req.kind)?.plugin ?? (fpPl?.trust === 'first-party' ? fpPl : undefined);
    const syncCaps = (): void => {
      if (req.signal.aborted) return;
      const caps = req.capabilities();
      frame.capabilities = caps;
      frame.commitPolicy = resolveFrameCommitPolicy(plugin, caps, req.kind);
    };
    syncCaps();
    const b = opts.getBridge(req.kind);
    frame.hostBridge = opts.onSend || opts.onDownload || opts.onPresence
      ? { ...b, ...(opts.onSend && !b.onSend && { onSend: opts.onSend }), ...(opts.onPresence && !b.onPresence && { onPresence: opts.onPresence }), ...(!b.onDownload && { onDownload: opts.onDownload ?? ((d) => triggerHostBlobDownload(doc, d)) }) }
      : b;
    frame.srcUrl = srcUrl;

    const MO = globalThis.MutationObserver,
      taintObserver = MO ? new MO(syncCaps) : null,
      send = (p: JsonObject): void => { if (!req.signal.aborted) { syncCaps(); frame.sendParams(p); } };
    taintObserver?.observe(root, { attributes: true, attributeFilter: ['data-tainted'] });

    frame.addEventListener('imp-ready', () => send(req.params.peek()), { signal: req.signal });

    if (opts.onFrameChord) {
      const handleChord = opts.onFrameChord;
      frame.addEventListener('imp-frame-chord', (ev: Event) => {
        const detail = (ev as CustomEvent<FrameChordEventDetail>).detail;
        if (!req.signal.aborted && detail && isS(detail.chord)) handleChord(detail, frame);
      }, { signal: req.signal });
    }

    const unsubParams = req.params.subscribe(send);

    req.signal.addEventListener('abort', () => {
      unsubParams();
      taintObserver?.disconnect();
      frame.remove();
    }, { once: true });

    root.replaceChildren(frame);
  };

  const commitSandboxedRegistration = (
    managed: ManagedSandboxedBlock,
    manifest: WidgetManifest,
  ): void => {
    if (disposed || opts.signal.aborted || managed.ac.signal.aborted) return;
    if (managedBlocks.get(managed.kind) !== managed) return;
    const registry = opts.getRegistry();
    const existing = registry.get(managed.kind);
    if (existing && existing.trust === 'first-party') {
      failManaged(managed, 'refused to shadow first-party widget');
      return;
    }
    try {
      registerNonFirstPartyWidget(registry, manifest, {
        trust: 'sandboxed',
        replace: true,
        signal: managed.ac.signal,
      });
      managed.registered = true;
      const rec = registry.get(managed.kind);
      if (rec && opts.onBlockRegistered) {
        const cleanup = opts.onBlockRegistered(managed.kind, rec, managed.ac.signal);
        if (typeof cleanup === 'function') managed.hostCleanup = cleanup;
      }
    } catch (err: unknown) {
      failManaged(managed, err instanceof Error ? err.message : String(err));
    }
  };

  const fetchDeclarativeSpec = async (
    plugin: PluginAssetRecord,
    block: BlockKindDescriptor,
    offer: BlockRepresentationOffer,
    specRef: string,
    tainted: boolean,
    signal: AbortSignal,
  ): Promise<UiDocument | null> => {
    if (!isPluginSha16(plugin.sha16) || !isSpecRelPath(specRef)) return null;
    const relPath = `/plugin-assets/${plugin.name}/${plugin.sha16}/${specRef}`;
    const path = normalizeBasePath(opts.client.baseUrl)
      ? relPath
      : `${normalizeBasePath(opts.basePath)}${relPath}`;
    try {
      const res = await opts.client.fetch(path, {
        method: 'GET',
        headers: { accept: 'application/json' },
        signal,
      });
      if (!res.ok || signal.aborted) return null;
      const json: unknown = await res.json().catch(() => null);
      if (signal.aborted) return null;
      return resolveDeclarativeDocument(offer.paradigm, json, block, tainted);
    } catch {
      return null;
    }
  };

  const setDisabled = (disabled: readonly string[]): void => {
    disabledNames.clear();
    for (const raw of disabled) if (isS(raw) && raw.trim()) disabledNames.add(raw.trim());
  };

  const reconcileDisabled = (disabled: readonly string[]): void => {
    setDisabled(disabled);
    if (!disabledNames.size) return;
    for (const [name, rec] of [...pluginsByName]) {
      if (disabledNames.has(name)) {
        pluginsByName.delete(name);
        if (pluginsByPrefix.get(pluginBlockPrefix(rec.name)) === rec) {
          pluginsByPrefix.delete(pluginBlockPrefix(rec.name));
        }
      }
    }
    for (const [kind, rec] of [...managedBlocks]) {
      if (disabledNames.has(rec.plugin.name)) dropManagedBlock(kind);
    }
  };

  const reconcileManifest = async (
    entries: readonly PluginProvenanceEntry[],
    disabled: readonly string[] = [],
  ): Promise<void> => {
    if (disposed || opts.signal.aborted) return;
    const seq = ++reconcileSeq;
    setDisabled(disabled);

    pluginsByName.clear();
    pluginsByPrefix.clear();

    const desiredKinds = new Set<string>();
    const asyncTasks: Promise<void>[] = [];

    for (const entry of entries) {
      if (!entry || !isValidPluginIdent(entry.name) || disabledNames.has(entry.name)) continue;
      const firstParty = isFirstPartyPluginEntry(entry);
      const sandboxed = !firstParty && isSandboxedPluginEntry(entry);
      if (!firstParty && !sandboxed) continue;

      const ring = entry.ring!;
      const trust: WidgetTrust = firstParty ? 'first-party' : 'sandboxed';
      const tainted = !firstParty && isTaintedPluginEntry(entry);
      const hasSha16 = isPluginSha16(entry.sha16);
      const emitAllow = tainted ? undefined : parsePluginEmitAllow(entry.emitAllow, entry.name);
      const record: PluginAssetRecord = frz({
        name: entry.name,
        sha16: hasSha16 ? entry.sha16 : '',
        trust,
        ring,
        tainted,
        ...(emitAllow && { emitAllow }),
      });
      if (hasSha16 && !pluginsByName.has(entry.name)) {
        pluginsByName.set(entry.name, record);
        const pfx = pluginBlockPrefix(entry.name);
        if (!pluginsByPrefix.has(pfx) || firstParty) {
          pluginsByPrefix.set(pfx, record);
        }
      }

      // First-party Ring 1a/1b plugins register through their compiled ES modules; non-1P plugins
      // never execute main-frame JS and reconcile exclusively from server-stamped Stage-A `blocks[]`.
      if (!sandboxed || !entry.blocks?.length) continue;

      const ownedPrefix = `${pluginBlockPrefix(entry.name)}.`;
      for (const block of entry.blocks) {
        if (!block || !isValidBlockKind(block.kind) || !block.kind.startsWith(ownedPrefix)) continue;
        if (desiredKinds.has(block.kind)) continue;
        const effectiveCaps = parseBlockCapabilityManifest(block.capabilities, {
          firstParty: false,
          forceTainted: tainted,
        });
        if (!effectiveCaps) continue;
        const blockTainted = tainted || effectiveCaps.tainted === true;
        const selected = selectNonFirstPartyOffer(block, blockTainted, hasSha16);
        if (!selected) continue;

        desiredKinds.add(block.kind);
        const scopedBlock: BlockKindDescriptor = { ...block, capabilities: effectiveCaps };
        const sig = blockSignature(record, scopedBlock, selected, blockTainted);
        const prev = managedBlocks.get(block.kind);
        if (prev && prev.signature === sig) continue;
        if (prev) dropManagedBlock(block.kind);

        const blockAc = new AbortController();
        const managed: ManagedSandboxedBlock = {
          kind: block.kind,
          plugin: record,
          signature: sig,
          title: block.title,
          ac: blockAc,
          registered: false,
          hostCleanup: null,
        };
        managedBlocks.set(block.kind, managed);

        const baseFields = {
          schemaVersion: 1 as const,
          kind: block.kind,
          title: block.title,
          ...(block.description !== undefined && { description: block.description }),
          ...(block.icon !== undefined && { icon: block.icon }),
          capabilities: effectiveCaps,
          ...(block.paramsSchema !== undefined && { paramsSchema: block.paramsSchema }),
        };

        if (selected.mode === 'frame') {
          commitSandboxedRegistration(managed, { ...baseFields, mode: 'frame', entry: selected.entry });
        } else if (selected.specRef === undefined) {
          commitSandboxedRegistration(managed, { ...baseFields, mode: 'spec', spec: buildFallbackDeclarativeDocument(scopedBlock, blockTainted) });
        } else {
          const { specRef, offer } = selected;
          asyncTasks.push(
            fetchDeclarativeSpec(record, scopedBlock, offer, specRef, blockTainted, blockAc.signal).then((doc) => {
              if (disposed || seq !== reconcileSeq || blockAc.signal.aborted || managedBlocks.get(managed.kind) !== managed) return;
              if (!doc) return failManaged(managed, `failed to load verified declarative spec (${specRef})`);
              commitSandboxedRegistration(managed, { ...baseFields, mode: 'spec', spec: doc });
            }),
          );
        }
      }
    }

    for (const kind of [...managedBlocks.keys()]) {
      if (!desiredKinds.has(kind)) dropManagedBlock(kind);
    }

    if (asyncTasks.length > 0) {
      await Promise.all(asyncTasks);
    }
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    reconcileSeq += 1;
    for (const kind of [...managedBlocks.keys()]) dropManagedBlock(kind);
    pluginsByName.clear();
    pluginsByPrefix.clear();
    disabledNames.clear();
  };

  if (opts.signal.aborted) {
    dispose();
  } else {
    opts.signal.addEventListener('abort', dispose, { once: true });
  }

  return frz<WorkbenchFrameHost>({
    frameFactory,
    resolveFrameSrcUrl,
    registerSandboxedWidget(manifest, regOpts) {
      registerNonFirstPartyWidget(opts.getRegistry(), manifest, regOpts);
    },
    reconcileManifest,
    reconcileDisabled,
    managedBlockKinds: () => frz([...managedBlocks.keys()].filter((k) => managedBlocks.get(k)?.registered)),
    getPluginRecord: (nameOrPrefix: string) =>
      pluginsByName.get(nameOrPrefix) ?? pluginsByPrefix.get(pluginBlockPrefix(nameOrPrefix)),
    dispose,
  });
}
