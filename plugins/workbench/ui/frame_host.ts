// Fail-closed Unified Blocks plugin provenance/block gate & `<imp-frame>` host (specs/blocks.md §§2.6, 6.1, 8 #2, 9.1(1), OD-5(A)).
import type { ImpClient } from '@imp/core/host/client';
import type { JsonSchema } from '@imp/core/dispatch';
import { type Capability, type CapabilityManifest, clampTaintedManifest, isReadOnlyCapability } from '@imp/core/doors';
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
import {
  type FrameChordEventDetail,
  type FrameHostBridge,
  IMP_FRAME_TAG,
  type ImpFrame,
} from '@imp/components/frame';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';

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
  readonly getBridge: () => FrameHostBridge;
  readonly isOffline: () => boolean;
  readonly userAssetsSha16?: string;
  readonly offlineDescription?: string;
  readonly onFrameChord?: (detail: FrameChordEventDetail, frame: ImpFrame) => void;
  readonly onBlockRegistered?: (kind: string, record: WidgetRecord, signal: AbortSignal) => void | (() => void);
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

const PLUGIN_NAME_RE = /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/;
const SHA16_RE = /^[0-9a-f]{16}$/;
const HEX128_RE = /^[0-9a-f]{32}$/;
const BLOCK_KIND_RE = /^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$/;
const SLUG32_RE = /^[a-z][a-z0-9_-]{0,31}$/;
const PARADIGM_VER_RE = /^[a-z0-9](?:[a-z0-9.-]{0,30}[a-z0-9])?$/;
const REL_SEG_RE = /^[a-zA-Z0-9._-]+$/;
const MODULE_EXT_RE = /\.(?:js|mjs)$/;
const EXEC_EXT_RE = /\.(?:js|mjs|cjs|wasm|css|html|htm)$/i;
const CTRL_RE = /[\x00-\x1f\x7f]/;
const TOKEN_RE = /^[a-zA-Z0-9._:-]{1,128}$/;
const FORBIDDEN_SANDBOX_CAP_RE = /^(?:agent\.spawn|shell|plugin\.action)$|:\*$/;
const CAP_MANIFEST_KEYS: ReadonlySet<string> = new Set(['capabilities', 'reads', 'writes', 'tainted']);
const DECLARATIVE_PARADIGMS: ReadonlySet<string> = new Set([
  PARADIGM_DOC_V1,
  PARADIGM_VIEW_V1,
  PARADIGM_MARKDOWN_V1,
  PARADIGM_A2UI_V1,
]);
const DEFAULT_OFFLINE_DESC = 'This sandboxed block loads when your connection is restored.';

export function isPluginTrustRing(v: unknown): v is PluginTrustRing {
  return v === 'ring1a' || v === 'ring1b' || v === 'ring2' || v === 'ring3a' || v === 'ring3b';
}

export function isPluginSha16(v: unknown): v is string {
  return typeof v === 'string' && SHA16_RE.test(v);
}

export function isValidPluginIdent(v: unknown): v is string {
  return typeof v === 'string' && PLUGIN_NAME_RE.test(v) && !isProtoKey(v);
}

export function pluginBlockPrefix(pluginName: string): string {
  return pluginName.trim().toLowerCase().replace(/-/g, '_');
}

/**
 * Strict G1 main-frame boundary predicate (`specs/blocks.md` §6.1, `OD-5(A)`):
 * returns `true` iff server-stamped provenance is compiled-in Ring 1 (`first-party` + `ring1a|ring1b`, untainted).
 */
export function isFirstPartyPluginEntry(
  entry: Pick<PluginProvenanceEntry, 'trust' | 'ring' | 'tainted'> | null | undefined,
): boolean {
  return Boolean(
    entry
      && entry.trust === 'first-party'
      && (entry.ring === 'ring1a' || entry.ring === 'ring1b')
      && entry.tainted !== true,
  );
}

/** Returns `true` iff server-stamped provenance is a valid non-1P sandboxed ring (`ring2|ring3a|ring3b`). */
export function isSandboxedPluginEntry(
  entry: Pick<PluginProvenanceEntry, 'trust' | 'ring' | 'tainted'> | null | undefined,
): boolean {
  return Boolean(
    entry
      && entry.trust === 'sandboxed'
      && (entry.ring === 'ring2' || entry.ring === 'ring3a' || entry.ring === 'ring3b'),
  );
}

