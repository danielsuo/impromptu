// Live `ui_construct` progressive mount host, reload/offline hydration, and `DeclarativeCommand.call`
// routing for Workbench (specs/blocks.md, G2, M1(c)).
import type { EventSourceLike, ImpClient } from '@imp/core/host/client';
import {
  type DispatchResult,
  type Dispatcher,
  validateJsonSchema,
} from '@imp/core/dispatch';
import {
  type Capability,
  type CapabilityManifest,
  type ConfirmIntent,
  type DoorClass,
  FIRST_PARTY_MANIFEST,
  clampTaintedManifest,
  isReadOnlyCapability,
} from '@imp/core/doors';
import { isElementInert, isElementVisible, resolvePaneId } from '@imp/core/focus';
import {
  type CallActionRequest,
  type JsonObject,
  type JsonValue,
  type MountDocumentResult,
  MountError,
  type NodeQuerySpec,
  type QueryResult,
  type ReadonlySignal,
  type TableQuerySpec,
  type UiDocument,
  type UiPatch,
  type UiState,
  type VerifyDiagnostic,
  checkManifestCeiling,
  freezeManifest,
  guardState,
  hasProtoKey,
  intersectManifests,
  isPlainObject,
  isProtoKey,
  isValidCapability,
  isValidDocId,
  isValidManifest,
  mountDocument,
  sanitizeRecord,
} from '@imp/core/mount';
import { effect, untrack } from '@imp/core/reactive';
import { isValidClientOpId, parseLastEventId } from '@imp/core/host/store';
import type { WebMcpRegistry } from '@imp/core/webmcp/registry';
import {
  type MountWidgetRequest,
  type MountedWidget,
  type RegisterWidgetOptions,
  WidgetError,
  type WidgetManifest,
  type WidgetRecord,
  type WidgetRegistry,
  type WidgetTrust,
  wrapCapabilityState,
} from '@imp/core/widgets';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { defineButton } from '@imp/components/button';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import type { ImpMarkdown } from '@imp/components/markdown';
import { slidePane } from '@imp/components/pane';
import { cancelPaneSlide } from '@imp/components/scroll_helpers';
import { type StickySectionsHandle, attachStickySections } from '@imp/components/section';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';

import { parseBlockCapabilityManifest } from './frame_host';
import {
  UNAVAILABLE_OFFLINE,
  makeOfflineOneWayError,
  snapPageKey,
} from './offline_cache';

export const UI_CONSTRUCT_EVENT_KIND = 'ui.construct';
export const UI_CONSTRUCT_SSE_EVENT = 'ui_construct';
export const UI_CONSTRUCT_NODE_KIND = 'ui_construction';
export const UI_CONSTRUCT_SNAP_KEY = snapPageKey('ui_constructions');
const UI_CONSTRUCT_HOST_ID = 'imp-wb-construct';
export const MAX_UI_CONSTRUCTIONS = 50;
const MAX_DISMISSED_CONSTRUCTIONS = 64;

export type UiConstructStage = 'shell' | 'skeleton' | 'controls' | 'live' | 'error';
export type UiConstructTarget = 'split' | 'tab';
export type UiConstructIngestOutcome = 'applied' | 'duplicate' | 'stale' | 'ignored';
export type UiConstructIngestSource = 'sse' | 'node' | 'snapshot' | 'cache';

export interface UiConstructSnapshot {
  readonly sessionId: string;
  readonly stage: UiConstructStage;
  readonly title: string;
  readonly statusText: string;
  readonly target: UiConstructTarget;
  readonly updatedAt: number;
  readonly version?: number;
  readonly seq?: number;
  readonly storeId?: string;
  readonly agent?: string;
  readonly sourceMessageId?: string;
  readonly savedPath?: string;
  readonly savedWidgetKind?: string;
  readonly tainted: boolean;
  readonly uiDocument: UiDocument | null;
  readonly uiPatches: readonly UiPatch[];
  readonly manifest: CapabilityManifest | null;
  readonly manifestError?: string;
  readonly fingerprint: string;
}

export interface UiConstructSessionInfo {
  readonly sessionId: string;
  readonly stage: UiConstructStage;
  readonly title: string;
  readonly statusText: string;
  readonly target: UiConstructTarget;
  readonly trust: 'sandboxed';
  readonly tainted: boolean;
  readonly dismissed: boolean;
  readonly updatedAt: number;
  readonly version?: number;
  readonly seq?: number;
  readonly savedPath?: string;
  readonly savedWidgetKind?: string;
  readonly capabilities: CapabilityManifest;
  readonly mountCount: number;
  readonly patchCount: number;
  readonly lastErrorCode?: string;
}

export interface UiConstructNodeInput {
  readonly id: string;
  readonly tags: readonly string[];
  readonly body?: unknown;
  readonly version?: number;
  readonly updated_at?: number;
  readonly deleted?: boolean;
  readonly store_id?: string;
}

export interface PluginActionTarget {
  readonly plugin: string;
  readonly kind: string;
  readonly action: string;
}

export interface WorkbenchCallActionInput {
  readonly clientOpId: string;
  readonly commandId: string;
  readonly method: string;
  readonly args: JsonObject;
  readonly door: DoorClass;
  readonly storeId: string;
  readonly blockKind?: string;
  readonly scopeId: string;
  readonly signal?: AbortSignal;
}

export interface DispatchConfirmTracker {
  consume(clientOpId: string): boolean;
}