/** Returns `true` when an entry is Ring 3b or carries server-stamped `tainted: true`. */
export function isTaintedPluginEntry(
  entry: Pick<PluginProvenanceEntry, 'ring' | 'tainted'> | null | undefined,
): boolean {
  return Boolean(entry && (entry.ring === 'ring3b' || entry.tainted === true));
}

export function isDeclarativeBlockParadigm(paradigm: string): boolean {
  return DECLARATIVE_PARADIGMS.has(paradigm);
}

export function isValidBlockKind(kind: unknown): kind is string {
  if (typeof kind !== 'string' || !BLOCK_KIND_RE.test(kind) || isProtoKey(kind)) return false;
  const dot = kind.indexOf('.');
  return dot > 0 && !isProtoKey(kind.slice(0, dot)) && !isProtoKey(kind.slice(dot + 1));
}

export function isValidBlockRelPath(raw: unknown): raw is string {
  if (typeof raw !== 'string' || raw.length === 0 || raw.length > 256) return false;
  if (raw.startsWith('/') || raw.endsWith('/') || raw.includes('\\') || CTRL_RE.test(raw)) return false;
  const segs = raw.split('/');
  return segs.every((s) => s.length > 0 && !s.startsWith('.') && !isProtoKey(s) && REL_SEG_RE.test(s));
}

function isModuleRelPath(raw: unknown): raw is string {
  if (!isValidBlockRelPath(raw) || !MODULE_EXT_RE.test(raw)) return false;
  const first = raw.split('/', 1)[0] ?? '';
  return !HEX128_RE.test(first);
}

function isValidParadigmId(raw: unknown): raw is string {
  if (typeof raw !== 'string' || raw.length === 0 || raw.length > 96) return false;
  const at = raw.indexOf('@');
  if (at <= 0 || at !== raw.lastIndexOf('@')) return false;
  const name = raw.slice(0, at);
  const ver = raw.slice(at + 1);
  if (!PARADIGM_VER_RE.test(ver) || ver.includes('..')) return false;
  return name.split('.').every((seg) => SLUG32_RE.test(seg) && !isProtoKey(seg));
}