export interface CreateDeclarativeCallActionOptions {
  readonly scopeId: string;
  readonly trust: WidgetTrust;
  readonly blockKind?: string;
  readonly getManifest: () => CapabilityManifest;
  readonly isTainted?: () => boolean;
  readonly isOffline: () => boolean;
  readonly getStoreId: () => string;
  readonly confirmTracker?: DispatchConfirmTracker;
  readonly confirm?: (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>;
  readonly execute: (input: WorkbenchCallActionInput) => Promise<unknown>;
  readonly signal?: AbortSignal;
}

export interface WrapDeclarativeWidgetRegistryOptions {
  readonly state: UiState;
  readonly dispatcher: Dispatcher;
  readonly webmcp?: WebMcpRegistry;
  readonly isOffline: () => boolean;
  readonly offlineSignal?: ReadonlySignal<boolean>;
  readonly isSurfaceTainted?: (el: Element | null) => boolean;
  readonly getStoreId: () => string;
  readonly confirmTracker?: DispatchConfirmTracker;
  readonly confirm?: (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>;
  readonly executeAction: (input: WorkbenchCallActionInput) => Promise<unknown>;
  readonly onDispatchFailure?: (info: {
    readonly scopeId: string;
    readonly commandId: string;
    readonly code: string;
    readonly message: string;
  }) => void;
  readonly onError?: (err: unknown, paneId: string, kind: string) => void;
}

export interface ConstructStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface WorkbenchConstructHostOptions {
  readonly doc: Document;
  readonly container?: HTMLElement;
  readonly state: UiState;
  readonly dispatcher: Dispatcher;
  readonly webmcp?: WebMcpRegistry;
  readonly signal: AbortSignal;
  readonly isOffline: () => boolean;
  readonly offlineSignal?: ReadonlySignal<boolean>;
  readonly isSurfaceTainted?: (el: Element | null) => boolean;
  readonly getStoreId: () => string;
  readonly confirmTracker?: DispatchConfirmTracker;
  readonly confirm?: (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>;
  readonly executeAction: (input: WorkbenchCallActionInput) => Promise<unknown>;
  readonly storage?: ConstructStorageLike | null;
  readonly dismissedStorageKey?: string;
  readonly onPersistSnapshot?: (serialized: readonly JsonObject[]) => void;
  readonly onNotify?: (info: {
    readonly title: string;
    readonly tone: 'neutral' | 'warn' | 'danger';
    readonly code: string;
  }) => void;
  readonly onError?: (message: string) => void;
  readonly fetchState?: (signal: AbortSignal) => Promise<unknown>;
}

export interface WorkbenchConstructHost {
  readonly element: HTMLElement;
  isOpen(): boolean;
  activeSessionId(): string | null;
  activeTarget(): UiConstructTarget | null;
  listSessions(): readonly UiConstructSessionInfo[];
  getSession(sessionId: string): UiConstructSessionInfo | undefined;
  selectSession(sessionId: string): boolean;
  setTarget(sessionId: string, target: UiConstructTarget): boolean;
  dismiss(sessionId: string): boolean;
  dismissActive(): boolean;
  reopen(sessionId: string): boolean;
  handleEvent(
    payload: unknown,
    opts?: { readonly seq?: number; readonly source?: UiConstructIngestSource },
  ): UiConstructIngestOutcome;
  handleNode(
    node: UiConstructNodeInput,
    opts?: { readonly seq?: number; readonly source?: UiConstructIngestSource },
  ): UiConstructIngestOutcome;
  handleNodeDeleted(nodeId: string): boolean;
  hydrateSnapshot(
    raw: unknown,
    opts?: {
      readonly authoritative?: boolean;
      readonly asOfSeq?: number;
      readonly source?: 'snapshot' | 'cache';
    },
  ): number;
  hydrateFromState(): Promise<number>;
  serializeForCache(): readonly JsonObject[];
  syncOffline(): void;
  reset(opts?: { readonly clearDismissed?: boolean }): void;
  dispose(): void;
}

interface DismissedMarker {
  readonly updatedAt: number;
  readonly stage: UiConstructStage;
  readonly digest: string;
  readonly version?: number;
}

interface SessionRecord {
  snapshot: UiConstructSnapshot;
  version: number | undefined;
  versionExact: boolean;
  seq: number | undefined;
  eventSeq: number | undefined;
  targetOverride: UiConstructTarget | undefined;
  dismissed: boolean;
  panelEl: HTMLElement | null;
  errorSlot: HTMLElement | null;
  mountSlot: HTMLElement | null;
  mountBox: HTMLElement | null;
  mountAc: AbortController | null;
  mountHandle: Extract<MountDocumentResult, { readonly ok: true }> | null;
  mountedManifest: CapabilityManifest;
  stickyOptOutIds: ReadonlySet<string>;
  hasCommandsOrQueries: boolean;
  hasStatefulDefs: boolean;
  mountCount: number;
  patchCount: number;
  lastErrorCode: string | undefined;
  lastErrorMessage: string | undefined;
  order: number;
}

const SESSION_ID_RE = /^[A-Za-z0-9._-]{1,96}$/;
const CALL_METHOD_RE = /^[a-zA-Z][a-zA-Z0-9_-]*(?:\.[a-zA-Z][a-zA-Z0-9_-]*)+$/;
const PLUGIN_IDENT_RE = /^[A-Za-z0-9_-]{1,128}$/;
const BIDI_RE = /[\u202A-\u202E\u2066-\u2069\u200E\u200F\u061C]/g;
const CTRL_WS_RE = /[\x00-\x1f\x7f\s]+/g;
const MAX_TITLE_LEN = 160;
const MAX_STATUS_LEN = 400;
const MAX_JSON_DEPTH = 48;
const MAX_PATCHES = 512;

const STAGE_RANK: Readonly<Record<UiConstructStage, number>> = Object.freeze({
  shell: 0,
  skeleton: 1,
  controls: 2,
  live: 3,
  error: 4,
});

const STAGE_LABEL: Readonly<Record<UiConstructStage, string>> = Object.freeze({
  shell: 'Opening',
  skeleton: 'Layout',
  controls: 'Controls',
  live: 'Live',
  error: 'Error',
});

const STAGE_TONE: Readonly<Record<UiConstructStage, BadgeTone>> = Object.freeze({
  shell: 'info',
  skeleton: 'info',
  controls: 'accent',
  live: 'ok',
  error: 'danger',
});

const DEFAULT_STAGE_STATUS: Readonly<Record<UiConstructStage, string>> = Object.freeze({
  shell: 'Opening blueprint frame\u2026',
  skeleton: 'Staging layout regions\u2026',
  controls: 'Affixing interactive controls\u2026',
  live: 'Live \u2014 bound to Store SSE',
  error: 'Unable to build requested view',
});

const BASE_SANDBOX_READ_MANIFEST: CapabilityManifest = freezeManifest({
  capabilities: ['ui.read'],
});

const BASE_TAINTED_READ_MANIFEST: CapabilityManifest = freezeManifest({
  capabilities: ['ui.read'],
  tainted: true,
});

// Lazy component loaders keyed by canonical tag (0 extra JS fetched on cold boot with 0 blocks).
const COMPONENT_LOADERS: Readonly<Record<string, () => Promise<unknown>>> = Object.freeze({
  'imp-badge': () => import('@imp/components/badge'),
  'imp-button': () => import('@imp/components/button'),
  'imp-callout': () => import('@imp/components/callout'),
  'imp-chip': () => import('@imp/components/chip'),
  'imp-feed': () => import('@imp/components/feed'),
  'imp-filter-box': () => import('@imp/components/filter_box'),
  'imp-grid': () => import('@imp/components/grid'),
  'imp-kpi': () => import('@imp/components/kpi'),
  'imp-list': () => import('@imp/components/list'),
  'imp-markdown': () => import('@imp/components/markdown'),
  'imp-message': () => import('@imp/components/message'),
  'imp-plot': () => import('@imp/components/plot'),
  'imp-row': () => import('@imp/components/row'),
  'imp-section': () => import('@imp/components/section'),
  'imp-select': () => import('@imp/components/select'),
  'imp-skeleton': () => import('@imp/components/skeleton'),
  'imp-sparkline': () => import('@imp/components/sparkline'),
  'imp-split': () => import('@imp/components/split'),
  'imp-stack': () => import('@imp/components/stack'),
  'imp-state-card': () => import('@imp/components/state_card'),
  'imp-table': () => import('@imp/components/table'),
  'imp-toolbar': () => import('@imp/components/toolbar'),
});

const pendingComponentLoads = new Map<string, Promise<void>>();

function isUiConstructStage(v: unknown): v is UiConstructStage {
  return v === 'shell' || v === 'skeleton' || v === 'controls' || v === 'live' || v === 'error';
}

function isUiConstructTarget(v: unknown): v is UiConstructTarget {
  return v === 'split' || v === 'tab';
}

function isValidConstructSessionId(v: unknown): v is string {
  if (typeof v !== 'string') return false;
  const t = v.trim();
  return t.length > 0 && SESSION_ID_RE.test(t) && !isProtoKey(t);
}

/** Matches `clients/web/core/mount.ts` `isMethod` and `clients/web/src/view_compiler.rs` `is_valid_call_method`. */
function isValidCallMethod(v: unknown): v is string {
  return (
    typeof v === 'string'
    && v.length <= 128
    && CALL_METHOD_RE.test(v)
    && v.split('.').every((seg) => !isProtoKey(seg))
  );
}

function isNonNegSafeInt(v: unknown): v is number {
  return typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
}

function sanitizeInlineText(raw: unknown, maxLen: number): string {
  if (typeof raw !== 'string') return '';
  return raw.replace(BIDI_RE, '').replace(CTRL_WS_RE, ' ').trim().slice(0, maxLen);
}

function cloneCleanJson(v: unknown, depth = 0): JsonValue | undefined {
  if (v === null || typeof v === 'string' || typeof v === 'boolean') return v;
  if (typeof v === 'number') return Number.isFinite(v) ? v : undefined;
  if (depth > MAX_JSON_DEPTH) return undefined;
  if (Array.isArray(v)) {
    const out: JsonValue[] = [];
    for (const item of v) {
      const c = cloneCleanJson(item, depth + 1);
      if (c === undefined) return undefined;
      out.push(c);
    }
    return out;
  }
  if (!isPlainObject(v)) return undefined;
  const out: Record<string, JsonValue> = {};
  for (const k of Object.getOwnPropertyNames(v)) {
    if (isProtoKey(k)) return undefined;
    const val = v[k];
    if (val === undefined) continue;
    const c = cloneCleanJson(val, depth + 1);
    if (c === undefined) return undefined;
    out[k] = c;
  }
  return out;
}

function stableStringify(v: unknown, depth = 0): string {
  if (v === null || typeof v !== 'object') return JSON.stringify(v ?? null);
  if (depth > MAX_JSON_DEPTH + 4) return 'null';
  if (Array.isArray(v)) {
    return `[${v.map((item) => stableStringify(item, depth + 1)).join(',')}]`;
  }
  const rec = v as Record<string, unknown>;
  const keys = Object.keys(rec).sort();
  const parts: string[] = [];
  for (const k of keys) {
    const val = rec[k];
    if (val === undefined) continue;
    parts.push(`${JSON.stringify(k)}:${stableStringify(val, depth + 1)}`);
  }
  return `{${parts.join(',')}}`;
}

function isTaintFlagged(obj: Record<string, unknown>): boolean {
  return obj['tainted'] === true || obj['surface_tainted'] === true || obj['surfaceTainted'] === true;
}

function isTaintSafeCommand(cmd: unknown): boolean {
  if (!isPlainObject(cmd) || cmd['door'] !== 'read') return false;
  if (isPlainObject(cmd['op']) && Object.hasOwn(cmd['op'], 'call')) return false;
  const caps = cmd['capabilities'];
  return Array.isArray(caps) && caps.every((k) => isValidCapability(k) && isReadOnlyCapability(k));
}

function stripTaintedNodeOpenBindings(node: Record<string, JsonValue>, depth = 0): void {
  if (depth > 20) return;
  const on = node['on'];
  if (isPlainObject(on)) {
    const nextOn: Record<string, JsonValue> = {};
    let kept = 0;
    for (const [ev, binding] of Object.entries(on)) {
      if (isPlainObject(binding) && Object.hasOwn(binding, 'open')) continue;
      nextOn[ev] = binding as JsonValue;
      kept += 1;
    }
    if (kept > 0) node['on'] = nextOn;
    else delete node['on'];
  }
  const each = node['each'];
  if (isPlainObject(each) && isPlainObject(each['template'])) {
    stripTaintedNodeOpenBindings(each['template'] as Record<string, JsonValue>, depth + 1);
  }
  const children = node['children'];
  if (Array.isArray(children)) {
    for (const ch of children) {
      if (isPlainObject(ch)) stripTaintedNodeOpenBindings(ch as Record<string, JsonValue>, depth + 1);
    }
  }
}

/**
 * Parses and enforces a strictly `sandboxed` `CapabilityManifest` for a `ui_construct` document
 * (never `FIRST_PARTY_MANIFEST`; rejects wildcards, `agent.spawn`, `shell`, bare `plugin.action`,
 * and strips `ui.layout`/`ui.clipboard`; clamps `tainted` to read-only).
 */
export function parseSandboxedConstructManifest(
  raw: unknown,
  forceTainted = false,
): CapabilityManifest | null {
  if (raw === undefined) {
    return forceTainted ? BASE_TAINTED_READ_MANIFEST : BASE_SANDBOX_READ_MANIFEST;
  }
  const parsed = parseBlockCapabilityManifest(raw, { firstParty: false, forceTainted });
  if (!parsed) return null;
  const filtered = parsed.capabilities.filter((c) => c !== 'ui.layout' && c !== 'ui.clipboard');
  if (!filtered.includes('ui.read')) filtered.unshift('ui.read');
  const next: CapabilityManifest = {
    capabilities: filtered,
    ...(parsed.reads ? { reads: parsed.reads } : {}),
    ...(parsed.writes ? { writes: parsed.writes } : {}),
    ...(parsed.tainted ? { tainted: true } : {}),
  };
  return freezeManifest(next.tainted ? clampTaintedManifest(next) : next);
}

function manifestCovers(host: CapabilityManifest, next: CapabilityManifest): boolean {
  if (host.tainted && !next.tainted) return false;
  if (checkManifestCeiling(host, next) !== null) return false;
  for (const cap of next.capabilities) {
    if (cap.startsWith('plugin.action:') && !host.capabilities.includes(cap)) return false;
  }
  return true;
}

function normalizeConstructDocument(
  raw: unknown,
  forceTainted: boolean,
): {
  readonly doc: UiDocument | null;
  readonly manifest: CapabilityManifest | null;
  readonly tainted: boolean;
  readonly error?: string;
} {
  if (raw === undefined || raw === null) {
    return {
      doc: null,
      manifest: forceTainted ? BASE_TAINTED_READ_MANIFEST : BASE_SANDBOX_READ_MANIFEST,
      tainted: forceTainted,
    };
  }
  if (!isPlainObject(raw) || raw['schemaVersion'] !== 1 || hasProtoKey(raw, MAX_JSON_DEPTH)) {
    return { doc: null, manifest: null, tainted: forceTainted, error: 'E_INVALID_DOC' };
  }
  if (!isValidDocId(raw['id']) || (raw['title'] !== undefined && typeof raw['title'] !== 'string')) {
    return { doc: null, manifest: null, tainted: forceTainted, error: 'E_INVALID_DOC' };
  }
  if (typeof raw['root'] !== 'string' && !isPlainObject(raw['root'])) {
    return { doc: null, manifest: null, tainted: forceTainted, error: 'E_INVALID_DOC' };
  }
  const clean = cloneCleanJson(raw);
  if (!clean || !isPlainObject(clean)) {
    return { doc: null, manifest: null, tainted: forceTainted, error: 'E_INVALID_DOC' };
  }
  const docObj = clean as Record<string, JsonValue>;
  const rawCaps = docObj['capabilities'];
  const docTainted = forceTainted || (isPlainObject(rawCaps) && rawCaps['tainted'] === true);
  const manifest = parseSandboxedConstructManifest(rawCaps, docTainted);
  if (!manifest) {
    return { doc: null, manifest: null, tainted: docTainted, error: 'E_CAPABILITY_DENIED' };
  }
  if (rawCaps !== undefined || docTainted) {
    docObj['capabilities'] = {
      capabilities: [...manifest.capabilities],
      ...(manifest.reads ? { reads: [...manifest.reads] } : {}),
      ...(manifest.writes ? { writes: [...manifest.writes] } : {}),
      ...(manifest.tainted ? { tainted: true } : {}),
    };
  }
  if (docTainted) {
    if (Array.isArray(docObj['commands'])) {
      docObj['commands'] = docObj['commands'].filter(isTaintSafeCommand);
    }
    if (isPlainObject(docObj['root'])) {
      stripTaintedNodeOpenBindings(docObj['root'] as Record<string, JsonValue>);
    }
    if (Array.isArray(docObj['nodes'])) {
      for (const n of docObj['nodes']) {
        if (isPlainObject(n)) stripTaintedNodeOpenBindings(n as Record<string, JsonValue>);
      }
    }
  }
  return {
    doc: docObj as unknown as UiDocument,
    manifest,
    tainted: docTainted,
  };
}

function normalizeConstructPatches(
  raw: unknown,
  tainted: boolean,
  manifest: CapabilityManifest | null,
): readonly UiPatch[] {
  if (!Array.isArray(raw) || raw.length === 0 || raw.length > MAX_PATCHES) return Object.freeze([]);
  const out: UiPatch[] = [];
  for (const item of raw) {
    if (!isPlainObject(item) || typeof item['op'] !== 'string' || hasProtoKey(item, MAX_JSON_DEPTH)) {
      return Object.freeze([]);
    }
    const clean = cloneCleanJson(item);
    if (!clean || !isPlainObject(clean)) return Object.freeze([]);
    const p = clean as Record<string, JsonValue>;
    if (p['op'] === 'doc.init' && p['capabilities'] !== undefined) {
      if (!manifest) return Object.freeze([]);
      p['capabilities'] = {
        capabilities: [...manifest.capabilities],
        ...(manifest.reads ? { reads: [...manifest.reads] } : {}),
        ...(manifest.writes ? { writes: [...manifest.writes] } : {}),
        ...(manifest.tainted ? { tainted: true } : {}),
      };
    } else if (tainted && p['op'] === 'command.upsert') {
      if (!isTaintSafeCommand(p['command'])) continue;
    } else if (tainted && p['op'] === 'node.upsert' && isPlainObject(p['node'])) {
      stripTaintedNodeOpenBindings(p['node'] as Record<string, JsonValue>);
    }
    out.push(p as unknown as UiPatch);
  }
  return Object.freeze(out);
}

/**
 * Parses a raw `ui_construct` SSE payload, `ui.construct` Store event payload, or `ui_construction`
 * Store node (`{ id, tags, version, updated_at, body }`) into a validated `UiConstructSnapshot`.
 */
export function parseUiConstructSnapshot(
  raw: unknown,
  meta?: { readonly seq?: number; readonly version?: number; readonly updatedAt?: number; readonly storeId?: string },
): UiConstructSnapshot | null {
  if (!isPlainObject(raw)) return null;
  if (raw['deleted'] === true) return null;

  let body: Record<string, unknown> = raw;
  let nodeId: string | undefined;
  let version = isNonNegSafeInt(meta?.version) ? meta.version : undefined;
  let outerUpdatedAt = typeof meta?.updatedAt === 'number' && Number.isFinite(meta.updatedAt) ? meta.updatedAt : undefined;
  let storeId = typeof meta?.storeId === 'string' && meta.storeId.trim() ? meta.storeId.trim() : undefined;

  if (Array.isArray(raw['tags']) || isPlainObject(raw['body'])) {
    if (Array.isArray(raw['tags']) && !raw['tags'].includes(UI_CONSTRUCT_NODE_KIND)) return null;
    if (!isPlainObject(raw['body'])) return null;
    body = raw['body'];
    if (typeof raw['id'] === 'string') nodeId = raw['id'];
    if (version === undefined && isNonNegSafeInt(raw['version'])) version = raw['version'];
    if (outerUpdatedAt === undefined && typeof raw['updated_at'] === 'number' && Number.isFinite(raw['updated_at'])) {
      outerUpdatedAt = raw['updated_at'];
    }
    if (!storeId && typeof raw['store_id'] === 'string' && raw['store_id'].trim()) {
      storeId = raw['store_id'].trim();
    }
  }

  if (!storeId && typeof body['store_id'] === 'string' && body['store_id'].trim()) {
    storeId = body['store_id'].trim();
  }
  const rawSid = body['session_id'] ?? nodeId;
  if (!isValidConstructSessionId(rawSid)) return null;
  const sessionId = rawSid.trim();

  const stage = body['stage'];
  if (!isUiConstructStage(stage)) return null;

  const title = sanitizeInlineText(body['title'], MAX_TITLE_LEN) || 'Constructing View';
  const statusText = sanitizeInlineText(body['status_text'], MAX_STATUS_LEN) || DEFAULT_STAGE_STATUS[stage];
  const target: UiConstructTarget = isUiConstructTarget(body['target']) ? body['target'] : 'split';
  const bodyUpdated = typeof body['updated_at'] === 'number' && Number.isFinite(body['updated_at'])
    ? body['updated_at']
    : undefined;
  const updatedAt = Math.max(0, Math.trunc(bodyUpdated ?? outerUpdatedAt ?? 0));
  if (version === undefined && isNonNegSafeInt(body['version'])) version = body['version'];
  const seq = isNonNegSafeInt(meta?.seq)
    ? meta.seq
    : (isNonNegSafeInt(body['event_seq']) ? body['event_seq'] : undefined);

  const agent = sanitizeInlineText(body['agent'], 128) || undefined;
  const sourceMessageId = sanitizeInlineText(body['source_message_id'], 96) || undefined;
  const savedPath = sanitizeInlineText(body['saved_path'], 512) || undefined;
  const savedWidgetKind = sanitizeInlineText(body['saved_widget_kind'], 128) || undefined;

  const viewSpecTainted = isPlainObject(body['view_spec']) && isTaintFlagged(body['view_spec']);
  const forceTainted = isTaintFlagged(body) || viewSpecTainted;
  const normDoc = normalizeConstructDocument(body['ui_document'], forceTainted);
  const uiPatches = normDoc.manifest
    ? normalizeConstructPatches(body['ui_patches'], normDoc.tainted, normDoc.manifest)
    : Object.freeze([]);

  const fingerprint = stableStringify({
    stage,
    title,
    statusText,
    target,
    updatedAt,
    tainted: normDoc.tainted,
    savedPath: savedPath ?? null,
    savedWidgetKind: savedWidgetKind ?? null,
    manifestError: normDoc.error ?? null,
    uiDocument: normDoc.doc,
  });

  return Object.freeze<UiConstructSnapshot>({
    sessionId,
    stage,
    title,
    statusText,
    target,
    updatedAt,
    ...(version !== undefined ? { version } : {}),
    ...(seq !== undefined ? { seq } : {}),
    ...(storeId !== undefined ? { storeId } : {}),
    ...(agent !== undefined ? { agent } : {}),
    ...(sourceMessageId !== undefined ? { sourceMessageId } : {}),
    ...(savedPath !== undefined ? { savedPath } : {}),
    ...(savedWidgetKind !== undefined ? { savedWidgetKind } : {}),
    tainted: normDoc.tainted,
    uiDocument: normDoc.doc,
    uiPatches,
    manifest: normDoc.manifest,
    ...(normDoc.error !== undefined ? { manifestError: normDoc.error } : {}),
    fingerprint,
  });
}

/**
 * Extracts raw `ui_construction` entries from an `/api/state` payload (`{ ui_constructions }`),
 * a `POST /api/read` `{ Nodes }` response, or a raw array. Returns `null` when absent.
 */
export function extractUiConstructions(raw: unknown): readonly unknown[] | null {
  if (Array.isArray(raw)) return raw;
  if (!isPlainObject(raw)) return null;
  if (Array.isArray(raw['ui_constructions'])) return raw['ui_constructions'];
  if (Array.isArray(raw['Nodes'])) return raw['Nodes'];
  return null;
}

/** Explicitly fetches `ui_constructions` from `GET /api/state` (kept off cold `/` boot). */
export async function fetchUiConstructionsFromState(
  client: ImpClient,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<readonly unknown[]> {
  const sid = opts?.storeId?.trim() ?? '';
  const path = sid && sid !== 'default'
    ? `/api/state?store_id=${encodeURIComponent(sid)}`
    : '/api/state';
  const res = await client.fetch(path, {
    method: 'GET',
    cache: 'no-store',
    headers: { accept: 'application/json' },
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  if (!res.ok) throw new Error(`GET /api/state failed (${res.status})`);
  const json: unknown = await res.json().catch(() => null);
  return extractUiConstructions(json) ?? [];
}

/** Extracts the numeric Store event sequence from an SSE `lastEventId` (scalar or cursor vector). */
function parseSseEventSeq(lastEventId: string | undefined, storeId = 'default'): number | undefined {
  if (!lastEventId || !lastEventId.trim()) return undefined;
  const parsed = parseLastEventId(lastEventId);
  if (parsed.sinceSeq !== undefined) return parsed.sinceSeq;
  const hit = parsed.cursors.find((c) => c.storeId === storeId);
  return hit?.sinceSeq;
}

/** Attaches a named `event: ui_construct` listener onto an existing `EventSourceLike` stream. */
export function attachUiConstructSseListener(
  es: EventSourceLike,
  onFrame: (payload: Record<string, unknown>, seq: number | undefined) => void,
  getStoreId: () => string = () => 'default',
): void {
  es.addEventListener(UI_CONSTRUCT_SSE_EVENT, (ev: MessageEvent) => {
    const raw = ev?.data;
    if (typeof raw !== 'string' || !raw) return;
    try {
      const parsed: unknown = JSON.parse(raw);
      if (!isPlainObject(parsed)) return;
      const sid = typeof parsed['store_id'] === 'string' && parsed['store_id'].trim()
        ? parsed['store_id'].trim()
        : getStoreId();
      const seq = parseSseEventSeq(typeof ev.lastEventId === 'string' ? ev.lastEventId : undefined, sid);
      onFrame(parsed, seq);
    } catch {
      // Ignore malformed non-JSON SSE frames.
    }
  });
}

/** Compares an incoming `UiConstructSnapshot` against the currently tracked session state. */
function classifyConstructUpdate(
  current: {
    readonly snapshot: UiConstructSnapshot;
    readonly version?: number | undefined;
    readonly versionExact: boolean;
    readonly seq?: number | undefined;
    readonly eventSeq?: number | undefined;
  },
  incoming: UiConstructSnapshot,
  opts?: { readonly source?: UiConstructIngestSource; readonly asOfSeq?: number },
): 'apply' | 'duplicate' | 'stale' {
  if (incoming.fingerprint === current.snapshot.fingerprint) return 'duplicate';
  if (incoming.seq !== undefined) {
    if (current.seq !== undefined && incoming.seq <= current.seq) return 'stale';
    // Only trust strictly higher `seq` to force-apply over `updatedAt`/stage when comparing two
    // inline SSE events (a `node.put` read-through can carry a newer body under an earlier seq).
    if (
      opts?.source !== 'node'
      && current.eventSeq !== undefined
      && incoming.seq > current.eventSeq
    ) {
      return 'apply';
    }
  }
  if (
    opts?.source === 'snapshot'
    && opts.asOfSeq !== undefined
    && current.seq !== undefined
    && opts.asOfSeq < current.seq
  ) {
    return 'stale';
  }
  if (incoming.version !== undefined && current.version !== undefined) {
    if (incoming.version <= current.version) return 'stale';
    if (current.versionExact) return 'apply';
  }
  if (incoming.updatedAt !== current.snapshot.updatedAt) {
    return incoming.updatedAt > current.snapshot.updatedAt ? 'apply' : 'stale';
  }
  const inRank = STAGE_RANK[incoming.stage];
  const curRank = STAGE_RANK[current.snapshot.stage];
  if (inRank !== curRank) return inRank > curRank ? 'apply' : 'stale';
  return opts?.source === 'cache' ? 'stale' : 'apply';
}

function compactDigest(text: string): string {
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < text.length; i++) {
    const ch = text.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 0x01000193);
    h2 = Math.imul(h2 ^ (ch + (i & 0xff)), 0x85ebca6b);
  }
  return `${text.length.toString(36)}:${(h1 >>> 0).toString(36)}:${(h2 >>> 0).toString(36)}`;
}

function isDismissedByMarker(marker: DismissedMarker | undefined, snap: UiConstructSnapshot): boolean {
  if (!marker) return false;
  if (marker.digest === compactDigest(snap.fingerprint)) return true;
  if (marker.version !== undefined && snap.version !== undefined) {
    return snap.version <= marker.version;
  }
  if (snap.updatedAt !== marker.updatedAt) return snap.updatedAt < marker.updatedAt;
  return STAGE_RANK[snap.stage] <= STAGE_RANK[marker.stage];
}

function serializeSnapshotNode(rec: SessionRecord): JsonObject {
  const s = rec.snapshot;
  const body: Record<string, JsonValue> = {
    session_id: s.sessionId,
    stage: s.stage,
    title: s.title,
    status_text: s.statusText,
    target: s.target,
    updated_at: s.updatedAt,
    ...(s.agent !== undefined ? { agent: s.agent } : {}),
    ...(s.sourceMessageId !== undefined ? { source_message_id: s.sourceMessageId } : {}),
    ...(s.savedPath !== undefined ? { saved_path: s.savedPath } : {}),
    ...(s.savedWidgetKind !== undefined ? { saved_widget_kind: s.savedWidgetKind } : {}),
    ...(s.tainted ? { tainted: true } : {}),
    ...(s.uiDocument ? { ui_document: s.uiDocument as unknown as JsonValue } : {}),
  };
  return {
    id: s.sessionId,
    tags: [UI_CONSTRUCT_NODE_KIND],
    ...(rec.version !== undefined && rec.versionExact ? { version: rec.version } : {}),
    updated_at: s.updatedAt,
    body,
  };
}

/**
 * Resolves a `DeclarativeCommand.call` method (`<plugin>.<kind>.<action>`, or 2-segment
 * `<plugin|kind>.<action>` when bound to a `blockKind`) to the M1 widget-action route segments.
 */
export function parsePluginActionTarget(
  method: string,
  blockKind?: string,
  resolvePluginName?: (prefix: string) => string | undefined,
): PluginActionTarget | null {
  if (!isValidCallMethod(method)) return null;
  const parts = method.split('.');
  let plugin = '';
  let kind = '';
  let action = '';
  if (parts.length >= 3) {
    plugin = parts[0]!;
    kind = parts[1]!;
    action = parts.slice(2).join('.');
  } else if (parts.length === 2 && blockKind) {
    const dot = blockKind.indexOf('.');
    if (dot <= 0 || dot !== blockKind.lastIndexOf('.')) return null;
    const bp = blockKind.slice(0, dot);
    const bk = blockKind.slice(dot + 1);
    if (parts[0] !== bp && parts[0] !== bk) return null;
    plugin = bp;
    kind = bk;
    action = parts[1]!;
  } else {
    return null;
  }
  const resolved = resolvePluginName?.(plugin)?.trim();
  if (resolved) plugin = resolved;
  if (
    !PLUGIN_IDENT_RE.test(plugin)
    || !PLUGIN_IDENT_RE.test(kind)
    || !action
    || isProtoKey(plugin)
    || isProtoKey(kind)
  ) {
    return null;
  }
  return Object.freeze({ plugin, kind, action });
}

/**
 * Executes a `DeclarativeCommand.call` over the existing M1 authenticated server route
 * `POST /api/plugins/widgets/{plugin}/{kind}/action` with `client_op_id` idempotency.
 */
export async function callPluginWidgetActionHttp(
  client: ImpClient,
  input: WorkbenchCallActionInput,
  resolvePluginName?: (prefix: string) => string | undefined,
): Promise<unknown> {
  const target = parsePluginActionTarget(input.method, input.blockKind, resolvePluginName);
  if (!target) {
    throw Object.assign(
      new Error(`Unsupported plugin action target "${input.method}" (expected <plugin>.<kind>.<action>)`),
      { code: 'E_INVALID_ACTION' },
    );
  }
  const sid = input.storeId.trim();
  const base = `/api/plugins/widgets/${encodeURIComponent(target.plugin)}/${encodeURIComponent(target.kind)}/action`;
  const path = sid && sid !== 'default' ? `${base}?store_id=${encodeURIComponent(sid)}` : base;
  const res = await client.fetch(path, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify({
      action: target.action,
      payload: input.args,
      client_op_id: input.clientOpId,
    }),
    ...(input.signal ? { signal: input.signal } : {}),
  });
  const json: unknown = await res.json().catch(() => null);
  if (res.status === 202) {
    return { value: json, outcome: 'unknown' as const };
  }
  const obj = isPlainObject(json) ? json : null;
  if (!res.ok || obj?.['ok'] === false) {
    const msg = typeof obj?.['error'] === 'string' && obj['error'].trim()
      ? obj['error'].trim()
      : `Plugin action "${input.method}" failed (HTTP ${res.status})`;
    const code = typeof obj?.['code'] === 'string' && obj['code'].trim()
      ? obj['code'].trim()
      : (res.status === 403 ? 'E_CAPABILITY_DENIED' : 'E_ACTION_FAILED');
    throw Object.assign(new Error(msg), { code, status: res.status });
  }
  return json;
}

/** Tracks `clientOpId`s that already passed through `Dispatcher`'s sealed `confirm` phase. */
export function createDispatchConfirmTracker(
  dispatcher: Dispatcher,
  signal: AbortSignal,
): DispatchConfirmTracker {
  const active = new Set<string>();
  dispatcher.onDispatch((ev) => {
    if (ev.phase === 'confirm') active.add(ev.clientOpId);
    else if (ev.phase === 'after') active.delete(ev.clientOpId);
  }, signal);
  signal.addEventListener('abort', () => active.clear(), { once: true });
  return {
    consume(clientOpId: string): boolean {
      return active.delete(clientOpId);
    },
  };
}

/**
 * Builds a fail-closed `MountDocumentContext.callAction` handler enforcing exact
 * `plugin.action:<method>` capability (never wildcard on `sandboxed`), taint read-only clamping,
 * proto-key sanitization, `E_OFFLINE_ONE_WAY` offline gating, and sealed `one-way` confirmation.
 */
export function createDeclarativeCallAction(
  opts: CreateDeclarativeCallActionOptions,
): (req: CallActionRequest) => Promise<unknown> {
  const checkTaintAndCap = (method: string): Capability => {
    const mf = opts.getManifest();
    if (mf.tainted === true || opts.isTainted?.()) {
      throw new MountError('E_TAINT_BLOCKED', method);
    }
    if (!isValidCallMethod(method)) {
      throw new MountError('E_CAPABILITY_DENIED', method);
    }
    const actCap: Capability = `plugin.action:${method}`;
    const allowed = opts.trust === 'first-party' && mf === FIRST_PARTY_MANIFEST
      ? true
      : (isValidCapability(actCap) && !actCap.endsWith(':*') && mf.capabilities.includes(actCap));
    if (!allowed) {
      throw new MountError('E_CAPABILITY_DENIED', method);
    }
    return actCap;
  };

  return async (req: CallActionRequest): Promise<unknown> => {
    if (opts.signal?.aborted || req.signal?.aborted) {
      throw Object.assign(new Error('Aborted'), { name: 'AbortError', code: 'E_ABORTED' });
    }
    const actCap = checkTaintAndCap(req.method);
    if (!isValidClientOpId(req.clientOpId)) {
      throw new MountError('E_INVALID_DOC', 'invalid clientOpId');
    }
    if (!isPlainObject(req.args) || hasProtoKey(req.args, MAX_JSON_DEPTH)) {
      throw new MountError('E_PROTO_KEY', req.method);
    }
    const cleanArgs = cloneCleanJson(req.args);
    if (!cleanArgs || !isPlainObject(cleanArgs)) {
      throw new MountError('E_INVALID_BINDING', req.method);
    }
    if (opts.isOffline()) {
      throw makeOfflineOneWayError();
    }

    if (req.door === 'one-way') {
      const alreadyConfirmed = opts.confirmTracker?.consume(req.clientOpId) === true;
      if (!alreadyConfirmed) {
        if (!opts.confirm) {
          throw new MountError('E_CAPABILITY_DENIED', 'sealed confirmation unavailable');
        }
        const sig = req.signal ?? opts.signal ?? new AbortController().signal;
        const intent: ConfirmIntent = Object.freeze({
          commandId: req.commandId,
          title: `Confirm ${req.method}`,
          summary: `Run one-way action "${req.method}" from ${opts.scopeId}.`,
          actionLabel: 'Confirm',
          tone: 'danger',
          capabilities: Object.freeze([actCap]),
          caller: Object.freeze({
            source: opts.trust === 'sandboxed' ? 'frame' : 'mount',
            actorLabel: opts.scopeId,
            paneId: opts.scopeId,
            tainted: false,
          }),
        });
        const ok = await opts.confirm(intent, sig);
        if (!ok) {
          throw Object.assign(new Error('Cancelled'), { code: 'E_CANCELLED' });
        }
      }
      // Re-check abort, taint, capability, and connectivity after confirmation settles.
      if (opts.signal?.aborted || req.signal?.aborted) {
        throw Object.assign(new Error('Aborted'), { name: 'AbortError', code: 'E_ABORTED' });
      }
      checkTaintAndCap(req.method);
      if (opts.isOffline()) {
        throw makeOfflineOneWayError();
      }
    }

    return opts.execute({
      clientOpId: req.clientOpId,
      commandId: req.commandId,
      method: req.method,
      args: cleanArgs as JsonObject,
      door: req.door,
      storeId: opts.getStoreId() || 'default',
      ...(opts.blockKind ? { blockKind: opts.blockKind } : {}),
      scopeId: opts.scopeId,
      ...(req.signal ? { signal: req.signal } : (opts.signal ? { signal: opts.signal } : {})),
    });
  };
}

type SubscribableQuerySignal = ReadonlySignal<QueryResult> & {
  subscribe(fn: () => void): () => void;
};

function makeSubscribableQuery(
  sg: ReadonlySignal<QueryResult>,
  signal: AbortSignal | undefined,
  onAfterNotify?: () => void,
): SubscribableQuerySignal {
  const existing = (sg as { subscribe?: (fn: () => void) => () => void }).subscribe;
  if (typeof existing === 'function') {
    return {
      get value() { return sg.value; },
      peek: () => sg.peek(),
      subscribe(fn: () => void): () => void {
        return existing.call(sg, () => {
          fn();
          onAfterNotify?.();
        });
      },
    };
  }
  return {
    get value() { return sg.value; },
    peek: () => sg.peek(),
    subscribe(fn: () => void): () => void {
      let first = true;
      return effect(() => {
        void sg.value;
        if (first) {
          first = false;
          return;
        }
        untrack(() => {
          fn();
          onAfterNotify?.();
        });
      }, signal ? { signal } : undefined);
    },
  };
}

/**
 * Bridges `@imp/core/reactive` `ReadonlySignal` query results (which expose `.value`/`.peek()`
 * without `.subscribe()`) to `mountDocument`'s `.subscribe()` hook for live 0-token redraws.
 */
function wrapSubscribableUiState(
  raw: UiState,
  onAfterNotify?: () => void,
): UiState {
  return Object.freeze<UiState>({
    ...raw,
    ...(raw.query
      ? {
          query(spec: NodeQuerySpec, o?: { readonly signal?: AbortSignal }): ReadonlySignal<QueryResult> {
            return makeSubscribableQuery(raw.query!(spec, o), o?.signal, onAfterNotify);
          },
        }
      : {}),
    ...(raw.queryTable
      ? {
          queryTable(spec: TableQuerySpec, o?: { readonly signal?: AbortSignal }): ReadonlySignal<QueryResult> {
            return makeSubscribableQuery(raw.queryTable!(spec, o), o?.signal, onAfterNotify);
          },
        }
      : {}),
  });
}

function collectNodeTags(node: unknown, out: Set<string>, depth = 0): void {
  if (!isPlainObject(node) || depth > 20) return;
  const tag = node['tag'];
  if (typeof tag === 'string' && Object.hasOwn(COMPONENT_LOADERS, tag)) out.add(tag);
  if (isPlainObject(node['each'])) collectNodeTags(node['each']['template'], out, depth + 1);
  if (Array.isArray(node['children'])) {
    for (const ch of node['children']) collectNodeTags(ch, out, depth + 1);
  }
}

function ensureDeclarativeComponents(
  doc: UiDocument | null,
  patches: readonly UiPatch[],
  onLoaded?: () => void,
): void {
  if (typeof customElements === 'undefined') return;
  const tags = new Set<string>();
  if (doc) {
    collectNodeTags(doc.root, tags);
    for (const n of doc.nodes ?? []) collectNodeTags(n, tags);
  }
  for (const p of patches) {
    if (p.op === 'node.upsert') collectNodeTags(p.node, tags);
  }
  const waits: Promise<void>[] = [];
  for (const tag of tags) {
    if (customElements.get(tag)) continue;
    let job = pendingComponentLoads.get(tag);
    if (!job) {
      const loader = COMPONENT_LOADERS[tag];
      if (!loader) continue;
      job = loader()
        .then(() => undefined)
        .catch(() => {
          pendingComponentLoads.delete(tag);
        });
      pendingComponentLoads.set(tag, job);
    }
    waits.push(job);
  }
  if (waits.length > 0 && onLoaded) {
    void Promise.all(waits).then(() => onLoaded());
  }
}

function walkElements(root: HTMLElement, visit: (el: HTMLElement) => void): void {
  const stack: HTMLElement[] = [];
  const kids = root.children;
  if (!kids) return;
  for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i] as HTMLElement);
  while (stack.length > 0) {
    const el = stack.pop()!;
    visit(el);
    const ch = el.children;
    if (ch) {
      for (let i = ch.length - 1; i >= 0; i--) stack.push(ch[i] as HTMLElement);
    }
  }
}

function findDirectChild(el: HTMLElement, pred: (c: HTMLElement) => boolean): HTMLElement | null {
  const ch = el.children;
  if (!ch) return null;
  for (let i = 0; i < ch.length; i++) {
    const c = ch[i] as HTMLElement;
    if (pred(c)) return c;
  }
  return null;
}

/**
 * Projects compiler-emitted declarative attributes (`imp-button[label]`, `imp-callout[text]`,
 * `imp-markdown[markdown]`, `imp-row[badge]`, `imp-list[empty-label]`) strictly via `textContent`
 * / sanitized `ImpMarkdown.src`, and applies offline `one-way` + tainted read-only button states.
 */
function hydrateDeclarativeDom(
  box: HTMLElement,
  opts: { readonly offline: boolean; readonly tainted: boolean; readonly stopSkeleton?: boolean },
): void {
  const doc = box.ownerDocument;
  walkElements(box, (el) => {
    if (opts.stopSkeleton && el.hasAttribute('data-skeleton')) {
      el.removeAttribute('data-skeleton');
    }
    const tag = el.tagName;
    if (tag === 'IMP-BUTTON') {
      const label = el.getAttribute('label');
      if (label !== null && label.length > 0) {
        let span = findDirectChild(el, (c) => c.getAttribute('data-wb-label') === '1');
        if (!span) {
          span = doc.createElement('span');
          span.setAttribute('data-wb-label', '1');
          span.className = 'imp-wb-construct-btn-label';
          const first = el.firstChild;
          if (typeof el.insertBefore === 'function' && first) el.insertBefore(span, first);
          else el.appendChild(span);
        }
        if (span.textContent !== label) span.textContent = label;
      }
      const door = el.getAttribute('door');
      const taintLock = opts.tainted && (door === 'two-way' || door === 'one-way');
      const offlineLock = opts.offline && door === 'one-way';
      if (taintLock) {
        el.setAttribute('disabled', '');
        el.setAttribute('aria-disabled', 'true');
        el.setAttribute('data-wb-taint-disabled', 'true');
        el.removeAttribute('data-wb-offline-disabled');
      } else if (offlineLock) {
        if (!el.hasAttribute('disabled') || el.getAttribute('data-wb-offline-disabled') === 'true') {
          if (el.getAttribute('data-wb-offline-disabled') !== 'true') {
            const prevTitle = el.getAttribute('title');
            if (prevTitle !== null) el.setAttribute('data-wb-prev-title', prevTitle);
          }
          el.setAttribute('disabled', '');
          el.setAttribute('aria-disabled', 'true');
          el.setAttribute('data-wb-offline-disabled', 'true');
          el.setAttribute('title', UNAVAILABLE_OFFLINE);
        }
      } else if (el.getAttribute('data-wb-offline-disabled') === 'true') {
        el.removeAttribute('disabled');
        el.removeAttribute('aria-disabled');
        el.removeAttribute('data-wb-offline-disabled');
        const prevTitle = el.getAttribute('data-wb-prev-title');
        if (prevTitle !== null) {
          el.setAttribute('title', prevTitle);
          el.removeAttribute('data-wb-prev-title');
        } else {
          el.removeAttribute('title');
        }
      }
    } else if (tag === 'IMP-CALLOUT') {
      const text = el.getAttribute('text');
      if (text !== null && text.length > 0) {
        const body = findDirectChild(el, (c) => c.getAttribute('data-part') === 'body') ?? el;
        let p = findDirectChild(body, (c) => c.getAttribute('data-wb-text') === '1');
        if (!p) {
          p = doc.createElement('p');
          p.setAttribute('data-wb-text', '1');
          p.className = 'imp-wb-construct-callout-text';
          body.appendChild(p);
        }
        if (p.textContent !== text) p.textContent = text;
      }
    } else if (tag === 'IMP-MARKDOWN') {
      const md = el.getAttribute('markdown');
      if (md !== null) {
        const mdEl = el as ImpMarkdown;
        if (mdEl.src !== md) mdEl.src = md;
      }
    } else if (tag === 'IMP-ROW') {
      const badgeText = el.getAttribute('badge');
      if (badgeText !== null && badgeText.length > 0) {
        let b = findDirectChild(el, (c) => c.getAttribute('data-wb-badge') === '1') as ImpBadge | null;
        if (!b) {
          b = doc.createElement('imp-badge') as ImpBadge;
          b.setAttribute('data-wb-badge', '1');
          b.setAttribute('data-slot', 'trailing');
          b.setAttribute('size', 'sm');
          el.appendChild(b);
        }
        if (b.textContent !== badgeText) b.textContent = badgeText;
      }
    } else if (tag === 'IMP-LIST') {
      const emptyLabel = el.getAttribute('empty-label');
      if (emptyLabel !== null && emptyLabel.length > 0) {
        const hasVisibleRow = findDirectChild(
          el,
          (c) => c.tagName === 'IMP-ROW' && !c.hidden && !c.hasAttribute('hidden'),
        ) !== null;
        let emptyEl = findDirectChild(el, (c) => c.getAttribute('data-wb-empty') === '1');
        if (!hasVisibleRow) {
          if (!emptyEl) {
            emptyEl = doc.createElement('div');
            emptyEl.setAttribute('data-wb-empty', '1');
            emptyEl.className = 'imp-wb-construct-empty';
            el.appendChild(emptyEl);
          }
          if (emptyEl.textContent !== emptyLabel) emptyEl.textContent = emptyLabel;
        } else if (emptyEl) {
          emptyEl.remove();
        }
      }
    }
  });
}

const COMPACT_NON_STICKY_SEL =
  '[data-surface="inline"], [data-surface="glance"], [data-imp-aux="inline"], [data-imp-aux="glance"], [data-imp-aux-host], .vw-surface-compact';

function isCompactNonStickyMount(el: HTMLElement): boolean {
  if (typeof el.closest === 'function' && el.closest(COMPACT_NON_STICKY_SEL)) return true;
  for (let cur: HTMLElement | null = el; cur; cur = cur.parentElement) {
    const s = cur.getAttribute?.('data-surface') ?? cur.getAttribute?.('data-imp-aux') ?? '';
    if (s === 'inline' || s === 'glance' || cur.hasAttribute?.('data-imp-aux-host')) return true;
    const cls = cur.className;
    if (typeof cls === 'string' && /\bvw-surface-compact\b/.test(cls)) return true;
  }
  return false;
}

function collectStickyOptOutIds(doc: UiDocument | null, patches: readonly UiPatch[]): Set<string> {
  const out = new Set<string>();
  const visit = (n: unknown, depth = 0, isUpsert = false): void => {
    if (!isPlainObject(n) || depth > MAX_JSON_DEPTH) return;
    const id = typeof n['id'] === 'string' ? n['id'] : '';
    const props = isPlainObject(n['props']) ? n['props'] : null;
    if (id) {
      if (props && (props['sticky'] === false || props['sticky'] === 'false')) out.add(id);
      else if (isUpsert) out.delete(id);
    }
    if (isPlainObject(n['each'])) visit(n['each']['template'], depth + 1, isUpsert);
    if (Array.isArray(n['children'])) {
      for (const ch of n['children']) visit(ch, depth + 1, isUpsert);
    }
  };
  if (doc) {
    visit(doc.root);
    for (const n of doc.nodes ?? []) visit(n);
  }
  for (const p of patches) {
    if (p.op === 'node.upsert') visit(p.node, 0, true);
    else if (p.op === 'node.props' && typeof p.id === 'string' && isPlainObject(p.props)) {
      const sv = p.props['sticky'];
      if (sv === false || sv === 'false') out.add(p.id);
      else if (sv === true || sv === '' || sv === 'true' || sv === null) out.delete(p.id);
    }
  }
  return out;
}

/** Opts mounted declarative `<imp-section>`s into sticky headers unless explicitly opted out or in a compact `inline`/`glance` mount. */
export function enableConstructStickySections(
  box: HTMLElement,
  optOutIds?: ReadonlySet<string>,
): boolean {
  if (isCompactNonStickyMount(box)) return false;
  let hasSticky = false;
  walkElements(box, (el) => {
    if (el.tagName === 'IMP-SECTION') {
      const nid = el.getAttribute('data-node-id') ?? '';
      if ((nid && optOutIds?.has(nid)) || el.getAttribute('sticky') === 'false') {
        if (nid && optOutIds?.has(nid) && el.hasAttribute('sticky')) el.removeAttribute('sticky');
        return;
      }
      if (!el.hasAttribute('sticky')) el.setAttribute('sticky', '');
      hasSticky = true;
    } else if (el.hasAttribute('data-imp-sticky-section')) {
      hasSticky = true;
    }
  });
  return hasSticky;
}

function hasErrorStateCard(box: HTMLElement): boolean {
  let found = false;
  walkElements(box, (el) => {
    if (el.tagName === 'IMP-STATE-CARD' && el.getAttribute('kind') === 'error') found = true;
  });
  return found;
}

function makeScopedDispatcher(
  base: Dispatcher,
  opts: {
    readonly scopeId: string;
    readonly root: HTMLElement;
    readonly trust: WidgetTrust;
    readonly getManifest: () => CapabilityManifest;
    readonly onFailure?: (commandId: string, code: string, message: string) => void;
  },
): Dispatcher {
  const source = opts.trust === 'sandboxed' ? 'frame' : 'mount';
  return {
    ...base,
    async dispatch<T = unknown>(commandId: string, args?: unknown, x?: Parameters<Dispatcher['dispatch']>[2]): Promise<DispatchResult<T>> {
      const res = await base.dispatch<T>(commandId, args, {
        ...x,
        source,
        actorLabel: opts.scopeId,
        paneId: resolvePaneId(opts.root) ?? opts.scopeId,
        manifest: intersectManifests(opts.getManifest(), x?.manifest),
      });
      if (!res.ok && res.code !== 'E_CANCELLED' && res.code !== 'E_ABORTED') {
        opts.onFailure?.(commandId, res.code, res.message);
      }
      return res;
    },
  };
}

/**
 * Wraps `@imp/core/widgets`'s `WidgetRegistry` so declarative `mode: 'spec'` (`imp.doc@1` /
 * `imp.view@1`) blocks receive `MountDocumentContext.callAction`, reactive `effect`-backed query
 * subscriptions, lazy component loading, and offline/taint gating with `0 LOC` in `ui/core/*`.
 */
export function wrapWidgetRegistryWithDeclarativeHost(
  base: WidgetRegistry,
  opts: WrapDeclarativeWidgetRegistryOptions,
): WidgetRegistry {
  const liveSpec = new Set<{ readonly kind: string; reload(): Promise<void>; unmount(): void }>();
  const regTokens = new Map<string, symbol>();

  const checkParams = (m: WidgetManifest, p?: JsonObject): JsonObject => {
    const clean = sanitizeRecord(p);
    if (!clean) throw new WidgetError('E_INVALID_PARAMS', m.kind);
    if (m.paramsSchema) {
      const err = validateJsonSchema(m.paramsSchema, clean);
      if (err) throw new WidgetError('E_INVALID_PARAMS', err);
    }
    return Object.freeze(clean) as JsonObject;
  };

  return {
    register(manifest: WidgetManifest, ro: RegisterWidgetOptions): void {
      base.register(manifest, ro);
      if (ro.signal?.aborted || !isPlainObject(manifest) || typeof manifest.kind !== 'string') return;
      const kind = manifest.kind;
      const tok = Symbol(kind);
      regTokens.set(kind, tok);
      ro.signal?.addEventListener('abort', () => {
        if (regTokens.get(kind) !== tok) return;
        regTokens.delete(kind);
        for (const h of [...liveSpec]) if (h.kind === kind) h.unmount();
      }, { once: true });
    },
    unregister(kind: string): boolean {
      const removed = base.unregister(kind);
      if (removed) {
        regTokens.delete(kind);
        for (const h of [...liveSpec]) if (h.kind === kind) h.unmount();
      }
      return removed;
    },
    has: (kind) => base.has(kind),
    get: (kind) => base.get(kind),
    list: (slot) => base.list(slot),
    async mount(req: MountWidgetRequest): Promise<MountedWidget> {
      const initial: WidgetRecord | undefined =
        typeof req.kind === 'string' && !isProtoKey(req.kind) ? base.get(req.kind) : undefined;
      if (!initial || initial.manifest.mode !== 'spec') {
        return base.mount(req);
      }
      if (req.manifest !== undefined && !isValidManifest(req.manifest)) {
        throw new WidgetError('E_INVALID_MANIFEST', req.kind);
      }
      if (req.signal.aborted) {
        throw new WidgetError('E_MOUNT_FAILED', 'aborted');
      }
      const pinT = Boolean(req.tainted);
      let rec = initial;
      let prm = checkParams(rec.manifest, req.params);
      let tf = pinT;
      let ac = new AbortController();
      const isTainted = (): boolean => Boolean(
        tf || pinT || rec.manifest.capabilities.tainted || req.manifest?.tainted || opts.isSurfaceTainted?.(req.root),
      );
      const caps = (): CapabilityManifest => {
        const eff = req.manifest
          ? intersectManifests(req.manifest, rec.manifest.capabilities)
          : rec.manifest.capabilities;
        return isTainted() ? freezeManifest(clampTaintedManifest({ ...eff, tainted: true })) : eff;
      };
      let stickyOptOuts: ReadonlySet<string> = new Set();
      let stickyHandle: StickySectionsHandle | null = null;
      const syncDom = (): void => {
        if (ac.signal.aborted) return;
        hydrateDeclarativeDom(req.root, { offline: opts.isOffline(), tainted: isTainted() });
        const hasSticky = enableConstructStickySections(req.root, stickyOptOuts);
        if (hasSticky && !stickyHandle) {
          const win = req.root.ownerDocument?.defaultView;
          let sc: HTMLElement | null = null;
          for (let p: HTMLElement | null = req.root; p && p !== req.root.ownerDocument?.documentElement; p = p.parentElement) {
            const ov = typeof win?.getComputedStyle === 'function' ? win.getComputedStyle(p)?.overflowY : '';
            if (ov && /auto|scroll|overlay/.test(ov)) { sc = p; break; }
          }
          if (sc) stickyHandle = attachStickySections(sc, { signal: ac.signal });
        }
        stickyHandle?.measure();
      };
      const mark = (): void => {
        if (tf || pinT || rec.manifest.capabilities.tainted || req.manifest?.tainted) {
          req.root.setAttribute('data-tainted', 'true');
        } else {
          req.root.removeAttribute('data-tainted');
        }
        opts.webmcp?.refresh();
      };
      const wipe = (): void => {
        stickyHandle?.destroy();
        stickyHandle = null;
        ac.abort();
        req.root.replaceChildren();
        opts.webmcp?.refresh();
      };
      const boot = async (): Promise<void> => {
        const curRec = base.get(req.kind);
        if (!curRec || curRec.manifest.mode !== 'spec' || !curRec.manifest.spec) {
          throw new WidgetError('E_UNKNOWN_WIDGET', req.kind);
        }
        rec = curRec;
        const spec = curRec.manifest.spec;
        stickyOptOuts = collectStickyOptOutIds(spec, []);
        prm = checkParams(rec.manifest, prm);
        const cur = (ac = new AbortController());
        const onParentAbort = (): void => cur.abort();
        if (req.signal.aborted) cur.abort();
        else req.signal.addEventListener('abort', onParentAbort, { once: true });
        req.root.setAttribute('data-widget', req.kind);
        req.root.setAttribute('data-pane-id', req.paneId);
        mark();
        const subState = wrapSubscribableUiState(opts.state, () => {
          if (ac === cur) syncDom();
        });
        const guardedState = wrapCapabilityState(subState, caps, req.kind);
        const sDisp = makeScopedDispatcher(opts.dispatcher, {
          scopeId: req.paneId,
          root: req.root,
          trust: rec.trust,
          getManifest: caps,
          onFailure: (commandId, code, message) => {
            opts.onDispatchFailure?.({ scopeId: req.paneId, commandId, code, message });
          },
        });
        const callAction = createDeclarativeCallAction({
          scopeId: req.paneId,
          trust: rec.trust,
          blockKind: rec.manifest.kind,
          getManifest: caps,
          isTainted,
          isOffline: opts.isOffline,
          getStoreId: opts.getStoreId,
          ...(opts.confirmTracker ? { confirmTracker: opts.confirmTracker } : {}),
          ...(opts.confirm ? { confirm: opts.confirm } : {}),
          execute: opts.executeAction,
          signal: cur.signal,
        });
        try {
          ensureDeclarativeComponents(spec, [], () => {
            if (ac === cur) syncDom();
          });
          const res = mountDocument(req.root, spec, {
            state: guardedState,
            manifest: caps(),
            scopeId: req.paneId,
            mode: 'widget',
            signal: cur.signal,
            dispatcher: sDisp,
            ...(opts.webmcp ? { webmcp: opts.webmcp } : {}),
            callAction,
          });
          if (!res.ok) {
            const c = res.diagnostics[0]!.code;
            throw new WidgetError(
              c === 'E_TAINT_BLOCKED' || c === 'E_CAPABILITY_DENIED' ? c : 'E_MOUNT_FAILED',
              c,
            );
          }
          syncDom();
          if (opts.offlineSignal) {
            const offSig = opts.offlineSignal;
            let first = true;
            effect(() => {
              void offSig.value;
              if (first) { first = false; return; }
              untrack(() => { if (ac === cur) syncDom(); });
            }, { signal: cur.signal });
          }
        } catch (err) {
          req.signal.removeEventListener('abort', onParentAbort);
          if (ac === cur) wipe();
          (req.onError ?? opts.onError)?.(err, req.paneId, req.kind);
          throw err instanceof WidgetError
            ? err
            : new WidgetError('E_MOUNT_FAILED', err instanceof Error ? err.message : String(err));
        }
        if (cur.signal.aborted) {
          req.signal.removeEventListener('abort', onParentAbort);
          if (ac === cur) wipe();
        } else {
          cur.signal.addEventListener('abort', () => req.signal.removeEventListener('abort', onParentAbort), { once: true });
        }
      };
      await boot();
      const unmount = (): void => {
        if (!liveSpec.delete(slot)) return;
        wipe();
        req.root.removeAttribute('data-widget');
        req.root.removeAttribute('data-tainted');
        req.signal.removeEventListener('abort', unmount);
      };
      const reload = async (): Promise<void> => {
        if (!liveSpec.has(slot) || req.signal.aborted) return;
        wipe();
        await boot();
      };
      const slot = { kind: req.kind, reload, unmount };
      liveSpec.add(slot);
      if (req.signal.aborted) unmount();
      else req.signal.addEventListener('abort', unmount, { once: true });
      return {
        paneId: req.paneId,
        kind: req.kind,
        get trust() { return rec.trust; },
        get mode() { return rec.manifest.mode; },
        capabilities: caps,
        isTainted,
        setTainted(v: boolean) {
          tf = Boolean(v || pinT);
          mark();
          syncDom();
        },
        setParams(next: JsonObject) {
          prm = checkParams(rec.manifest, next);
        },
        reload,
        unmount,
      };
    },
    async reload(kind: string): Promise<number> {
      const baseCount = await base.reload(kind);
      if (isProtoKey(kind)) return baseCount;
      const targets = [...liveSpec].filter((h) => h.kind === kind);
      for (const h of targets) await h.reload();
      return baseCount + targets.length;
    },
  };
}

function docHasCommandsOrQueries(doc: UiDocument | null): boolean {
  if (!doc) return false;
  const hasCmds = Array.isArray(doc.commands) && doc.commands.length > 0;
  const hasQueries = isPlainObject(doc.queries) && Object.keys(doc.queries).length > 0;
  return hasCmds || hasQueries;
}

function docHasParams(doc: UiDocument | null): boolean {
  return Boolean(doc && isPlainObject(doc.params) && Object.keys(doc.params).length > 0);
}

function docHasStatefulDefs(doc: UiDocument | null): boolean {
  if (!doc) return false;
  const hasForm = isPlainObject(doc.form) && Object.keys(doc.form).length > 0;
  return docHasCommandsOrQueries(doc) || hasForm || docHasParams(doc);
}

function isExpectedDocErrorOnly(
  patches: readonly UiPatch[],
  diags: readonly VerifyDiagnostic[],
): boolean {
  if (diags.length === 0) return true;
  const errPatches = patches.filter((p): p is Extract<UiPatch, { readonly op: 'doc.error' }> => p.op === 'doc.error');
  if (errPatches.length === 0 || diags.length !== errPatches.length) return false;
  return diags.every((d, i) => d.code === 'E_INVALID_DOC' && d.message === errPatches[i]!.message);
}

function makeErrorCard(doc: Document, title: string, description: string, code?: string): ImpStateCard {
  defineStateCard();
  const card = doc.createElement('imp-state-card') as ImpStateCard;
  card.setAttribute('kind', 'error');
  card.kind = 'error';
  card.title = title;
  card.description = description;
  if (code) card.setAttribute('data-error-code', code);
  return card;
}

function readDismissedMap(
  storage: ConstructStorageLike | null | undefined,
  key: string | undefined,
): Map<string, DismissedMarker> {
  const out = new Map<string, DismissedMarker>();
  if (!storage || !key) return out;
  try {
    const raw = storage.getItem(key);
    if (!raw) return out;
    const parsed: unknown = JSON.parse(raw);
    if (!isPlainObject(parsed)) return out;
    for (const [sid, val] of Object.entries(parsed)) {
      if (!isValidConstructSessionId(sid) || !isPlainObject(val)) continue;
      if (!isUiConstructStage(val['stage']) || typeof val['digest'] !== 'string') continue;
      const updatedAt = typeof val['updatedAt'] === 'number' && Number.isFinite(val['updatedAt'])
        ? Math.max(0, Math.trunc(val['updatedAt']))
        : 0;
      out.set(sid, Object.freeze({
        updatedAt,
        stage: val['stage'],
        digest: val['digest'],
        ...(isNonNegSafeInt(val['version']) ? { version: val['version'] } : {}),
      }));
      if (out.size >= MAX_DISMISSED_CONSTRUCTIONS) break;
    }
  } catch {
    // Ignore corrupt or inaccessible localStorage.
  }
  return out;
}

function writeDismissedMap(
  storage: ConstructStorageLike | null | undefined,
  key: string | undefined,
  map: ReadonlyMap<string, DismissedMarker>,
): void {
  if (!storage || !key) return;
  try {
    if (map.size === 0) {
      storage.removeItem(key);
      return;
    }
    const obj: Record<string, DismissedMarker> = {};
    for (const [sid, marker] of map) obj[sid] = marker;
    storage.setItem(key, JSON.stringify(obj));
  } catch {
    // Ignore storage quota/security errors.
  }
}

function formatErrorDescription(code: string, fallback: string): string {
  if (code === 'E_CAPABILITY_DENIED') {
    return 'Blocked: constructed view requested disallowed or wildcard sandbox capabilities.';
  }
  if (code === 'E_TAINT_BLOCKED') {
    return 'Blocked: tainted constructed view cannot register write or plugin actions.';
  }
  return fallback || `Unable to render constructed view (${code}).`;
}

/** Creates the Workbench-owned live `ui_construct` host surface (hidden with 0 chrome when empty). */
export function createWorkbenchConstructHost(
  opts: WorkbenchConstructHostOptions,
): WorkbenchConstructHost {
  defineBadge();
  defineButton();
  defineIcon();
  defineStateCard();

  const { doc } = opts;
  let disposed = false;
  let orderSeq = 0;
  let activeId: string | null = null;
  let hasPersistedNonEmpty = false;

  const sessions = new Map<string, SessionRecord>();
  const dismissed = readDismissedMap(opts.storage, opts.dismissedStorageKey);

  const root = doc.createElement('aside');
  root.id = UI_CONSTRUCT_HOST_ID;
  root.className = 'imp-wb-construct';
  root.setAttribute('role', 'region');
  root.setAttribute('aria-label', 'Constructed view');
  root.setAttribute('data-trust', 'sandboxed');
  root.hidden = true;

  const progressEl = doc.createElement('div');
  progressEl.className = 'imp-wb-construct-progress';
  progressEl.setAttribute('aria-hidden', 'true');
  progressEl.setAttribute('data-part', 'progress');

  const tabsEl = doc.createElement('div');
  tabsEl.className = 'imp-wb-construct-tabs';
  tabsEl.setAttribute('role', 'tablist');
  tabsEl.setAttribute('aria-label', 'Constructed views');
  tabsEl.setAttribute('data-part', 'tabs');
  tabsEl.hidden = true;

  const headerEl = doc.createElement('header');
  headerEl.className = 'imp-wb-construct-head';
  headerEl.setAttribute('data-part', 'header');

  const titleGroup = doc.createElement('div');
  titleGroup.className = 'imp-wb-construct-title-group';

  const titleRow = doc.createElement('div');
  titleRow.className = 'imp-wb-construct-title-row';

  const titleEl = doc.createElement('h2');
  titleEl.id = `${UI_CONSTRUCT_HOST_ID}-title`;
  titleEl.className = 'imp-wb-construct-title';
  titleEl.setAttribute('data-part', 'title');
  root.setAttribute('aria-labelledby', titleEl.id);

  const stageBadge = doc.createElement('imp-badge') as ImpBadge;
  stageBadge.className = 'imp-wb-construct-badge';
  stageBadge.setAttribute('size', 'sm');
  stageBadge.setAttribute('dot', '');
  stageBadge.setAttribute('data-part', 'stage-badge');

  const taintBadge = doc.createElement('imp-badge') as ImpBadge;
  taintBadge.className = 'imp-wb-construct-taint';
  taintBadge.setAttribute('size', 'sm');
  taintBadge.setAttribute('tone', 'warn');
  taintBadge.setAttribute('variant', 'outline');
  taintBadge.setAttribute('data-part', 'taint-badge');
  taintBadge.textContent = 'Read-only';
  taintBadge.hidden = true;

  titleRow.appendChild(titleEl);
  titleRow.appendChild(stageBadge);
  titleRow.appendChild(taintBadge);

  const statusEl = doc.createElement('p');
  statusEl.className = 'imp-wb-construct-status';
  statusEl.setAttribute('role', 'status');
  statusEl.setAttribute('aria-live', 'polite');
  statusEl.setAttribute('data-part', 'status');

  titleGroup.appendChild(titleRow);
  titleGroup.appendChild(statusEl);

  const actionsEl = doc.createElement('div');
  actionsEl.className = 'imp-wb-construct-actions';

  const modeBtn = doc.createElement('button');
  modeBtn.type = 'button';
  modeBtn.className = 'imp-wb-construct-mode';
  modeBtn.setAttribute('data-part', 'mode-toggle');

  const closeBtn = doc.createElement('button');
  closeBtn.type = 'button';
  closeBtn.className = 'imp-wb-construct-close';
  closeBtn.setAttribute('data-part', 'close');
  closeBtn.setAttribute('aria-label', 'Close constructed view');
  closeBtn.setAttribute('title', 'Close view (Esc)');
  const closeIcon = doc.createElement('imp-icon') as ImpIcon;
  closeIcon.setAttribute('name', 'x');
  closeIcon.setAttribute('size', 'md');
  closeIcon.setAttribute('aria-hidden', 'true');
  closeBtn.appendChild(closeIcon);

  actionsEl.appendChild(modeBtn);
  actionsEl.appendChild(closeBtn);
  headerEl.appendChild(titleGroup);
  headerEl.appendChild(actionsEl);

  const noticeEl = doc.createElement('p');
  noticeEl.className = 'imp-wb-construct-notice';
  noticeEl.setAttribute('role', 'alert');
  noticeEl.setAttribute('data-part', 'notice');
  noticeEl.hidden = true;

  const bodyEl = doc.createElement('div');
  bodyEl.className = 'imp-wb-construct-body';
  bodyEl.setAttribute('data-part', 'body');
  bodyEl.style?.setProperty?.('scroll-padding-block-start', 'calc(var(--_sticky-stack-h, 0px) + var(--imp-space-1))');
  let bodySticky: StickySectionsHandle | null = null;

  root.appendChild(progressEl);
  root.appendChild(tabsEl);
  root.appendChild(headerEl);
  root.appendChild(noticeEl);
  root.appendChild(bodyEl);

  const ensureBodySticky = (): StickySectionsHandle => {
    if (!bodySticky) bodySticky = attachStickySections(bodyEl, { signal: opts.signal });
    return bodySticky;
  };

  const effectiveTarget = (rec: SessionRecord): UiConstructTarget =>
    rec.targetOverride ?? rec.snapshot.target;

  const visibleSessions = (): SessionRecord[] =>
    [...sessions.values()]
      .filter((r) => !r.dismissed)
      .sort((a, b) => a.order - b.order);

  const persistSnapshot = (): void => {
    if (disposed || !opts.onPersistSnapshot) return;
    const list = serializeForCache();
    if (list.length === 0 && !hasPersistedNonEmpty) return;
    hasPersistedNonEmpty = list.length > 0;
    opts.onPersistSnapshot(list);
  };

  const teardownSessionMount = (rec: SessionRecord): void => {
    rec.mountAc?.abort();
    rec.mountAc = null;
    rec.mountHandle = null;
    rec.mountBox = null;
    rec.stickyOptOutIds = new Set();
    rec.hasCommandsOrQueries = false;
    rec.hasStatefulDefs = false;
    rec.panelEl?.remove();
    rec.panelEl = null;
    rec.errorSlot = null;
    rec.mountSlot = null;
    bodySticky?.measure();
    opts.webmcp?.refresh();
  };

  const ensureSessionPanel = (rec: SessionRecord): {
    readonly panelEl: HTMLElement;
    readonly errorSlot: HTMLElement;
    readonly mountSlot: HTMLElement;
  } => {
    if (rec.panelEl && rec.errorSlot && rec.mountSlot) {
      return { panelEl: rec.panelEl, errorSlot: rec.errorSlot, mountSlot: rec.mountSlot };
    }
    const panel = doc.createElement('div');
    panel.className = 'imp-wb-construct-panel';
    panel.id = `${UI_CONSTRUCT_HOST_ID}-panel-${rec.snapshot.sessionId}`;
    panel.setAttribute('role', 'tabpanel');
    panel.setAttribute('data-session-id', rec.snapshot.sessionId);
    panel.setAttribute('data-pane-id', `construct:${rec.snapshot.sessionId}`);
    panel.setAttribute('data-trust', 'sandboxed');

    const errorSlot = doc.createElement('div');
    errorSlot.className = 'imp-wb-construct-error';
    errorSlot.setAttribute('data-part', 'error-slot');
    errorSlot.hidden = true;

    const mountSlot = doc.createElement('div');
    mountSlot.className = 'imp-wb-construct-mount';
    mountSlot.setAttribute('data-part', 'mount-slot');

    panel.appendChild(errorSlot);
    panel.appendChild(mountSlot);
    bodyEl.appendChild(panel);
    rec.panelEl = panel;
    rec.errorSlot = errorSlot;
    rec.mountSlot = mountSlot;
    return { panelEl: panel, errorSlot, mountSlot };
  };

  const syncSessionDom = (rec: SessionRecord): void => {
    if (!rec.mountBox || rec.mountAc?.signal.aborted) return;
    hydrateDeclarativeDom(rec.mountBox, {
      offline: opts.isOffline(),
      tainted: rec.snapshot.tainted,
      stopSkeleton: rec.snapshot.stage === 'error' || rec.snapshot.stage === 'live',
    });
    const hasSticky = enableConstructStickySections(rec.mountBox, rec.stickyOptOutIds);
    if (hasSticky) ensureBodySticky().measure();
    else bodySticky?.measure();
  };

  const setSessionNotice = (rec: SessionRecord, code?: string, message?: string): void => {
    rec.lastErrorCode = code;
    rec.lastErrorMessage = message;
    if (activeId === rec.snapshot.sessionId) renderNotice(rec);
  };

  const createMountBox = (
    rec: SessionRecord,
    seedDoc: UiDocument,
    manifest: CapabilityManifest,
  ): {
    readonly ok: true;
    readonly box: HTMLElement;
    readonly ac: AbortController;
    readonly handle: Extract<MountDocumentResult, { readonly ok: true }>;
  } | {
    readonly ok: false;
    readonly code: string;
    readonly message: string;
  } => {
    const scopeId = `construct:${rec.snapshot.sessionId}`;
    const box = doc.createElement('div');
    box.className = 'imp-wb-construct-doc';
    box.setAttribute('data-part', 'doc-root');
    box.setAttribute('data-pane-id', scopeId);
    box.setAttribute('data-trust', 'sandboxed');
    if (manifest.tainted) box.setAttribute('data-tainted', 'true');

    const mac = new AbortController();
    const onHostAbort = (): void => mac.abort();
    opts.signal.addEventListener('abort', onHostAbort, { once: true });
    mac.signal.addEventListener('abort', () => opts.signal.removeEventListener('abort', onHostAbort), { once: true });

    const isTainted = (): boolean =>
      Boolean(manifest.tainted || rec.snapshot.tainted || opts.isSurfaceTainted?.(box));
    const getManifest = (): CapabilityManifest =>
      isTainted() ? freezeManifest(clampTaintedManifest({ ...manifest, tainted: true })) : manifest;

    const subState = wrapSubscribableUiState(opts.state, () => {
      if (rec.mountBox === box && !mac.signal.aborted) syncSessionDom(rec);
    });
    const guardedState = guardState(subState, getManifest, scopeId, (code) => {
      throw new MountError(code, scopeId);
    });
    const sDisp = makeScopedDispatcher(opts.dispatcher, {
      scopeId,
      root: box,
      trust: 'sandboxed',
      getManifest,
      onFailure: (_commandId, code, message) => {
        const display = code === 'E_OFFLINE_ONE_WAY'
          ? UNAVAILABLE_OFFLINE
          : (code === 'E_TAINT_BLOCKED'
            ? 'Blocked on read-only view'
            : (code === 'E_CAP_DENIED' || code === 'E_CAPABILITY_DENIED'
              ? 'Action not permitted by block capabilities'
              : (message || code)));
        setSessionNotice(rec, code, display);
        opts.onNotify?.({
          title: display,
          tone: code === 'E_OFFLINE_ONE_WAY' ? 'warn' : 'danger',
          code,
        });
      },
    });
    const callAction = createDeclarativeCallAction({
      scopeId,
      trust: 'sandboxed',
      getManifest,
      isTainted,
      isOffline: opts.isOffline,
      getStoreId: opts.getStoreId,
      ...(opts.confirmTracker ? { confirmTracker: opts.confirmTracker } : {}),
      ...(opts.confirm ? { confirm: opts.confirm } : {}),
      execute: opts.executeAction,
      signal: mac.signal,
    });

    const res = mountDocument(box, seedDoc, {
      state: guardedState,
      manifest,
      scopeId,
      mode: 'widget',
      signal: mac.signal,
      dispatcher: sDisp,
      ...(opts.webmcp ? { webmcp: opts.webmcp } : {}),
      callAction,
    });
    if (!res.ok) {
      mac.abort();
      const first = res.diagnostics[0];
      return { ok: false, code: first?.code ?? 'E_MOUNT_FAILED', message: first?.message ?? 'E_MOUNT_FAILED' };
    }
    return { ok: true, box, ac: mac, handle: res };
  };

  const showErrorSlot = (
    errorSlot: HTMLElement,
    title: string,
    description: string,
    code?: string,
  ): void => {
    errorSlot.replaceChildren(makeErrorCard(doc, title, description, code));
    errorSlot.hidden = false;
  };

  const clearErrorSlot = (errorSlot: HTMLElement): void => {
    if (!errorSlot.hidden || errorSlot.children.length > 0) {
      errorSlot.replaceChildren();
      errorSlot.hidden = true;
    }
  };

  const renderSessionSurface = (rec: SessionRecord, allowPatch: boolean): void => {
    if (disposed || rec.dismissed) return;
    const snap = rec.snapshot;
    const { panelEl, errorSlot, mountSlot } = ensureSessionPanel(rec);
    panelEl.setAttribute('data-stage', snap.stage);
    if (snap.tainted) panelEl.setAttribute('data-tainted', 'true');
    else panelEl.removeAttribute('data-tainted');

    if (snap.manifestError || !snap.manifest) {
      const code = snap.manifestError ?? 'E_CAPABILITY_DENIED';
      showErrorSlot(errorSlot, snap.title, formatErrorDescription(code, snap.statusText), code);
      rec.lastErrorCode = code;
      opts.onError?.(`ui_construct ${snap.sessionId}: ${code}`);
      syncSessionDom(rec);
      return;
    }

    const nextManifest = snap.manifest;
    const nextDoc = snap.uiDocument;
    const patches = snap.uiPatches;
    ensureDeclarativeComponents(nextDoc, patches, () => {
      if (!disposed && !rec.dismissed && sessions.get(snap.sessionId) === rec) {
        syncSessionDom(rec);
      }
    });

    if (!nextDoc) {
      if (snap.stage === 'error') {
        showErrorSlot(errorSlot, snap.title, snap.statusText, 'E_CONSTRUCT_ERROR');
        syncSessionDom(rec);
        return;
      }
      if (allowPatch && rec.mountHandle && patches.length > 0 && manifestCovers(rec.mountedManifest, nextManifest)) {
        const diags = rec.mountHandle.applyPatch(patches);
        if (isExpectedDocErrorOnly(patches, diags)) {
          rec.patchCount += 1;
          rec.stickyOptOutIds = collectStickyOptOutIds(rec.mountHandle.snapshot(), patches);
          clearErrorSlot(errorSlot);
          syncSessionDom(rec);
          return;
        }
      }
      showErrorSlot(errorSlot, snap.title, formatErrorDescription('E_INVALID_DOC', snap.statusText), 'E_INVALID_DOC');
      return;
    }

    const dropStaleActive =
      rec.hasCommandsOrQueries
      && (snap.stage === 'error' || !manifestCovers(nextManifest, rec.mountedManifest));
    const canPatchInPlace =
      allowPatch
      && rec.mountHandle !== null
      && rec.mountBox !== null
      && patches.length > 0
      && !dropStaleActive
      && !docHasParams(nextDoc)
      && manifestCovers(rec.mountedManifest, nextManifest);

    if (canPatchInPlace) {
      const diags = rec.mountHandle!.applyPatch(patches);
      if (isExpectedDocErrorOnly(patches, diags)) {
        rec.patchCount += 1;
        rec.mountedManifest = nextDoc.capabilities
          ? intersectManifests(rec.mountedManifest, nextManifest)
          : rec.mountedManifest;
        rec.stickyOptOutIds = collectStickyOptOutIds(nextDoc, patches);
        rec.hasCommandsOrQueries = rec.hasCommandsOrQueries || docHasCommandsOrQueries(nextDoc);
        rec.hasStatefulDefs = rec.hasStatefulDefs || docHasStatefulDefs(nextDoc);
        if (snap.tainted) rec.mountBox!.setAttribute('data-tainted', 'true');
        if (snap.stage === 'error' && !hasErrorStateCard(rec.mountBox!)) {
          showErrorSlot(errorSlot, snap.title, snap.statusText, 'E_CONSTRUCT_ERROR');
        } else {
          clearErrorSlot(errorSlot);
        }
        syncSessionDom(rec);
        opts.webmcp?.refresh();
        return;
      }
      // Patch diverged (e.g. skipped intermediate stage); fall through to double-buffered full mount.
    }

    // Double-buffer inside the same session panel so capability re-scoping (e.g. shell's `ui.read`
    // -> live's explicit non-wildcard sandboxed scopes) or error cleanup never flashes blank or
    // escalates to FIRST_PARTY_MANIFEST.
    let staged: ReturnType<typeof createMountBox> | null = null;
    let appliedViaPatch = false;
    const canStageFromPrevSnap = !rec.hasStatefulDefs || !docHasStatefulDefs(nextDoc);
    if (allowPatch && rec.mountHandle && patches.length > 0 && !docHasParams(nextDoc) && canStageFromPrevSnap) {
      const prevSnap = rec.mountHandle.snapshot();
      const candidate = createMountBox(rec, prevSnap, nextManifest);
      if (candidate.ok) {
        const diags = candidate.handle.applyPatch(patches);
        if (isExpectedDocErrorOnly(patches, diags)) {
          staged = candidate;
          appliedViaPatch = true;
        } else {
          candidate.ac.abort();
        }
      }
    }
    if (!staged) {
      staged = createMountBox(rec, nextDoc, nextManifest);
    }
    if (!staged.ok) {
      // Non-blanking: preserve any prior LKG mountBox and display <imp-state-card kind="error">.
      showErrorSlot(errorSlot, snap.title, formatErrorDescription(staged.code, snap.statusText), staged.code);
      rec.lastErrorCode = staged.code;
      opts.onError?.(`ui_construct ${snap.sessionId}: ${staged.code}`);
      syncSessionDom(rec);
      return;
    }

    const prevAc = rec.mountAc;
    rec.mountBox = staged.box;
    rec.mountAc = staged.ac;
    rec.mountHandle = staged.handle;
    rec.mountedManifest = nextManifest;
    rec.stickyOptOutIds = collectStickyOptOutIds(nextDoc, patches);
    rec.hasCommandsOrQueries = docHasCommandsOrQueries(nextDoc);
    rec.hasStatefulDefs = docHasStatefulDefs(nextDoc);
    rec.mountCount += 1;
    if (appliedViaPatch) rec.patchCount += 1;
    mountSlot.replaceChildren(staged.box);
    prevAc?.abort();

    if (snap.stage === 'error' && !hasErrorStateCard(staged.box)) {
      showErrorSlot(errorSlot, snap.title, snap.statusText, 'E_CONSTRUCT_ERROR');
    } else {
      clearErrorSlot(errorSlot);
    }
    syncSessionDom(rec);
    opts.webmcp?.refresh();
  };

  const renderNotice = (rec: SessionRecord | null): void => {
    if (!rec || !rec.lastErrorMessage || !rec.lastErrorCode) {
      noticeEl.hidden = true;
      noticeEl.textContent = '';
      noticeEl.removeAttribute('data-last-error-code');
      return;
    }
    noticeEl.textContent = rec.lastErrorMessage;
    noticeEl.setAttribute('data-last-error-code', rec.lastErrorCode);
    noticeEl.hidden = false;
  };

  let paneOpen = false;
  const constructSide = (target: string | null): 'end' | 'bottom' =>
    target !== 'tab' && (doc.defaultView?.innerWidth ?? 1280) < 900 ? 'bottom' : 'end';

  const renderChrome = (instant = false): void => {
    if (disposed) return;
    const vis = visibleSessions();
    if (vis.length === 0) {
      const wasOpen = paneOpen;
      const prevTarget = root.getAttribute('data-target');
      const side = constructSide(prevTarget);
      const skipSlide = instant || prevTarget === 'tab';
      const prevSz = wasOpen && !skipSlide ? (side === 'bottom' ? root.offsetHeight : root.offsetWidth) : 0;
      paneOpen = false;
      activeId = null;
      root.removeAttribute('data-stage');
      root.removeAttribute('data-session-id');
      root.removeAttribute('data-tainted');
      opts.container?.removeAttribute('data-construct-mode');
      const finalize = (): void => {
        root.hidden = true;
        root.removeAttribute('data-target');
        tabsEl.hidden = true;
        tabsEl.replaceChildren();
        renderNotice(null);
      };
      if (wasOpen) {
        slidePane(root, false, { side, sizePx: prevSz, instant: skipSlide, signal: opts.signal, onSettled: finalize });
      } else if (root.dataset['slideState'] === 'exiting') {
        if (skipSlide) slidePane(root, false, { side, instant: true, onSettled: finalize });
      } else {
        finalize();
      }
      bodySticky?.setActive(false);
      return;
    }

    let active = activeId ? vis.find((r) => r.snapshot.sessionId === activeId) : undefined;
    if (!active) {
      active = vis[vis.length - 1]!;
      activeId = active.snapshot.sessionId;
    }
    const snap = active.snapshot;
    const target = effectiveTarget(active);
    const wasOpen = paneOpen;
    paneOpen = true;

    root.hidden = false;
    root.setAttribute('data-stage', snap.stage);
    root.setAttribute('data-target', target);
    root.setAttribute('data-session-id', snap.sessionId);
    if (snap.tainted) root.setAttribute('data-tainted', 'true');
    else root.removeAttribute('data-tainted');
    opts.container?.setAttribute('data-construct-mode', target);
    if (!wasOpen || root.dataset['slideState'] === 'exiting') {
      slidePane(root, true, { side: constructSide(target), instant: instant || target === 'tab', signal: opts.signal });
    } else if ((instant || target === 'tab') && root.dataset['slideState']) {
      slidePane(root, true, { side: constructSide(target), instant: true });
    }

    const constructing = snap.stage === 'shell' || snap.stage === 'skeleton' || snap.stage === 'controls';
    progressEl.hidden = !constructing;

    titleEl.textContent = snap.title;
    stageBadge.setAttribute('tone', STAGE_TONE[snap.stage]);
    stageBadge.textContent = STAGE_LABEL[snap.stage];
    taintBadge.hidden = !snap.tainted;
    statusEl.textContent = snap.statusText;
    statusEl.setAttribute('role', snap.stage === 'error' ? 'alert' : 'status');

    const nextMode: UiConstructTarget = target === 'split' ? 'tab' : 'split';
    modeBtn.textContent = target === 'split' ? 'Expand' : 'Split';
    modeBtn.setAttribute('aria-label', nextMode === 'tab' ? 'Expand to full tab' : 'Dock as split pane');
    modeBtn.setAttribute('aria-pressed', target === 'tab' ? 'true' : 'false');
    closeBtn.setAttribute('aria-label', `Close ${snap.title}`);

    if (vis.length > 1) {
      const btns: HTMLElement[] = [];
      for (const rec of vis) {
        const sid = rec.snapshot.sessionId;
        const selected = sid === activeId;
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-construct-tab';
        btn.setAttribute('role', 'tab');
        btn.setAttribute('data-session-id', sid);
        btn.setAttribute('aria-selected', selected ? 'true' : 'false');
        btn.setAttribute('aria-controls', `${UI_CONSTRUCT_HOST_ID}-panel-${sid}`);
        btn.tabIndex = selected ? 0 : -1;
        btn.textContent = rec.snapshot.title;
        btn.addEventListener('click', () => {
          selectSession(sid);
        });
        btns.push(btn);
      }
      tabsEl.replaceChildren(...btns);
      tabsEl.hidden = false;
    } else {
      tabsEl.hidden = true;
      tabsEl.replaceChildren();
    }

    for (const rec of vis) {
      const isAct = rec.snapshot.sessionId === activeId;
      if (rec.panelEl) {
        rec.panelEl.hidden = !isAct;
      }
    }
    bodyEl.style?.setProperty?.('--_sticky-bg', target === 'tab' ? 'var(--imp-surface-2)' : 'var(--imp-surface-1)');
    if (bodySticky) {
      bodySticky.setActive(true);
      bodySticky.measure();
    }
    renderNotice(active);
    opts.webmcp?.refresh();
  };

  const evictOverflow = (): void => {
    if (sessions.size <= MAX_UI_CONSTRUCTIONS) return;
    const sorted = [...sessions.values()].sort((a, b) =>
      Number(b.dismissed) - Number(a.dismissed)
      || a.snapshot.updatedAt - b.snapshot.updatedAt
      || a.order - b.order,
    );
    while (sessions.size > MAX_UI_CONSTRUCTIONS && sorted.length > 0) {
      const victim = sorted.shift()!;
      if (victim.snapshot.sessionId === activeId && sorted.length > 0) continue;
      teardownSessionMount(victim);
      sessions.delete(victim.snapshot.sessionId);
    }
  };

  const ingest = (
    snap: UiConstructSnapshot | null,
    ingestOpts: {
      readonly source: UiConstructIngestSource;
      readonly asOfSeq?: number;
      readonly activate?: boolean;
      readonly deferChrome?: boolean;
    },
  ): UiConstructIngestOutcome => {
    if (disposed || !snap) return 'ignored';
    const activeStore = opts.getStoreId() || 'default';
    if (snap.storeId && snap.storeId !== activeStore) return 'ignored';

    const existing = sessions.get(snap.sessionId);
    if (existing) {
      const verdict = classifyConstructUpdate(existing, snap, {
        source: ingestOpts.source,
        ...(ingestOpts.asOfSeq !== undefined ? { asOfSeq: ingestOpts.asOfSeq } : {}),
      });
      if (verdict === 'duplicate') {
        if (snap.version !== undefined && (existing.version === undefined || snap.version >= existing.version)) {
          existing.version = snap.version;
          existing.versionExact = true;
        }
        if (snap.seq !== undefined) {
          if (existing.seq === undefined || snap.seq > existing.seq) existing.seq = snap.seq;
          if (ingestOpts.source === 'sse' && (existing.eventSeq === undefined || snap.seq > existing.eventSeq)) {
            existing.eventSeq = snap.seq;
          }
        }
        return 'duplicate';
      }
      if (verdict === 'stale') return 'stale';

      const prevDismissed = existing.dismissed;
      existing.snapshot = snap;
      if (snap.version !== undefined) {
        existing.version = existing.version !== undefined ? Math.max(existing.version, snap.version) : snap.version;
        existing.versionExact = true;
      } else {
        existing.versionExact = false;
      }
      if (snap.seq !== undefined) {
        existing.seq = existing.seq !== undefined ? Math.max(existing.seq, snap.seq) : snap.seq;
      }
      existing.eventSeq = ingestOpts.source === 'sse' && snap.seq !== undefined ? snap.seq : undefined;
      existing.lastErrorCode = undefined;
      existing.lastErrorMessage = undefined;

      const marker = dismissed.get(snap.sessionId);
      const stillDismissed = isDismissedByMarker(marker, snap);
      if (!stillDismissed && marker) {
        dismissed.delete(snap.sessionId);
        writeDismissedMap(opts.storage, opts.dismissedStorageKey, dismissed);
      }
      existing.dismissed = stillDismissed;
      if (stillDismissed) {
        teardownSessionMount(existing);
      } else {
        renderSessionSurface(existing, !prevDismissed && ingestOpts.source !== 'cache');
        if (ingestOpts.activate !== false) activeId = snap.sessionId;
      }
      if (!ingestOpts.deferChrome) {
        renderChrome();
        if (ingestOpts.source !== 'cache') persistSnapshot();
      }
      return 'applied';
    }

    const isDismissed = isDismissedByMarker(dismissed.get(snap.sessionId), snap);
    const rec: SessionRecord = {
      snapshot: snap,
      version: snap.version,
      versionExact: snap.version !== undefined,
      seq: snap.seq,
      eventSeq: ingestOpts.source === 'sse' ? snap.seq : undefined,
      targetOverride: undefined,
      dismissed: isDismissed,
      panelEl: null,
      errorSlot: null,
      mountSlot: null,
      mountBox: null,
      mountAc: null,
      mountHandle: null,
      mountedManifest: snap.manifest ?? (snap.tainted ? BASE_TAINTED_READ_MANIFEST : BASE_SANDBOX_READ_MANIFEST),
      stickyOptOutIds: new Set(),
      hasCommandsOrQueries: false,
      hasStatefulDefs: false,
      mountCount: 0,
      patchCount: 0,
      lastErrorCode: undefined,
      lastErrorMessage: undefined,
      order: ++orderSeq,
    };
    sessions.set(snap.sessionId, rec);
    evictOverflow();
    if (!isDismissed) {
      renderSessionSurface(rec, false);
      if (ingestOpts.activate !== false || activeId === null) activeId = snap.sessionId;
    }
    if (!ingestOpts.deferChrome) {
      renderChrome();
      if (ingestOpts.source !== 'cache') persistSnapshot();
    }
    return 'applied';
  };

  const toInfo = (rec: SessionRecord): UiConstructSessionInfo => Object.freeze({
    sessionId: rec.snapshot.sessionId,
    stage: rec.snapshot.stage,
    title: rec.snapshot.title,
    statusText: rec.snapshot.statusText,
    target: effectiveTarget(rec),
    trust: 'sandboxed' as const,
    tainted: rec.snapshot.tainted,
    dismissed: rec.dismissed,
    updatedAt: rec.snapshot.updatedAt,
    ...(rec.version !== undefined ? { version: rec.version } : {}),
    ...(rec.seq !== undefined ? { seq: rec.seq } : {}),
    ...(rec.snapshot.savedPath !== undefined ? { savedPath: rec.snapshot.savedPath } : {}),
    ...(rec.snapshot.savedWidgetKind !== undefined ? { savedWidgetKind: rec.snapshot.savedWidgetKind } : {}),
    capabilities: rec.mountedManifest,
    mountCount: rec.mountCount,
    patchCount: rec.patchCount,
    ...(rec.lastErrorCode !== undefined ? { lastErrorCode: rec.lastErrorCode } : {}),
  });

  const selectSession = (sessionId: string): boolean => {
    if (disposed) return false;
    const rec = sessions.get(sessionId);
    if (!rec || rec.dismissed) return false;
    if (activeId === sessionId) return true;
    activeId = sessionId;
    renderChrome();
    return true;
  };

  const setTarget = (sessionId: string, target: UiConstructTarget): boolean => {
    if (disposed || !isUiConstructTarget(target)) return false;
    const rec = sessions.get(sessionId);
    if (!rec) return false;
    rec.targetOverride = target;
    if (activeId === sessionId) renderChrome();
    return true;
  };

  let lastOutsideFocus: HTMLElement | null = null;
  const rememberOutsideFocus = (cand: unknown): void => {
    if (
      cand
      && typeof cand === 'object'
      && (cand as Node).nodeType === 1
      && cand !== doc.body
      && !(typeof root.contains === 'function' && root.contains(cand as Node))
    ) {
      lastOutsideFocus = cand as HTMLElement;
    }
  };

  const dismiss = (sessionId: string): boolean => {
    if (disposed) return false;
    const rec = sessions.get(sessionId);
    if (!rec || rec.dismissed) return false;
    const hadFocus = Boolean(
      doc.activeElement
      && typeof root.contains === 'function'
      && root.contains(doc.activeElement),
    );
    rec.dismissed = true;
    const marker: DismissedMarker = Object.freeze({
      updatedAt: rec.snapshot.updatedAt,
      stage: rec.snapshot.stage,
      digest: compactDigest(rec.snapshot.fingerprint),
      ...(rec.version !== undefined && rec.versionExact ? { version: rec.version } : {}),
    });
    dismissed.delete(sessionId);
    dismissed.set(sessionId, marker);
    while (dismissed.size > MAX_DISMISSED_CONSTRUCTIONS) {
      const oldest = dismissed.keys().next().value;
      if (oldest === undefined) break;
      dismissed.delete(oldest);
    }
    writeDismissedMap(opts.storage, opts.dismissedStorageKey, dismissed);
    teardownSessionMount(rec);
    if (activeId === sessionId) activeId = null;
    renderChrome();
    if (hadFocus) {
      if (paneOpen && typeof closeBtn.focus === 'function') {
        closeBtn.focus({ preventScroll: true });
      } else if (!paneOpen) {
        const prev = lastOutsideFocus;
        lastOutsideFocus = null;
        if (prev && prev.isConnected && !isElementInert(prev) && isElementVisible(prev) && typeof prev.focus === 'function') {
          prev.focus({ preventScroll: true });
        }
      }
    }
    return true;
  };

  const dismissActive = (): boolean => (activeId ? dismiss(activeId) : false);

  const reopen = (sessionId: string): boolean => {
    if (disposed) return false;
    const rec = sessions.get(sessionId);
    if (!rec) return false;
    rememberOutsideFocus(doc.activeElement);
    if (dismissed.delete(sessionId)) {
      writeDismissedMap(opts.storage, opts.dismissedStorageKey, dismissed);
    }
    if (rec.dismissed) {
      rec.dismissed = false;
      renderSessionSurface(rec, false);
    }
    activeId = sessionId;
    renderChrome();
    return true;
  };

  const serializeForCache = (): readonly JsonObject[] =>
    Object.freeze(
      [...sessions.values()]
        .filter((r) => !r.snapshot.manifestError)
        .sort((a, b) => a.snapshot.updatedAt - b.snapshot.updatedAt || a.order - b.order)
        .slice(-MAX_UI_CONSTRUCTIONS)
        .map(serializeSnapshotNode),
    );

  const syncOffline = (): void => {
    if (disposed) return;
    const off = opts.isOffline();
    for (const rec of sessions.values()) {
      if (!rec.dismissed) syncSessionDom(rec);
      if (!off && rec.lastErrorCode === 'E_OFFLINE_ONE_WAY') {
        setSessionNotice(rec, undefined, undefined);
      }
    }
  };

  const hydrateSnapshot: WorkbenchConstructHost['hydrateSnapshot'] = (raw, hOpts) => {
    if (disposed) return 0;
    const items = extractUiConstructions(raw);
    if (!items) return 0;
    const source = hOpts?.source ?? 'snapshot';
    const asOfSeq = isNonNegSafeInt(hOpts?.asOfSeq) ? hOpts.asOfSeq : undefined;
    const parsed: UiConstructSnapshot[] = [];
    for (const item of items.slice(0, MAX_UI_CONSTRUCTIONS)) {
      const snap = parseUiConstructSnapshot(item);
      if (snap) parsed.push(snap);
    }
    // Sort oldest -> newest so the most recently updated visible session becomes active on boot.
    parsed.sort((a, b) => a.updatedAt - b.updatedAt || (a.sessionId < b.sessionId ? -1 : a.sessionId > b.sessionId ? 1 : 0));

    const hadActive = activeId !== null;
    let applied = 0;
    const seen = new Set<string>();
    for (const snap of parsed) {
      seen.add(snap.sessionId);
      const out = ingest(snap, {
        source,
        ...(asOfSeq !== undefined ? { asOfSeq } : {}),
        activate: !hadActive,
        deferChrome: true,
      });
      if (out === 'applied') applied += 1;
    }

    let pruned = false;
    if (hOpts?.authoritative && items.length < MAX_UI_CONSTRUCTIONS) {
      for (const [sid, rec] of [...sessions]) {
        if (seen.has(sid)) continue;
        if (rec.seq !== undefined && (asOfSeq === undefined || rec.seq > asOfSeq)) continue;
        teardownSessionMount(rec);
        sessions.delete(sid);
        if (activeId === sid) activeId = null;
        pruned = true;
      }
    }

    if (source === 'cache' && parsed.length > 0) hasPersistedNonEmpty = true;
    if (applied > 0 || pruned) {
      renderChrome(true);
    }
    if (source !== 'cache' && (applied > 0 || pruned || hOpts?.authoritative)) {
      persistSnapshot();
    }
    return applied;
  };

  const reset = (rOpts?: { readonly clearDismissed?: boolean }): void => {
    if (disposed) return;
    bodySticky?.destroy();
    bodySticky = null;
    for (const rec of sessions.values()) teardownSessionMount(rec);
    sessions.clear();
    activeId = null;
    if (rOpts?.clearDismissed) {
      dismissed.clear();
      writeDismissedMap(opts.storage, opts.dismissedStorageKey, dismissed);
    }
    renderChrome(true);
    persistSnapshot();
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    bodySticky?.destroy();
    bodySticky = null;
    cancelPaneSlide(root);
    for (const rec of sessions.values()) teardownSessionMount(rec);
    sessions.clear();
    activeId = null;
    opts.container?.removeAttribute('data-construct-mode');
    root.remove();
  };

  root.addEventListener('focusin', (ev: Event) => {
    rememberOutsideFocus((ev as FocusEvent).relatedTarget);
  }, { signal: opts.signal });

  modeBtn.addEventListener('click', () => {
    if (!activeId) return;
    const rec = sessions.get(activeId);
    if (!rec) return;
    setTarget(activeId, effectiveTarget(rec) === 'split' ? 'tab' : 'split');
  }, { signal: opts.signal });

  closeBtn.addEventListener('click', () => {
    dismissActive();
  }, { signal: opts.signal });

  tabsEl.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.key !== 'ArrowLeft' && ev.key !== 'ArrowRight' && ev.key !== 'Home' && ev.key !== 'End') return;
    const vis = visibleSessions();
    if (vis.length < 2) return;
    const curIdx = Math.max(0, vis.findIndex((r) => r.snapshot.sessionId === activeId));
    const rtl = doc.documentElement?.getAttribute('dir') === 'rtl';
    let nextIdx = curIdx;
    if (ev.key === 'Home') nextIdx = 0;
    else if (ev.key === 'End') nextIdx = vis.length - 1;
    else {
      const delta = (ev.key === 'ArrowRight' ? 1 : -1) * (rtl ? -1 : 1);
      nextIdx = (curIdx + delta + vis.length) % vis.length;
    }
    ev.preventDefault();
    const nextSid = vis[nextIdx]!.snapshot.sessionId;
    selectSession(nextSid);
    const nextBtn = findDirectChild(tabsEl, (c) => c.getAttribute('data-session-id') === nextSid);
    if (nextBtn && typeof nextBtn.focus === 'function') nextBtn.focus({ preventScroll: true });
  }, { signal: opts.signal });

  if (opts.offlineSignal) {
    const offSig = opts.offlineSignal;
    let first = true;
    effect(() => {
      void offSig.value;
      if (first) { first = false; return; }
      untrack(syncOffline);
    }, { signal: opts.signal });
  }

  if (opts.signal.aborted) dispose();
  else opts.signal.addEventListener('abort', dispose, { once: true });

  return {
    element: root,
    isOpen: () => !disposed && activeId !== null && !root.hidden,
    activeSessionId: () => (disposed ? null : activeId),
    activeTarget: () => {
      if (disposed || !activeId) return null;
      const rec = sessions.get(activeId);
      return rec && !rec.dismissed ? effectiveTarget(rec) : null;
    },
    listSessions: () => Object.freeze([...sessions.values()].sort((a, b) => a.order - b.order).map(toInfo)),
    getSession: (sessionId) => {
      const rec = sessions.get(sessionId);
      return rec ? toInfo(rec) : undefined;
    },
    selectSession,
    setTarget,
    dismiss,
    dismissActive,
    reopen,
    handleEvent(payload, evOpts) {
      const snap = parseUiConstructSnapshot(payload, evOpts?.seq !== undefined ? { seq: evOpts.seq } : undefined);
      return ingest(snap, { source: evOpts?.source ?? 'sse', activate: true });
    },
    handleNode(node, nOpts) {
      if (disposed || !node || typeof node.id !== 'string') return 'ignored';
      if (node.deleted || !Array.isArray(node.tags) || !node.tags.includes(UI_CONSTRUCT_NODE_KIND)) {
        return this.handleNodeDeleted(node.id) ? 'applied' : 'ignored';
      }
      const snap = parseUiConstructSnapshot(node, nOpts?.seq !== undefined ? { seq: nOpts.seq } : undefined);
      return ingest(snap, { source: nOpts?.source ?? 'node', activate: true });
    },
    handleNodeDeleted(nodeId) {
      if (disposed || !nodeId) return false;
      const rec = sessions.get(nodeId);
      if (!rec) return false;
      teardownSessionMount(rec);
      sessions.delete(nodeId);
      if (activeId === nodeId) activeId = null;
      renderChrome();
      persistSnapshot();
      return true;
    },
    hydrateSnapshot,
    async hydrateFromState() {
      if (disposed || !opts.fetchState || opts.isOffline()) return 0;
      const raw = await opts.fetchState(opts.signal);
      if (disposed || opts.signal.aborted) return 0;
      return hydrateSnapshot(raw, { authoritative: true, source: 'snapshot' });
    },
    serializeForCache,
    syncOffline,
    reset,
    dispose,
  };
}