function isValidResourceUri(raw: unknown): raw is string {
  if (typeof raw !== 'string' || raw.length > 512 || !raw.startsWith('ui://')) return false;
  const rest = raw.slice(5);
  if (!rest || /[^\x21-\x7e]|\\/.test(rest)) return false;
  const pathPart = rest.split(/[?#]/, 1)[0] ?? '';
  return Boolean(
    pathPart
      && !/%2[ef]|%5c/i.test(pathPart)
      && pathPart.split('/').every((s) => s !== '.' && s !== '..'),
  );
}

function isBlockOfflineMode(raw: unknown): raw is BlockOfflineMode {
  return raw === 'interactive' || raw === 'snapshot' || raw === 'online_only';
}

function normalizeBasePath(raw?: string): string {
  const t = (raw ?? '').trim().replace(/\/+$/, '');
  if (!t) return '';
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(t)) {
    try {
      const p = new URL(t).pathname.replace(/\/+$/, '');
      return p === '/' ? '' : p;
    } catch {
      return '';
    }
  }
  return t.startsWith('/') ? t : `/${t}`;
}

function parseTokenList(raw: unknown): readonly string[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const out: string[] = [];
  for (const item of raw) {
    if (typeof item !== 'string' || !TOKEN_RE.test(item) || isProtoKey(item)) return undefined;
    out.push(item);
  }
  return out.length > 0 ? Object.freeze(out) : undefined;
}

function isWildcardScope(scope: string): boolean {
  return scope === '*' || scope.endsWith(':*');
}

function isValidScopeToken(scope: unknown): scope is string {
  if (typeof scope !== 'string' || scope.length === 0 || scope.length > 98 || isProtoKey(scope)) return false;
  if (scope === '*') return true;
  const body = scope.endsWith(':*') ? scope.slice(0, -2) : scope;
  return (
    body.length > 0
    && body.length <= 96
    && body.split(/[:.]/).every((seg) => seg.length > 0 && !isProtoKey(seg) && !CTRL_RE.test(seg))
  );
}

export function parseBlockCapabilityManifest(
  raw: unknown,
  opts: { readonly firstParty: boolean; readonly forceTainted: boolean },
): CapabilityManifest | null {
  if (raw === undefined) {
    return freezeManifest({
      capabilities: [],
      ...(opts.forceTainted ? { tainted: true } : {}),
    });
  }
  if (!isPlainObject(raw) || validateKeys(raw, CAP_MANIFEST_KEYS)) return null;
  const rawCaps = raw['capabilities'];
  if (!Array.isArray(rawCaps)) return null;
  if (raw['tainted'] !== undefined && typeof raw['tainted'] !== 'boolean') return null;
  const tainted = opts.forceTainted || raw['tainted'] === true;

  let reads: string[] | undefined;
  if (raw['reads'] !== undefined) {
    if (!Array.isArray(raw['reads']) || !raw['reads'].every(isValidScopeToken)) return null;
    if (!opts.firstParty && raw['reads'].some(isWildcardScope)) return null;
    reads = [...raw['reads']];
  }
  let writes: string[] | undefined;
  if (raw['writes'] !== undefined) {
    if (!Array.isArray(raw['writes']) || !raw['writes'].every(isValidScopeToken)) return null;
    if (!tainted) {
      if (!opts.firstParty && raw['writes'].some(isWildcardScope)) return null;
      writes = [...raw['writes']];
    }
  }

  const caps: Capability[] = [];
  for (const c of rawCaps) {
    if (!isValidCapability(c)) return null;
    if (tainted && !isReadOnlyCapability(c)) continue;
    if (!opts.firstParty && FORBIDDEN_SANDBOX_CAP_RE.test(c)) return null;
    caps.push(c);
  }
  if (!opts.firstParty) {
    if (caps.includes('state.read') && (!reads || reads.length === 0)) return null;
    if (!tainted && caps.includes('state.write') && (!writes || writes.length === 0)) return null;
  }

  const base: CapabilityManifest = {
    capabilities: caps,
    ...(reads && reads.length > 0 ? { reads } : {}),
    ...(!tainted && writes && writes.length > 0 ? { writes } : {}),
    ...(tainted ? { tainted: true } : {}),
  };
  return freezeManifest(tainted ? clampTaintedManifest(base) : base);
}

function isNonFirstPartyParadigmAllowed(
  paradigm: string,
  ring: PluginTrustRing | undefined,
  tainted: boolean,
): boolean {
  if (paradigm.startsWith('imp.module@')) return false;
  if (tainted || ring === 'ring3b') return isDeclarativeBlockParadigm(paradigm);
  if (ring === 'ring2' || ring === 'ring3a') {
    return isDeclarativeBlockParadigm(paradigm) || paradigm === PARADIGM_FRAME_V1 || paradigm === PARADIGM_MCP_APP;
  }
  return false;
}

function parseRepresentationOffer(
  raw: unknown,
  opts: { readonly firstParty: boolean; readonly ring?: PluginTrustRing; readonly tainted: boolean },
): BlockRepresentationOffer | null {
  if (!isPlainObject(raw)) return null;
  const paradigm = raw['paradigm'];
  const minVersion = raw['min_version'];
  const maxVersion = raw['max_version'];
  const offline = raw['offline'];
  if (
    !isValidParadigmId(paradigm)
    || typeof minVersion !== 'number'
    || typeof maxVersion !== 'number'
    || !Number.isSafeInteger(minVersion)
    || !Number.isSafeInteger(maxVersion)
    || minVersion < 1
    || minVersion > maxVersion
    || !isBlockOfflineMode(offline)
  ) {
    return null;
  }
  if (!opts.firstParty && !isNonFirstPartyParadigmAllowed(paradigm, opts.ring, opts.tainted)) {
    return null;
  }
  if ((paradigm === PARADIGM_FRAME_V1 || paradigm === PARADIGM_MCP_APP) && offline !== 'online_only') {
    return null;
  }
  let entry: string | undefined;
  if (raw['entry'] !== undefined) {
    if (!isValidBlockRelPath(raw['entry'])) return null;
    entry = raw['entry'];
  }
  if (paradigm === PARADIGM_FRAME_V1 && !isModuleRelPath(entry)) return null;

  let specRef: string | undefined;
  if (raw['spec_ref'] !== undefined) {
    if (!isValidBlockRelPath(raw['spec_ref']) || EXEC_EXT_RE.test(raw['spec_ref'])) return null;
    specRef = raw['spec_ref'];
  }
  let resourceUri: string | undefined;
  if (raw['resource_uri'] !== undefined) {
    if (!isValidResourceUri(raw['resource_uri'])) return null;
    resourceUri = raw['resource_uri'];
  }
  const requiredFeatures = raw['required_features'] !== undefined ? parseTokenList(raw['required_features']) : undefined;
  if (raw['required_features'] !== undefined && Array.isArray(raw['required_features']) && raw['required_features'].length > 0 && !requiredFeatures) {
    return null;
  }
  const optionalFeatures = raw['optional_features'] !== undefined ? parseTokenList(raw['optional_features']) : undefined;
  const catalogIds = raw['catalog_ids'] !== undefined ? parseTokenList(raw['catalog_ids']) : undefined;
  const displayModes = raw['display_modes'] !== undefined ? parseTokenList(raw['display_modes']) : undefined;
  const sizeSlots = raw['size_slots'] !== undefined ? parseTokenList(raw['size_slots']) : undefined;

  return Object.freeze<BlockRepresentationOffer>({
    paradigm,
    minVersion,
    maxVersion,
    offline,
    ...(entry !== undefined ? { entry } : {}),
    ...(specRef !== undefined ? { specRef } : {}),
    ...(resourceUri !== undefined ? { resourceUri } : {}),
    ...(requiredFeatures ? { requiredFeatures } : {}),
    ...(optionalFeatures ? { optionalFeatures } : {}),
    ...(catalogIds ? { catalogIds } : {}),
    ...(displayModes ? { displayModes } : {}),
    ...(sizeSlots ? { sizeSlots } : {}),
  });
}

/**
 * Parses and Stage-A-verifies wire `blocks[]` on a `/api/mvp/plugins` entry fail-closed:
 * rejects non-1P namespace spoofing, strips `imp.module@*` outside Ring 1, and clamps
 * Ring 3b / `tainted` entries to strictly declarative representations + `tainted: true` read-only capabilities.
 */
export function parsePluginBlocks(
  raw: unknown,
  pluginName: string,
  opts: ParsePluginBlocksOptions,
): readonly BlockKindDescriptor[] {
  if (!Array.isArray(raw) || !isValidPluginIdent(pluginName)) return Object.freeze([]);
  if (!opts.firstParty && (!opts.ring || (opts.ring !== 'ring2' && opts.ring !== 'ring3a' && opts.ring !== 'ring3b'))) {
    return Object.freeze([]);
  }
  const ownedPrefix = `${pluginBlockPrefix(pluginName)}.`;
  const forceTainted = !opts.firstParty && (opts.tainted === true || opts.ring === 'ring3b');
  const out: BlockKindDescriptor[] = [];
  const seen = new Set<string>();

  for (const item of raw) {
    if (out.length >= MAX_BLOCKS_PER_PLUGIN) break;
    if (!isPlainObject(item)) continue;
    const kind = item['kind'];
    const rawTitle = item['title'];
    if (!isValidBlockKind(kind) || seen.has(kind)) continue;
    if (!opts.firstParty && !kind.startsWith(ownedPrefix)) continue;
    if (typeof rawTitle !== 'string' || !rawTitle.trim() || rawTitle.length > 160 || CTRL_RE.test(rawTitle)) continue;
    const title = rawTitle.trim();

    let description: string | undefined;
    if (item['description'] !== undefined) {
      if (typeof item['description'] !== 'string' || item['description'].length > 512 || CTRL_RE.test(item['description'])) {
        continue;
      }
      const trimmed = item['description'].trim();
      if (trimmed) description = trimmed;
    }
    let icon: string | undefined;
    if (item['icon'] !== undefined) {
      if (typeof item['icon'] !== 'string' || item['icon'].length > 64 || CTRL_RE.test(item['icon'])) continue;
      const trimmed = item['icon'].trim();
      if (trimmed) icon = trimmed;
    }
    let paramsSchema: JsonSchema | undefined;
    if (item['params_schema'] !== undefined) {
      if (!isPlainObject(item['params_schema']) || hasProtoKey(item['params_schema'])) continue;
      const clean = sanitizeRecord(item['params_schema']);
      if (!clean) continue;
      paramsSchema = Object.freeze(clean) as unknown as JsonSchema;
    }

    const capabilities = parseBlockCapabilityManifest(item['capabilities'], {
      firstParty: opts.firstParty,
      forceTainted,
    });
    if (!capabilities) continue;
    const blockTainted = forceTainted || capabilities.tainted === true;

    const rawReps = Array.isArray(item['representations']) ? item['representations'] : [];
    const reps: BlockRepresentationOffer[] = [];
    for (const r of rawReps) {
      const offer = parseRepresentationOffer(r, {
        firstParty: opts.firstParty,
        ...(opts.ring ? { ring: opts.ring } : {}),
        tainted: blockTainted,
      });
      if (offer) reps.push(offer);
    }
    if (rawReps.length > 0 && reps.length === 0) continue;

    seen.add(kind);
    out.push(
      Object.freeze<BlockKindDescriptor>({
        kind,
        title,
        ...(description !== undefined ? { description } : {}),
        ...(icon !== undefined ? { icon } : {}),
        capabilities,
        ...(paramsSchema !== undefined ? { paramsSchema } : {}),
        representations: Object.freeze(reps),
      }),
    );
  }
  return Object.freeze(out);
}

/** Serializes parsed `BlockKindDescriptor[]` back into canonical `/api/mvp/plugins` wire JSON for offline cache parity. */
export function serializePluginBlocksForCache(blocks: readonly BlockKindDescriptor[]): JsonValue {
  return blocks.map((b) => ({
    kind: b.kind,
    title: b.title,
    ...(b.description !== undefined ? { description: b.description } : {}),
    ...(b.icon !== undefined ? { icon: b.icon } : {}),
    capabilities: {
      capabilities: [...b.capabilities.capabilities],
      ...(b.capabilities.reads ? { reads: [...b.capabilities.reads] } : {}),
      ...(b.capabilities.writes ? { writes: [...b.capabilities.writes] } : {}),
      ...(b.capabilities.tainted !== undefined ? { tainted: b.capabilities.tainted } : {}),
    },
    ...(b.paramsSchema !== undefined ? { params_schema: b.paramsSchema } : {}),
    representations: b.representations.map((r) => ({
      paradigm: r.paradigm,
      min_version: r.minVersion,
      max_version: r.maxVersion,
      offline: r.offline,
      ...(r.entry !== undefined ? { entry: r.entry } : {}),
      ...(r.specRef !== undefined ? { spec_ref: r.specRef } : {}),
      ...(r.resourceUri !== undefined ? { resource_uri: r.resourceUri } : {}),
      ...(r.requiredFeatures ? { required_features: [...r.requiredFeatures] } : {}),
      ...(r.optionalFeatures ? { optional_features: [...r.optionalFeatures] } : {}),
      ...(r.catalogIds ? { catalog_ids: [...r.catalogIds] } : {}),
      ...(r.displayModes ? { display_modes: [...r.displayModes] } : {}),
      ...(r.sizeSlots ? { size_slots: [...r.sizeSlots] } : {}),
    })),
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
  if (!urls?.length || !isValidPluginIdent(entry.name) || !isPluginSha16(entry.sha16) || !entry.blocks?.length) {
    return Object.freeze([]);
  }
  const allowed = new Set<string>();
  const pfx = `${normalizeBasePath(basePath)}/plugin-assets/${entry.name}/${entry.sha16}/`;
  for (const blk of entry.blocks) {
    for (const rep of blk.representations) {
      if (isDeclarativeBlockParadigm(rep.paradigm) && rep.specRef && !EXEC_EXT_RE.test(rep.specRef)) {
        allowed.add(`${pfx}${rep.specRef}`);
      }
    }
  }
  if (allowed.size === 0) return Object.freeze([]);
  const out: string[] = [];
  for (const raw of urls) {
    if (typeof raw === 'string' && allowed.has(raw) && !out.includes(raw)) out.push(raw);
  }
  return Object.freeze(out);
}

/**
 * Resolves a sandboxed frame widget's `entry` into an uncapped immutable
 * `<basePath>/plugin-assets/<plugin>/<sha16>/<rel>` or `<basePath>/user-assets/<sha16>/<rel>` URL
 * so `POST /api/frame` (`ui/src/frame.rs`) validates provenance and mints the per-frame `<cap>` prefix.
 */
export function resolveSandboxFrameSrcUrl(opts: ResolveFrameSrcUrlOptions): string {
  const { kind, entry } = opts;
  if (!isValidBlockKind(kind)) {
    throw new WidgetError('E_INVALID_MANIFEST', `invalid frame block kind: ${String(kind)}`);
  }
  const base = normalizeBasePath(opts.basePath);

  if (opts.boundPlugin) {
    const p = opts.boundPlugin;
    if (p.tainted || p.ring === 'ring3b') {
      throw new WidgetError('E_TAINT_BLOCKED', `${kind}: tainted ${p.ring} plugin cannot mount frame`);
    }
    if (!isValidPluginIdent(p.name) || !isPluginSha16(p.sha16) || !isModuleRelPath(entry)) {
      throw new WidgetError('E_INVALID_MANIFEST', `${kind}: invalid plugin frame entry`);
    }
    return `${base}/plugin-assets/${p.name}/${p.sha16}/${entry}`;
  }

  if (typeof entry === 'string' && entry.startsWith('user-assets/')) {
    const rest = entry.slice('user-assets/'.length);
    const slash = rest.indexOf('/');
    const sha16 = slash > 0 ? rest.slice(0, slash) : '';
    const rel = slash > 0 ? rest.slice(slash + 1) : '';
    if (!isPluginSha16(sha16) || !isModuleRelPath(rel)) {
      throw new WidgetError('E_INVALID_MANIFEST', `${kind}: invalid user-assets frame entry`);
    }
    return `${base}/user-assets/${sha16}/${rel}`;
  }

  if (!isModuleRelPath(entry)) {
    throw new WidgetError('E_INVALID_MANIFEST', `${kind}: frame entry must be a confined relative .js/.mjs path`);
  }

  const prefix = kind.slice(0, kind.indexOf('.'));
  const plugin = opts.pluginsByPrefix?.get(prefix);
  if (plugin) {
    if (plugin.tainted || plugin.ring === 'ring3b') {
      throw new WidgetError('E_TAINT_BLOCKED', `${kind}: tainted ${plugin.ring} plugin cannot mount frame`);
    }
    if (!isValidPluginIdent(plugin.name) || !isPluginSha16(plugin.sha16)) {
      throw new WidgetError('E_INVALID_MANIFEST', `${kind}: invalid plugin sha16`);
    }
    return `${base}/plugin-assets/${plugin.name}/${plugin.sha16}/${entry}`;
  }

  if (prefix === 'user' && isPluginSha16(opts.userAssetsSha16)) {
    return `${base}/user-assets/${opts.userAssetsSha16}/${entry}`;
  }

  throw new WidgetError('E_INVALID_MANIFEST', `${kind}: unknown frame asset scope`);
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
        if (hasSha16 && isValidBlockRelPath(offer.specRef) && !EXEC_EXT_RE.test(offer.specRef)) {
          return { mode: 'spec', offer, specRef: offer.specRef };
        }
        continue;
      }
      return { mode: 'spec', offer };
    }
  }
  return null;
}

function buildFallbackDeclarativeDocument(block: BlockKindDescriptor, tainted: boolean): UiDocument {
  const props: Record<string, JsonValue> = {
    kind: 'empty',
    title: block.title,
    ...(block.description ? { description: block.description } : {}),
  };
  return Object.freeze<UiDocument>({
    schemaVersion: 1,
    id: block.kind,
    title: block.title,
    capabilities: tainted
      ? freezeManifest(clampTaintedManifest({ ...block.capabilities, tainted: true }))
      : block.capabilities,
    root: Object.freeze<UiNode>({
      id: 'root',
      tag: 'imp-state-card',
      props: Object.freeze(props),
    }),
  });
}

function normalizeUiDocumentJson(
  raw: unknown,
  block: BlockKindDescriptor,
  tainted: boolean,
): UiDocument | null {
  if (!isPlainObject(raw) || raw['schemaVersion'] !== 1 || hasProtoKey(raw)) return null;
  if (!isValidDocId(raw['id'])) return null;
  if (raw['title'] !== undefined && typeof raw['title'] !== 'string') return null;
  const root = raw['root'];
  if (typeof root !== 'string' && !isPlainObject(root)) return null;
  const clean = sanitizeRecord(raw);
  if (!clean) return null;

  let docCaps: CapabilityManifest | undefined;
  if (clean['capabilities'] !== undefined) {
    const parsed = parseBlockCapabilityManifest(clean['capabilities'], {
      firstParty: false,
      forceTainted: tainted,
    });
    if (!parsed) return null;
    docCaps = parsed;
  } else if (tainted) {
    docCaps = freezeManifest(clampTaintedManifest({ ...block.capabilities, tainted: true }));
  }

  let commands = clean['commands'];
  if (tainted && Array.isArray(commands)) {
    commands = commands.filter((c) => {
      if (!isPlainObject(c) || c['door'] !== 'read') return false;
      if (isPlainObject(c['op']) && Object.hasOwn(c['op'], 'call')) return false;
      const caps = c['capabilities'];
      return Array.isArray(caps) && caps.every((k) => isValidCapability(k) && isReadOnlyCapability(k));
    });
  }

  const normalized: Record<string, unknown> = {
    ...clean,
    ...(docCaps !== undefined ? { capabilities: docCaps } : {}),
    ...(commands !== undefined ? { commands } : {}),
  };
  return Object.freeze(normalized) as unknown as UiDocument;
}

function lowerViewSpecSummaryDocument(
  raw: unknown,
  block: BlockKindDescriptor,
  tainted: boolean,
): UiDocument | null {
  if (!isPlainObject(raw) || raw['v'] !== 1 || hasProtoKey(raw)) return null;
  const rawTitle = typeof raw['title'] === 'string' ? raw['title'].trim() : '';
  if (!rawTitle || rawTitle.length > 160 || CTRL_RE.test(rawTitle)) return null;
  const rawId = typeof raw['id'] === 'string' && isValidDocId(raw['id']) ? raw['id'] : block.kind;
  const specTainted =
    tainted || raw['tainted'] === true || raw['surface_tainted'] === true || raw['surfaceTainted'] === true;
  let description = block.description ?? '';
  if (Array.isArray(raw['atoms'])) {
    for (const atom of raw['atoms']) {
      if (isPlainObject(atom) && typeof atom['template'] === 'string') {
        const text = atom['template'].trim();
        if (text && !CTRL_RE.test(text)) {
          description = text.slice(0, 512);
          break;
        }
      }
    }
  }
  const caps = specTainted
    ? freezeManifest(clampTaintedManifest({ ...block.capabilities, tainted: true }))
    : block.capabilities;
  return Object.freeze<UiDocument>({
    schemaVersion: 1,
    id: rawId,
    title: rawTitle,
    capabilities: caps,
    root: Object.freeze<UiNode>({
      id: 'root',
      tag: 'imp-state-card',
      props: Object.freeze({
        kind: 'empty',
        title: rawTitle,
        ...(description ? { description } : {}),
      }),
    }),
  });
}

function resolveDeclarativeDocument(
  paradigm: string,
  raw: unknown,
  block: BlockKindDescriptor,
  tainted: boolean,
): UiDocument | null {
  if (paradigm === PARADIGM_DOC_V1) {
    return normalizeUiDocumentJson(raw, block, tainted);
  }
  if (paradigm === PARADIGM_VIEW_V1) {
    if (isPlainObject(raw) && raw['schemaVersion'] === 1) {
      return normalizeUiDocumentJson(raw, block, tainted);
    }
    return lowerViewSpecSummaryDocument(raw, block, tainted);
  }
  return null;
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

/** Creates Workbench's fail-closed `<imp-frame>` factory and non-1P Stage-A block reconciler. */
export function createWorkbenchFrameHost(opts: WorkbenchFrameHostOptions): WorkbenchFrameHost {
  const pluginsByName = new Map<string, PluginAssetRecord>();
  const pluginsByPrefix = new Map<string, PluginAssetRecord>();
  const managedBlocks = new Map<string, ManagedSandboxedBlock>();
  const disabledNames = new Set<string>();
  let disposed = false;
  let reconcileSeq = 0;

  const reportError = (msg: string): void => {
    opts.onError?.(msg);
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
    if (managed && disabledNames.has(managed.plugin.name)) {
      throw new WidgetError('E_UNKNOWN_WIDGET', `${kind}: owning plugin is disabled`);
    }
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

  const frameFactory: SandboxFrameFactory = (root: HTMLElement, req: SandboxFrameRequest): void => {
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
    const frame = doc.createElement(IMP_FRAME_TAG) as ImpFrame;
    frame.dataset['blockKind'] = req.kind;
    frame.title = title;
    frame.protocol = 'imp';
    frame.maxHeight = 'fill';
    frame.capabilities = req.capabilities();
    frame.hostBridge = opts.getBridge();
    frame.srcUrl = srcUrl;

    const syncCaps = (): void => {
      if (req.signal.aborted) return;
      frame.capabilities = req.capabilities();
    };

    const MO = globalThis.MutationObserver;
    const taintObserver = MO
      ? new MO(() => {
          syncCaps();
        })
      : null;
    taintObserver?.observe(root, { attributes: true, attributeFilter: ['data-tainted'] });

    frame.addEventListener('imp-ready', () => {
      if (req.signal.aborted) return;
      syncCaps();
      frame.sendParams(req.params.peek());
    }, { signal: req.signal });

    if (opts.onFrameChord) {
      const handleChord = opts.onFrameChord;
      frame.addEventListener('imp-frame-chord', (ev: Event) => {
        if (req.signal.aborted) return;
        const detail = (ev as CustomEvent<FrameChordEventDetail>).detail;
        if (detail && typeof detail.chord === 'string') {
          handleChord(detail, frame);
        }
      }, { signal: req.signal });
    }

    const unsubParams = req.params.subscribe((next: JsonObject) => {
      if (req.signal.aborted) return;
      syncCaps();
      frame.sendParams(next);
    });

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
      managedBlocks.delete(managed.kind);
      managed.ac.abort();
      reportError(`block ${managed.kind}: refused to shadow first-party widget`);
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
      managedBlocks.delete(managed.kind);
      managed.ac.abort();
      reportError(`block ${managed.kind}: ${err instanceof Error ? err.message : String(err)}`);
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
    if (!isPluginSha16(plugin.sha16) || !isValidBlockRelPath(specRef) || EXEC_EXT_RE.test(specRef)) {
      return null;
    }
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

  const reconcileDisabled = (disabled: readonly string[]): void => {
    disabledNames.clear();
    for (const raw of disabled) {
      if (typeof raw === 'string' && raw.trim()) disabledNames.add(raw.trim());
    }
    if (disabledNames.size === 0) return;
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
    disabledNames.clear();
    for (const raw of disabled) {
      if (typeof raw === 'string' && raw.trim()) disabledNames.add(raw.trim());
    }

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
      const record: PluginAssetRecord = Object.freeze({
        name: entry.name,
        sha16: hasSha16 ? entry.sha16 : '',
        trust,
        ring,
        tainted,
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
        const sig = blockSignature(record, { ...block, capabilities: effectiveCaps }, selected, blockTainted);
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
          ...(block.description !== undefined ? { description: block.description } : {}),
          ...(block.icon !== undefined ? { icon: block.icon } : {}),
          capabilities: effectiveCaps,
          ...(block.paramsSchema !== undefined ? { paramsSchema: block.paramsSchema } : {}),
        };

        if (selected.mode === 'frame') {
          commitSandboxedRegistration(managed, {
            ...baseFields,
            mode: 'frame',
            entry: selected.entry,
          });
        } else if (selected.specRef === undefined) {
          commitSandboxedRegistration(managed, {
            ...baseFields,
            mode: 'spec',
            spec: buildFallbackDeclarativeDocument({ ...block, capabilities: effectiveCaps }, blockTainted),
          });
        } else {
          const specRef = selected.specRef;
          const offer = selected.offer;
          const scopedBlock: BlockKindDescriptor = { ...block, capabilities: effectiveCaps };
          asyncTasks.push(
            fetchDeclarativeSpec(record, scopedBlock, offer, specRef, blockTainted, blockAc.signal).then((doc) => {
              if (disposed || seq !== reconcileSeq || blockAc.signal.aborted) return;
              if (managedBlocks.get(managed.kind) !== managed) return;
              if (!doc) {
                managedBlocks.delete(managed.kind);
                blockAc.abort();
                reportError(`block ${managed.kind}: failed to load verified declarative spec (${specRef})`);
                return;
              }
              commitSandboxedRegistration(managed, {
                ...baseFields,
                mode: 'spec',
                spec: doc,
              });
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

  return Object.freeze<WorkbenchFrameHost>({
    frameFactory,
    resolveFrameSrcUrl,
    registerSandboxedWidget(manifest, regOpts) {
      registerNonFirstPartyWidget(opts.getRegistry(), manifest, regOpts);
    },
    reconcileManifest,
    reconcileDisabled,
    managedBlockKinds: () => Object.freeze([...managedBlocks.keys()].filter((k) => managedBlocks.get(k)?.registered)),
    getPluginRecord: (nameOrPrefix: string) =>
      pluginsByName.get(nameOrPrefix) ?? pluginsByPrefix.get(pluginBlockPrefix(nameOrPrefix)),
    dispose,
  });
}
