// Canonical frozen Zone A <-> native `impZoneA` JSON bridge (fails closed without a native host)
// (specs/mobile-native.md). Shared 1:1 with native iOS Zone A host.

import {
  ANDROID_ZONE_A_ORIGIN,
  type ImpNativeIntakeBridge,
  detectNativeIntakeBridge,
  isAndroidZoneAOrigin,
} from '@imp/components/native_intake';
import type { HostConstraintHint, PrefetchScheduler } from '@imp/core/prefetch';
import {
  type ServerProbeResult,
  isSafeExternalUrl,
  isValidInstanceId,
  normalizeServerUrl,
  parseDiscoveryHandshake,
  proxiedStoreMountFromApiPrefix,
  scrubPairingSecrets,
  scrubPairingUrl,
} from './discovery.js';
import {
  type InstanceRoute,
  OIDC_MOBILE_REDIRECT_URI,
  type PairErrorCode,
  describePairError,
  isPairErrorCode,
  isValidWorkbenchSpaceId,
  parseInstanceRoute,
} from './pairing.js';
import {
  FORBIDDEN_PROTO_KEYS,
  FORBIDDEN_TIER1_KEYS,
  type InstanceRegistry,
  type PushMode,
  createEmptyRegistry,
  isUuidV4,
  parseInstanceRegistry,
} from './registry.js';
import {
  type UiBundleCheckResult,
  type UiBundleStatus,
  isAllowedUiBundleManifestUrl,
  isValidUiVersion,
} from './ui_bundle.js';

export const ZONE_A_BRIDGE_VERSION = 1 as const;
export const ZONE_A_HANDLER_NAME = 'impZoneA' as const;
export const ZONE_A_EVENT_NAME = 'imp:zone-a' as const;
export const ZONE_A_MAX_ENVELOPE_BYTES = 64 * 1024;
export const ZONE_A_MAX_DEPTH = 16;
export const ZONE_A_REGISTRY_STORAGE_KEY = 'imp.zone_a.v1:registry';

export { type InstanceRoute, parseInstanceRoute };

export type InstanceOpenMode = 'auto' | 'online' | 'offline';

export interface RegistryLoadResult {
  readonly registry: InstanceRegistry;
  readonly credentialPairingIds: string[];
}

export interface PairExchangeArgs {
  readonly pairingId: string;
  readonly baseUrl: string;
  readonly expectedInstanceId: string;
  readonly code: string;
  readonly deviceLabel: string;
}

export interface PairExchangeResult {
  readonly pairingId: string;
  readonly deviceId: string;
  readonly instanceId: string;
  readonly principal: string;
  readonly scopes: string[];
  readonly identityChanged?: boolean;
  readonly deviceChanged?: boolean;
}

export interface InstanceOpenArgs {
  readonly pairingId: string;
  readonly mode?: InstanceOpenMode;
  readonly route?: InstanceRoute;
}

export interface InstanceOpenResult {
  readonly state: 'opened_online' | 'opened_offline' | 'fallback';
  readonly reason?: string;
  readonly registry?: InstanceRegistry;
}

export interface InstanceDisconnectResult {
  readonly ok: true;
  readonly serverRevoked: boolean;
  readonly registry: InstanceRegistry;
}

export type ZoneAPushStatus = 'unsupported' | 'prompt' | 'granted' | 'denied';

export interface InstanceSetPushModeResult {
  readonly ok: boolean;
  readonly status: ZoneAPushStatus;
  readonly reason?: string;
  readonly registry: InstanceRegistry;
}

export interface AuthOpenSsoArgs {
  readonly baseUrl: string;
  readonly pairingId?: string;
  readonly oidc?: boolean;
  readonly startUrl?: string;
  readonly redirectUri?: string;
  readonly codeChallenge?: string;
  readonly codeChallengeMethod?: 'S256';
  readonly state?: string;
}

export interface AuthOpenSsoResult {
  readonly completed: boolean;
  readonly callbackUri?: string;
}

export interface ReportIssueArgs {
  readonly pairingId?: string;
  readonly baseUrl?: string;
  readonly summary: string;
}

/** Optional manifest endpoint override passed to `uiBundle.check`. */
export interface UiBundleCheckArgs {
  readonly manifestUrl?: string;
}

export type { UiBundleCheckResult, UiBundleStatus };

export interface ZoneAOpMap {
  readonly 'registry.load': {
    readonly args: Record<string, never>;
    readonly result: RegistryLoadResult;
  };
  readonly 'registry.save': {
    readonly args: { readonly registry: InstanceRegistry };
    readonly result: { readonly ok: true };
  };
  readonly 'server.probe': {
    readonly args: { readonly baseUrl: string; readonly timeoutMs?: number };
    readonly result: ServerProbeResult;
  };
  readonly 'pair.scanQr': {
    readonly args: Record<string, never>;
    readonly result: { readonly uri: string | null };
  };
  readonly 'pair.exchange': {
    readonly args: PairExchangeArgs;
    readonly result: PairExchangeResult;
  };
  readonly 'instance.open': {
    readonly args: InstanceOpenArgs;
    readonly result: InstanceOpenResult;
  };
  readonly 'instance.disconnect': {
    readonly args: { readonly pairingId: string };
    readonly result: InstanceDisconnectResult;
  };
  readonly 'instance.setPushMode': {
    readonly args: { readonly pairingId: string; readonly mode: PushMode | 'off' };
    readonly result: InstanceSetPushModeResult;
  };
  readonly 'instance.wipeSpacePartition': {
    readonly args: { readonly pairingId: string; readonly storeId: string };
    readonly result: { readonly wiped: boolean };
  };
  readonly 'auth.openSso': {
    readonly args: AuthOpenSsoArgs;
    readonly result: AuthOpenSsoResult;
  };
  readonly 'system.openExternal': {
    readonly args: { readonly url: string };
    readonly result: { readonly opened: boolean };
  };
  readonly 'system.reportIssue': {
    readonly args: ReportIssueArgs;
    readonly result: { readonly submitted: boolean };
  };
  readonly 'biometric.unlock': {
    readonly args: { readonly reason: string };
    readonly result: { readonly unlocked: boolean };
  };
  readonly 'uiBundle.status': {
    readonly args: Record<string, never>;
    readonly result: UiBundleStatus;
  };
  readonly 'uiBundle.check': {
    readonly args: UiBundleCheckArgs;
    readonly result: UiBundleCheckResult;
  };
  readonly 'uiBundle.apply': {
    readonly args: Record<string, never>;
    readonly result: UiBundleStatus;
  };
  readonly 'uiBundle.setPinned': {
    readonly args: { readonly pinned: boolean };
    readonly result: UiBundleStatus;
  };
  readonly 'uiBundle.reset': {
    readonly args: Record<string, never>;
    readonly result: UiBundleStatus;
  };
}

export type ZoneAOp = keyof ZoneAOpMap;

export interface ZoneARequestEnvelope<K extends ZoneAOp = ZoneAOp> {
  readonly v: 1;
  readonly id: string;
  readonly op: K;
  readonly args: ZoneAOpMap[K]['args'];
}

/** Shared cross-module symbol hosting the active `@imp/core/prefetch` scheduler. */
export const PREFETCH_SCHEDULER_SYMBOL = Symbol.for('imp.prefetch.v1');
/** Shared cross-module symbol caching the latest frozen native `{ lowData, lowPower }` hint. */
export const PREFETCH_HINT_SYMBOL = Symbol.for('imp.prefetch.hint.v1');

/** Normalized native Low Data Mode and Low Power Mode hint for Zone A. */
export interface ZoneAHostConstraints extends HostConstraintHint {
  readonly lowData: boolean;
  readonly lowPower: boolean;
}

export type ZoneANativeEvent =
  | {
      readonly type: 'registry_updated';
      readonly registry: InstanceRegistry;
      readonly credentialPairingIds: string[];
    }
  | {
      readonly type: 'instance_fallback';
      readonly pairingId: string;
      readonly reason: string;
      readonly registry: InstanceRegistry;
    }
  | { readonly type: 'pair_uri'; readonly uri: string }
  | {
      readonly type: 'deep_link';
      readonly instanceId: string;
      readonly pairingId?: string;
      readonly route: InstanceRoute;
    }
  | { readonly type: 'ui_bundle_updated'; readonly status: UiBundleStatus }
  | { readonly type: 'host_constraints'; readonly lowData: boolean; readonly lowPower: boolean };

export type ZoneABridgeErrorCode =
  | PairErrorCode
  | 'invalid_envelope'
  | 'invalid_response'
  | 'invalid_url'
  | 'token_leak_rejected'
  | 'host_unavailable'
  | 'bridge_error';

export class ZoneABridgeError extends Error {
  readonly code: ZoneABridgeErrorCode;

  constructor(code: ZoneABridgeErrorCode, message: string) {
    super(message);
    this.name = 'ZoneABridgeError';
    this.code = code;
  }
}

export interface WebKitMessageHandlerLike {
  postMessage(message: unknown): Promise<unknown> | unknown;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
  readonly length?: number;
  key?(index: number): string | null;
}

export { ANDROID_ZONE_A_ORIGIN, type ImpNativeIntakeBridge, detectNativeIntakeBridge, isAndroidZoneAOrigin };
export type ZoneAHostPlatform = 'ios' | 'android' | 'web';

export interface ZoneAHostBridge {
  readonly version: 1;
  readonly kind: 'webkit' | 'unavailable';
  readonly platform?: ZoneAHostPlatform;
  readonly nativeIntake?: ImpNativeIntakeBridge | null;
  call<K extends ZoneAOp>(op: K, args: ZoneAOpMap[K]['args']): Promise<ZoneAOpMap[K]['result']>;
  loadRegistry(): Promise<RegistryLoadResult>;
  saveRegistry(registry: InstanceRegistry): Promise<{ readonly ok: true }>;
  probeServer(args: { readonly baseUrl: string; readonly timeoutMs?: number }): Promise<ServerProbeResult>;
  scanQr(): Promise<{ readonly uri: string | null }>;
  exchangePair(args: PairExchangeArgs): Promise<PairExchangeResult>;
  openInstance(args: InstanceOpenArgs): Promise<InstanceOpenResult>;
  disconnectInstance(pairingId: string): Promise<InstanceDisconnectResult>;
  setInstancePushMode(pairingId: string, mode: PushMode | 'off'): Promise<InstanceSetPushModeResult>;
  wipeInstanceSpace(pairingId: string, storeId: string): Promise<{ readonly wiped: boolean }>;
  openSso(args: AuthOpenSsoArgs): Promise<AuthOpenSsoResult>;
  openExternal(url: string): Promise<{ readonly opened: boolean }>;
  reportIssue(args: ReportIssueArgs): Promise<{ readonly submitted: boolean }>;
  unlockBiometric(reason: string): Promise<{ readonly unlocked: boolean }>;
  getUiBundleStatus(): Promise<UiBundleStatus>;
  checkUiBundle(args?: UiBundleCheckArgs): Promise<UiBundleCheckResult>;
  applyUiBundle(): Promise<UiBundleStatus>;
  setUiBundlePinned(pinned: boolean): Promise<UiBundleStatus>;
  resetUiBundle(): Promise<UiBundleStatus>;
  onEvent(listener: (event: ZoneANativeEvent) => void, signal?: AbortSignal): () => void;
}

/** Options for constructing the fail-closed `createUnavailableZoneABridge`. */
export interface UnavailableZoneABridgeOptions {
  readonly eventTarget?: EventTarget | null;
  readonly platform?: ZoneAHostPlatform;
  readonly nativeIntake?: ImpNativeIntakeBridge | null;
}

/** User-facing message returned when Zone A runs without a native `impZoneA` bridge. */
export const ZONE_A_HOST_UNAVAILABLE_MESSAGE =
  'Native host bridge is unavailable. Open your Impromptu server directly in your browser or install the PWA.';

const VALID_OPS: ReadonlySet<string> = new Set<ZoneAOp>([
  'registry.load',
  'registry.save',
  'server.probe',
  'pair.scanQr',
  'pair.exchange',
  'instance.open',
  'instance.disconnect',
  'instance.setPushMode',
  'instance.wipeSpacePartition',
  'auth.openSso',
  'system.openExternal',
  'system.reportIssue',
  'biometric.unlock',
  'uiBundle.status',
  'uiBundle.check',
  'uiBundle.apply',
  'uiBundle.setPinned',
  'uiBundle.reset',
]);

function parseUiBundleStatus(raw: unknown, label: string): UiBundleStatus {
  const rec = asRecord(raw, label);
  const activeSource = rec['activeSource'];
  if (activeSource !== 'bundled' && activeSource !== 'hot_reload') {
    throw new ZoneABridgeError('invalid_response', `${label} activeSource must be bundled or hot_reload.`);
  }
  const activeVersion = rec['activeVersion'];
  const bundledVersion = rec['bundledVersion'];
  const pinnedToBundled = rec['pinnedToBundled'];
  if (!isValidUiVersion(activeVersion) || !isValidUiVersion(bundledVersion) || typeof pinnedToBundled !== 'boolean') {
    throw new ZoneABridgeError('invalid_response', `${label} returned invalid version or pin fields.`);
  }
  const pendingUpdateVersion = rec['pendingUpdateVersion'];
  if (pendingUpdateVersion !== undefined && !isValidUiVersion(pendingUpdateVersion)) {
    throw new ZoneABridgeError('invalid_response', `${label} returned an invalid pendingUpdateVersion.`);
  }
  const lastError = typeof rec['lastError'] === 'string' && rec['lastError'] ? rec['lastError'] : undefined;
  const manifestUrl = typeof rec['manifestUrl'] === 'string' && rec['manifestUrl'] ? rec['manifestUrl'] : undefined;
  return Object.freeze({
    activeSource,
    activeVersion,
    bundledVersion,
    pinnedToBundled,
    ...(lastError !== undefined ? { lastError } : {}),
    ...(manifestUrl !== undefined ? { manifestUrl } : {}),
    ...(pendingUpdateVersion !== undefined ? { pendingUpdateVersion } : {}),
  });
}

const TLS_ERR_RE = /(?:^|[^a-z0-9])(?:tls|ssl|cert|certificate|ats|sec_error|err_cert)(?:$|[^a-z0-9])/i;
const UTF8 = new TextEncoder();

function cloneAndValidateJson(
  value: unknown,
  depth: number,
  seen: Set<object>,
  label: string,
  rejectTier1: boolean,
): unknown {
  if (value === null || typeof value === 'boolean' || typeof value === 'string') {
    return value;
  }
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) {
      throw new ZoneABridgeError('invalid_envelope', `${label}: non-finite number is not allowed.`);
    }
    return value;
  }
  if (typeof value !== 'object') {
    throw new ZoneABridgeError('invalid_envelope', `${label}: unsupported value type "${typeof value}".`);
  }
  if (depth > ZONE_A_MAX_DEPTH) {
    throw new ZoneABridgeError(
      'invalid_envelope',
      `${label}: JSON nesting depth exceeds ${ZONE_A_MAX_DEPTH}.`,
    );
  }
  if (seen.has(value)) {
    throw new ZoneABridgeError('invalid_envelope', `${label}: circular reference is not allowed.`);
  }
  seen.add(value);
  try {
    if (Array.isArray(value)) {
      const out: unknown[] = new Array(value.length);
      for (let i = 0; i < value.length; i += 1) {
        out[i] = cloneAndValidateJson(value[i], depth + 1, seen, label, rejectTier1);
      }
      return out;
    }
    const proto = Object.getPrototypeOf(value);
    if (proto !== Object.prototype && proto !== null) {
      throw new ZoneABridgeError('invalid_envelope', `${label}: only plain JSON objects are allowed.`);
    }
    const out: Record<string, unknown> = {};
    const rec = value as Record<string, unknown>;
    for (const key of Object.getOwnPropertyNames(rec)) {
      if (FORBIDDEN_PROTO_KEYS.has(key)) {
        throw new ZoneABridgeError('invalid_envelope', `${label}: forbidden key "${key}".`);
      }
      if (rejectTier1 && FORBIDDEN_TIER1_KEYS.has(key)) {
        throw new ZoneABridgeError(
          'token_leak_rejected',
          `${label}: Tier 1 credential field "${key}" must never cross into Zone A JS.`,
        );
      }
      out[key] = cloneAndValidateJson(rec[key], depth + 1, seen, label, rejectTier1);
    }
    return out;
  } finally {
    seen.delete(value);
  }
}

/**
 * Validate and clone a JSON bridge payload: `<= 64 KiB` UTF-8, nesting depth
 * `<= 16`, plain JSON values only, rejecting `__proto__`/`constructor`/`prototype`
 * (and optionally Tier 1 secret keys).
 */
export function validateBridgeJson(
  value: unknown,
  label = 'impZoneA',
  opts: { readonly rejectTier1?: boolean } = {},
): { readonly value: unknown; readonly byteLength: number } {
  const cloned = cloneAndValidateJson(value, 1, new Set(), label, opts.rejectTier1 ?? false);
  const encoded = UTF8.encode(JSON.stringify(cloned));
  if (encoded.byteLength > ZONE_A_MAX_ENVELOPE_BYTES) {
    throw new ZoneABridgeError(
      'invalid_envelope',
      `${label}: envelope size ${encoded.byteLength} exceeds ${ZONE_A_MAX_ENVELOPE_BYTES} bytes.`,
    );
  }
  return { value: cloned, byteLength: encoded.byteLength };
}

function asRecord(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new ZoneABridgeError('invalid_response', `${label}: expected object.`);
  }
  return value as Record<string, unknown>;
}

function parseCredentialIds(value: unknown, label: string): string[] {
  if (!Array.isArray(value) || !value.every((v) => typeof v === 'string' && isUuidV4(v))) {
    throw new ZoneABridgeError('invalid_response', `${label}: credentialPairingIds must be UUIDv4 strings.`);
  }
  return Array.from(new Set(value.map((v) => v.toLowerCase())));
}

function parseRegistryOrThrow(raw: unknown, label: string): InstanceRegistry {
  try {
    return parseInstanceRegistry(raw);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    throw new ZoneABridgeError('invalid_response', `${label}: ${msg}`);
  }
}

function validateRequestArgs<K extends ZoneAOp>(op: K, args: ZoneAOpMap[K]['args']): void {
  if (!VALID_OPS.has(op)) {
    throw new ZoneABridgeError('invalid_envelope', `Unsupported impZoneA op "${String(op)}".`);
  }
  const rec = asRecord(args, `${op} args`);
  if (op === 'system.openExternal') {
    const url = rec['url'];
    if (typeof url !== 'string' || !isSafeExternalUrl(url)) {
      throw new ZoneABridgeError('invalid_url', 'system.openExternal accepts http(s) URLs only.');
    }
  } else if (op === 'server.probe' || op === 'auth.openSso') {
    const baseUrl = rec['baseUrl'];
    if (typeof baseUrl !== 'string' || !normalizeServerUrl(baseUrl).ok) {
      throw new ZoneABridgeError('invalid_url', `${op} requires a valid server baseUrl.`);
    }
    if (op === 'auth.openSso') {
      if (rec['pairingId'] !== undefined && (typeof rec['pairingId'] !== 'string' || !isUuidV4(rec['pairingId']))) {
        throw new ZoneABridgeError('invalid_envelope', 'auth.openSso pairingId must be a UUIDv4.');
      }
      if (rec['startUrl'] !== undefined && (typeof rec['startUrl'] !== 'string' || !isSafeExternalUrl(rec['startUrl']))) {
        throw new ZoneABridgeError('invalid_url', 'auth.openSso startUrl must be an http(s) URL.');
      }
      if (rec['redirectUri'] !== undefined && rec['redirectUri'] !== OIDC_MOBILE_REDIRECT_URI) {
        throw new ZoneABridgeError('invalid_url', 'auth.openSso redirectUri must match impromptu://auth/callback.');
      }
      if (rec['codeChallengeMethod'] !== undefined && rec['codeChallengeMethod'] !== 'S256') {
        throw new ZoneABridgeError('invalid_envelope', 'auth.openSso codeChallengeMethod must be S256.');
      }
    }
  } else if (op === 'pair.exchange') {
    if (typeof rec['pairingId'] !== 'string' || !isUuidV4(rec['pairingId'])) {
      throw new ZoneABridgeError('invalid_envelope', 'pair.exchange pairingId must be a UUIDv4.');
    }
    if (typeof rec['baseUrl'] !== 'string' || !normalizeServerUrl(rec['baseUrl'], { requireExplicitScheme: true }).ok) {
      throw new ZoneABridgeError('invalid_url', 'pair.exchange requires a valid server baseUrl.');
    }
    if (typeof rec['expectedInstanceId'] !== 'string' || !isValidInstanceId(rec['expectedInstanceId'])) {
      throw new ZoneABridgeError('invalid_envelope', 'pair.exchange requires a valid expectedInstanceId.');
    }
    if (typeof rec['code'] !== 'string' || !rec['code'].trim()) {
      throw new ZoneABridgeError('invalid_envelope', 'pair.exchange requires a non-empty code.');
    }
    if (typeof rec['deviceLabel'] !== 'string' || !rec['deviceLabel'].trim()) {
      throw new ZoneABridgeError('invalid_envelope', 'pair.exchange requires a non-empty deviceLabel.');
    }
  } else if (
    op === 'instance.open' ||
    op === 'instance.disconnect' ||
    op === 'instance.setPushMode' ||
    op === 'instance.wipeSpacePartition'
  ) {
    if (typeof rec['pairingId'] !== 'string' || !isUuidV4(rec['pairingId'])) {
      throw new ZoneABridgeError('invalid_envelope', `${op} pairingId must be a UUIDv4.`);
    }
    if (
      op === 'instance.setPushMode' &&
      rec['mode'] !== 'e2ee' &&
      rec['mode'] !== 'wake' &&
      rec['mode'] !== 'off'
    ) {
      throw new ZoneABridgeError('invalid_envelope', 'instance.setPushMode mode must be e2ee, wake, or off.');
    }
    if (op === 'instance.wipeSpacePartition') {
      const storeId = rec['storeId'];
      if (
        typeof storeId !== 'string' ||
        !isValidWorkbenchSpaceId(storeId) ||
        storeId === 'default' ||
        storeId === 'personal'
      ) {
        throw new ZoneABridgeError(
          'invalid_envelope',
          'instance.wipeSpacePartition storeId must be a valid shared space ID.',
        );
      }
    }
    if (op === 'instance.open' && rec['route'] !== undefined && !parseInstanceRoute(rec['route'])) {
      throw new ZoneABridgeError('invalid_envelope', 'instance.open route is invalid.');
    }
    if (
      op === 'instance.open' &&
      rec['mode'] !== undefined &&
      rec['mode'] !== 'auto' &&
      rec['mode'] !== 'online' &&
      rec['mode'] !== 'offline'
    ) {
      throw new ZoneABridgeError('invalid_envelope', 'instance.open mode must be auto, online, or offline.');
    }
  } else if (op === 'registry.save') {
    parseRegistryOrThrow(rec['registry'], 'registry.save');
  } else if (op === 'system.reportIssue') {
    if (typeof rec['summary'] !== 'string' || !rec['summary'].trim()) {
      throw new ZoneABridgeError('invalid_envelope', 'system.reportIssue requires a non-empty summary.');
    }
  } else if (op === 'biometric.unlock') {
    if (typeof rec['reason'] !== 'string' || !rec['reason'].trim()) {
      throw new ZoneABridgeError('invalid_envelope', 'biometric.unlock requires a non-empty reason.');
    }
  } else if (op === 'uiBundle.check') {
    if (rec['manifestUrl'] !== undefined) {
      if (typeof rec['manifestUrl'] !== 'string' || !isAllowedUiBundleManifestUrl(rec['manifestUrl'])) {
        throw new ZoneABridgeError(
          'invalid_url',
          'uiBundle.check manifestUrl must use https:// (or 127.0.0.1 loopback).',
        );
      }
    }
  } else if (op === 'uiBundle.setPinned') {
    if (typeof rec['pinned'] !== 'boolean') {
      throw new ZoneABridgeError('invalid_envelope', 'uiBundle.setPinned requires a boolean pinned flag.');
    }
  }
}

function validateResponse<K extends ZoneAOp>(
  op: K,
  args: ZoneAOpMap[K]['args'],
  raw: unknown,
): ZoneAOpMap[K]['result'] {
  const { value } = validateBridgeJson(raw, `${op} reply`, { rejectTier1: true });
  const rec = asRecord(value, `${op} reply`);

  switch (op) {
    case 'registry.load':
      return {
        registry: parseRegistryOrThrow(rec['registry'], op),
        credentialPairingIds: parseCredentialIds(rec['credentialPairingIds'], op),
      } as ZoneAOpMap[K]['result'];
    case 'registry.save':
      if (rec['ok'] !== true) throw new ZoneABridgeError('invalid_response', 'registry.save expected ok: true.');
      return { ok: true } as ZoneAOpMap[K]['result'];
    case 'server.probe': {
      const status = rec['status'];
      const baseUrl = rec['baseUrl'];
      if (typeof baseUrl !== 'string') {
        throw new ZoneABridgeError('invalid_response', 'server.probe missing baseUrl.');
      }
      if (status === 'ok') {
        const hs = parseDiscoveryHandshake(rec['handshake']);
        if (!hs.ok) {
          return { status: 'unreachable', baseUrl, error: hs.error } as ZoneAOpMap[K]['result'];
        }
        return { status: 'ok', baseUrl, handshake: hs.value } as ZoneAOpMap[K]['result'];
      }
      if (status === 'sso_required' && typeof rec['httpStatus'] === 'number') {
        const loc = typeof rec['location'] === 'string' ? rec['location'] : undefined;
        return {
          status: 'sso_required',
          baseUrl,
          httpStatus: rec['httpStatus'],
          ...(loc !== undefined ? { location: loc } : {}),
        } as ZoneAOpMap[K]['result'];
      }
      if (status === 'legacy' && typeof rec['httpStatus'] === 'number') {
        return { status: 'legacy', baseUrl, httpStatus: rec['httpStatus'] } as ZoneAOpMap[K]['result'];
      }
      if (status === 'unreachable' && typeof rec['error'] === 'string') {
        return {
          status: 'unreachable',
          baseUrl: scrubPairingUrl(baseUrl),
          error: scrubPairingSecrets(rec['error']),
          ...(typeof rec['tlsFailed'] === 'boolean' ? { tlsFailed: rec['tlsFailed'] } : {}),
        } as ZoneAOpMap[K]['result'];
      }
      throw new ZoneABridgeError('invalid_response', 'server.probe returned an invalid status payload.');
    }
    case 'pair.scanQr':
      if (rec['uri'] !== null && typeof rec['uri'] !== 'string') {
        throw new ZoneABridgeError('invalid_response', 'pair.scanQr uri must be string or null.');
      }
      return { uri: rec['uri'] } as ZoneAOpMap[K]['result'];
    case 'pair.exchange': {
      const req = args as PairExchangeArgs;
      const pairingId = rec['pairingId'];
      const deviceId = rec['deviceId'];
      const instanceId = rec['instanceId'];
      const principal = rec['principal'];
      const scopes = rec['scopes'];
      if (
        typeof pairingId !== 'string' ||
        typeof deviceId !== 'string' ||
        !deviceId.trim() ||
        typeof instanceId !== 'string' ||
        !isValidInstanceId(instanceId) ||
        typeof principal !== 'string' ||
        !principal.trim() ||
        !Array.isArray(scopes) ||
        !scopes.every((s) => typeof s === 'string')
      ) {
        throw new ZoneABridgeError('invalid_response', 'pair.exchange returned an invalid payload.');
      }
      if (pairingId.toLowerCase() !== req.pairingId.toLowerCase()) {
        throw new ZoneABridgeError('identity_mismatch', 'pair.exchange returned a mismatched pairingId.');
      }
      if (instanceId !== req.expectedInstanceId) {
        throw new ZoneABridgeError('identity_mismatch', describePairError('identity_mismatch'));
      }
      const identityChanged = rec['identityChanged'];
      const deviceChanged = rec['deviceChanged'];
      if (
        (identityChanged !== undefined && typeof identityChanged !== 'boolean') ||
        (deviceChanged !== undefined && typeof deviceChanged !== 'boolean')
      ) {
        throw new ZoneABridgeError('invalid_response', 'pair.exchange returned invalid re-pair flags.');
      }
      return {
        pairingId: pairingId.toLowerCase(),
        deviceId,
        instanceId,
        principal,
        scopes: [...scopes],
        ...(identityChanged !== undefined ? { identityChanged } : {}),
        ...(deviceChanged !== undefined ? { deviceChanged } : {}),
      } as ZoneAOpMap[K]['result'];
    }
    case 'instance.open': {
      const state = rec['state'];
      if (state !== 'opened_online' && state !== 'opened_offline' && state !== 'fallback') {
        throw new ZoneABridgeError('invalid_response', 'instance.open returned an invalid state.');
      }
      const reason = typeof rec['reason'] === 'string' ? rec['reason'] : undefined;
      const registry =
        rec['registry'] !== undefined && rec['registry'] !== null
          ? parseRegistryOrThrow(rec['registry'], op)
          : undefined;
      return {
        state,
        ...(reason !== undefined ? { reason } : {}),
        ...(registry !== undefined ? { registry } : {}),
      } as ZoneAOpMap[K]['result'];
    }
    case 'instance.disconnect':
      if (rec['ok'] !== true || typeof rec['serverRevoked'] !== 'boolean') {
        throw new ZoneABridgeError('invalid_response', 'instance.disconnect returned an invalid payload.');
      }
      return {
        ok: true,
        serverRevoked: rec['serverRevoked'],
        registry: parseRegistryOrThrow(rec['registry'], op),
      } as ZoneAOpMap[K]['result'];
    case 'instance.setPushMode': {
      const status = rec['status'];
      if (
        typeof rec['ok'] !== 'boolean' ||
        (status !== 'unsupported' && status !== 'prompt' && status !== 'granted' && status !== 'denied')
      ) {
        throw new ZoneABridgeError('invalid_response', 'instance.setPushMode returned an invalid payload.');
      }
      if (rec['reason'] !== undefined && rec['reason'] !== null && typeof rec['reason'] !== 'string') {
        throw new ZoneABridgeError('invalid_response', 'instance.setPushMode reason must be a string.');
      }
      const reason = typeof rec['reason'] === 'string' && rec['reason'].trim() ? rec['reason'].trim() : undefined;
      return {
        ok: rec['ok'],
        status,
        ...(reason !== undefined ? { reason } : {}),
        registry: parseRegistryOrThrow(rec['registry'], op),
      } as ZoneAOpMap[K]['result'];
    }
    case 'instance.wipeSpacePartition':
      if (typeof rec['wiped'] !== 'boolean') {
        throw new ZoneABridgeError('invalid_response', 'instance.wipeSpacePartition expected boolean wiped.');
      }
      return { wiped: rec['wiped'] } as ZoneAOpMap[K]['result'];
    case 'auth.openSso': {
      if (typeof rec['completed'] !== 'boolean') {
        throw new ZoneABridgeError('invalid_response', 'auth.openSso expected boolean completed.');
      }
      const cb = rec['callbackUri'];
      if (cb !== undefined && cb !== null && typeof cb !== 'string') {
        throw new ZoneABridgeError('invalid_response', 'auth.openSso callbackUri must be a string.');
      }
      return {
        completed: rec['completed'],
        ...(typeof cb === 'string' && cb ? { callbackUri: cb } : {}),
      } as ZoneAOpMap[K]['result'];
    }
    case 'system.openExternal':
      if (typeof rec['opened'] !== 'boolean') {
        throw new ZoneABridgeError('invalid_response', 'system.openExternal expected boolean opened.');
      }
      return { opened: rec['opened'] } as ZoneAOpMap[K]['result'];
    case 'system.reportIssue':
      if (typeof rec['submitted'] !== 'boolean') {
        throw new ZoneABridgeError('invalid_response', 'system.reportIssue expected boolean submitted.');
      }
      return { submitted: rec['submitted'] } as ZoneAOpMap[K]['result'];
    case 'biometric.unlock':
      if (typeof rec['unlocked'] !== 'boolean') {
        throw new ZoneABridgeError('invalid_response', 'biometric.unlock expected boolean unlocked.');
      }
      return { unlocked: rec['unlocked'] } as ZoneAOpMap[K]['result'];
    case 'uiBundle.status':
    case 'uiBundle.apply':
    case 'uiBundle.setPinned':
    case 'uiBundle.reset':
      return parseUiBundleStatus(rec, op) as ZoneAOpMap[K]['result'];
    case 'uiBundle.check': {
      const outcome = rec['outcome'];
      if (
        outcome !== 'up_to_date' &&
        outcome !== 'updated' &&
        outcome !== 'pinned' &&
        outcome !== 'rolled_back' &&
        outcome !== 'rejected'
      ) {
        throw new ZoneABridgeError('invalid_response', 'uiBundle.check returned an invalid outcome.');
      }
      const status = parseUiBundleStatus(rec['status'], 'uiBundle.check.status');
      const reason = typeof rec['reason'] === 'string' && rec['reason'] ? rec['reason'] : undefined;
      return Object.freeze({
        outcome,
        status,
        ...(reason !== undefined ? { reason } : {}),
      }) as ZoneAOpMap[K]['result'];
    }
  }
}

/** Extract a typed `ZoneABridgeError` from a `WKScriptMessageHandlerWithReply` rejection. */
export function normalizeBridgeError(op: ZoneAOp, err: unknown): ZoneABridgeError {
  if (err instanceof ZoneABridgeError) {
    const clean = scrubPairingSecrets(err.message);
    return clean === err.message ? err : new ZoneABridgeError(err.code, clean);
  }
  if (err && typeof err === 'object') {
    const rec = err as Record<string, unknown>;
    if (isPairErrorCode(rec['code'])) {
      const msg =
        typeof rec['message'] === 'string' && rec['message']
          ? scrubPairingSecrets(rec['message'])
          : describePairError(rec['code']);
      return new ZoneABridgeError(rec['code'], msg);
    }
  }
  const rawMsg = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
  const trimmed = rawMsg.trim();
  if (trimmed.startsWith('{') && trimmed.endsWith('}')) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        const rec = parsed as Record<string, unknown>;
        if (isPairErrorCode(rec['code'])) {
          const msg =
            typeof rec['message'] === 'string' && rec['message']
              ? scrubPairingSecrets(rec['message'])
              : describePairError(rec['code']);
          return new ZoneABridgeError(rec['code'], msg);
        }
        if (typeof rec['message'] === 'string' && rec['message']) {
          return new ZoneABridgeError(
            op === 'pair.exchange' ? 'network_error' : 'bridge_error',
            scrubPairingSecrets(rec['message']),
          );
        }
      }
    } catch {
      // Fall through to plain-string matching.
    }
  }
  const prefix = trimmed.split(':', 1)[0]?.trim() ?? '';
  if (isPairErrorCode(prefix)) {
    return new ZoneABridgeError(prefix, describePairError(prefix));
  }
  if (op === 'pair.exchange') {
    const code: PairErrorCode = TLS_ERR_RE.test(trimmed) ? 'tls_failed' : 'network_error';
    return new ZoneABridgeError(code, describePairError(code));
  }
  return new ZoneABridgeError('bridge_error', scrubPairingSecrets(trimmed) || `impZoneA ${op} failed.`);
}

/** Validate a native -> Zone A `imp:zone-a` `CustomEvent.detail` payload. */
export function parseZoneANativeEvent(raw: unknown): ZoneANativeEvent | null {
  try {
    const { value } = validateBridgeJson(raw, ZONE_A_EVENT_NAME, { rejectTier1: true });
    const rec = asRecord(value, ZONE_A_EVENT_NAME);
    const type = rec['type'];
    if (type === 'registry_updated') {
      return Object.freeze({
        type: 'registry_updated',
        registry: parseInstanceRegistry(rec['registry']),
        credentialPairingIds: parseCredentialIds(rec['credentialPairingIds'], type),
      });
    }
    if (type === 'instance_fallback') {
      const pairingId = rec['pairingId'];
      const reason = rec['reason'];
      if (typeof pairingId !== 'string' || !isUuidV4(pairingId) || typeof reason !== 'string') return null;
      return Object.freeze({
        type: 'instance_fallback',
        pairingId: pairingId.toLowerCase(),
        reason: scrubPairingSecrets(reason),
        registry: parseInstanceRegistry(rec['registry']),
      });
    }
    if (type === 'pair_uri') {
      return typeof rec['uri'] === 'string' ? Object.freeze({ type: 'pair_uri', uri: rec['uri'] }) : null;
    }
    if (type === 'deep_link') {
      const instanceId = rec['instanceId'];
      const route = parseInstanceRoute(rec['route']);
      if (typeof instanceId !== 'string' || !isValidInstanceId(instanceId) || !route) return null;
      const rawPairingId = rec['pairingId'];
      if (rawPairingId !== undefined && rawPairingId !== null) {
        if (typeof rawPairingId !== 'string' || !isUuidV4(rawPairingId)) return null;
        return Object.freeze({
          type: 'deep_link',
          instanceId,
          pairingId: rawPairingId.toLowerCase(),
          route,
        });
      }
      return Object.freeze({ type: 'deep_link', instanceId, route });
    }
    if (type === 'ui_bundle_updated') {
      return Object.freeze({
        type: 'ui_bundle_updated',
        status: parseUiBundleStatus(rec['status'], 'ui_bundle_updated.status'),
      });
    }
    if (type === 'host_constraints') {
      const lowData = rec['lowData'];
      const lowPower = rec['lowPower'];
      if (typeof lowData !== 'boolean' || typeof lowPower !== 'boolean') return null;
      return Object.freeze({ type: 'host_constraints', lowData, lowPower });
    }
    return null;
  } catch {
    return null;
  }
}

function defaultEventTarget(): EventTarget | null {
  return typeof globalThis.window !== 'undefined' ? globalThis.window : null;
}

function buildFrozenBridge(
  kind: 'webkit' | 'unavailable',
  dispatch: <K extends ZoneAOp>(envelope: ZoneARequestEnvelope<K>) => Promise<unknown>,
  eventTarget: EventTarget | null,
  meta: { readonly platform: ZoneAHostPlatform; readonly nativeIntake: ImpNativeIntakeBridge | null },
): ZoneAHostBridge {
  let seq = 0;

  async function call<K extends ZoneAOp>(
    op: K,
    args: ZoneAOpMap[K]['args'],
  ): Promise<ZoneAOpMap[K]['result']> {
    seq += 1;
    const envelope = { v: ZONE_A_BRIDGE_VERSION, id: `za-${seq}`, op, args };
    const { value } = validateBridgeJson(envelope, `${op} request`, { rejectTier1: true });
    const clean = value as ZoneARequestEnvelope<K>;
    validateRequestArgs(op, clean.args);
    let rawReply: unknown;
    try {
      rawReply = await dispatch(clean);
    } catch (err) {
      throw normalizeBridgeError(op, err);
    }
    if (typeof rawReply === 'string') {
      if (UTF8.encode(rawReply).byteLength > ZONE_A_MAX_ENVELOPE_BYTES) {
        throw new ZoneABridgeError('invalid_envelope', `${op} reply exceeds ${ZONE_A_MAX_ENVELOPE_BYTES} bytes.`);
      }
      try {
        rawReply = JSON.parse(rawReply);
      } catch {
        throw new ZoneABridgeError('invalid_response', `${op} reply was not valid JSON.`);
      }
    }
    return validateResponse(op, clean.args, rawReply);
  }

  function onEvent(listener: (event: ZoneANativeEvent) => void, signal?: AbortSignal): () => void {
    if (!eventTarget || signal?.aborted) return () => {};
    const handler = (ev: Event): void => {
      const detail = (ev as CustomEvent<unknown>).detail;
      const parsed = parseZoneANativeEvent(detail);
      if (parsed) listener(parsed);
    };
    eventTarget.addEventListener(ZONE_A_EVENT_NAME, handler);
    const unsubscribe = (): void => {
      eventTarget.removeEventListener(ZONE_A_EVENT_NAME, handler);
      signal?.removeEventListener('abort', unsubscribe);
    };
    signal?.addEventListener('abort', unsubscribe, { once: true });
    return unsubscribe;
  }

  return Object.freeze<ZoneAHostBridge>({
    version: ZONE_A_BRIDGE_VERSION,
    kind,
    platform: meta.platform,
    nativeIntake: meta.nativeIntake,
    call,
    loadRegistry: () => call('registry.load', {}),
    saveRegistry: (registry) => call('registry.save', { registry }),
    probeServer: (args) => call('server.probe', args),
    scanQr: () => call('pair.scanQr', {}),
    exchangePair: (args) => call('pair.exchange', args),
    openInstance: (args) => call('instance.open', args),
    disconnectInstance: (pairingId) => call('instance.disconnect', { pairingId }),
    setInstancePushMode: (pairingId, mode) => call('instance.setPushMode', { pairingId, mode }),
    wipeInstanceSpace: (pairingId, storeId) => call('instance.wipeSpacePartition', { pairingId, storeId }),
    openSso: (args) => call('auth.openSso', args),
    openExternal: (url) => call('system.openExternal', { url }),
    reportIssue: (args) => call('system.reportIssue', args),
    unlockBiometric: (reason) => call('biometric.unlock', { reason }),
    getUiBundleStatus: () => call('uiBundle.status', {}),
    checkUiBundle: (args = {}) => call('uiBundle.check', args),
    applyUiBundle: () => call('uiBundle.apply', {}),
    setUiBundlePinned: (pinned) => call('uiBundle.setPinned', { pinned }),
    resetUiBundle: () => call('uiBundle.reset', {}),
    onEvent,
  });
}

/** Create a frozen bridge backed by `window.webkit.messageHandlers.impZoneA`. */
export function createWebKitZoneABridge(
  handler: WebKitMessageHandlerLike,
  opts: {
    readonly eventTarget?: EventTarget | null;
    readonly nativeIntake?: ImpNativeIntakeBridge | null;
  } = {},
): ZoneAHostBridge {
  const target = opts.eventTarget === undefined ? defaultEventTarget() : opts.eventTarget;
  const nativeIntake = opts.nativeIntake === undefined ? detectNativeIntakeBridge() : opts.nativeIntake;
  return buildFrozenBridge(
    'webkit',
    (envelope) => Promise.resolve(handler.postMessage(envelope)),
    target,
    { platform: 'ios', nativeIntake },
  );
}

/**
 * Purge ONLY the cached storage & push subscription keys scoped to `(instanceId, principalHash, storeId)`
 * when a single shared space is revoked (`403 member_revoked`). Never touches `personal`, `default`,
 * other shared spaces, or sibling `pairing_id`s (`specs/multi-user.md`).
 */
export function purgeScopedSpaceKeys(
  storage: StorageLike | null,
  args: {
    readonly instanceId: string;
    readonly principalHash: string;
    readonly storeId: string;
    readonly pairingId?: string;
  },
): number {
  const storeId = args.storeId.trim().toLowerCase();
  if (!storage || !storeId || storeId === 'default' || storeId === 'personal') return 0;
  if (typeof storage.length !== 'number' || typeof storage.key !== 'function') return 0;
  const basePrefixes = [
    `imp.wb.v2:${args.instanceId}:space:${args.principalHash}:${storeId}`,
    `imp.wb.v2:${args.instanceId}:push:${args.principalHash}:${storeId}`,
    `imp-wb-v2:${args.instanceId}:${args.principalHash}:${storeId}`,
    `imp.zone_a.v1:space_push:${args.instanceId}:${args.principalHash}:${storeId}`,
  ];
  if (args.pairingId) {
    basePrefixes.push(`imp.zone_a.v1:push_route:${args.pairingId.toLowerCase()}:${storeId}`);
  }
  const toRemove: string[] = [];
  for (let i = 0; i < storage.length; i += 1) {
    const k = storage.key(i);
    if (!k) continue;
    if (basePrefixes.some((base) => k === base || k.startsWith(`${base}:`))) {
      toRemove.push(k);
    }
  }
  for (const k of toRemove) storage.removeItem(k);
  return toRemove.length;
}

/**
 * Create a frozen fail-closed `ZoneAHostBridge` used when Zone A loads without
 * a native `window.webkit.messageHandlers.impZoneA` host bridge.
 *
 * `registry.load` and `uiBundle.status` return empty/bundled read-only defaults
 * with zero DOM storage access so the shell can render an honest unavailable
 * state (and host native-intake staging). Every other operation rejects with
 * `ZoneABridgeError('host_unavailable', ...)` instead of fabricating success.
 */
export function createUnavailableZoneABridge(opts: UnavailableZoneABridgeOptions = {}): ZoneAHostBridge {
  const target = opts.eventTarget === undefined ? defaultEventTarget() : opts.eventTarget;
  const platform: ZoneAHostPlatform = opts.platform ?? detectFallbackHostPlatform();
  const nativeIntake = opts.nativeIntake === undefined ? detectNativeIntakeBridge() : opts.nativeIntake;

  async function dispatch<K extends ZoneAOp>(envelope: ZoneARequestEnvelope<K>): Promise<unknown> {
    if (envelope.op === 'registry.load') {
      return {
        registry: createEmptyRegistry(),
        credentialPairingIds: [],
      };
    }
    if (envelope.op === 'uiBundle.status') {
      return {
        activeSource: 'bundled',
        activeVersion: 'bundled',
        bundledVersion: 'bundled',
        pinnedToBundled: true,
      } satisfies UiBundleStatus;
    }
    throw new ZoneABridgeError('host_unavailable', ZONE_A_HOST_UNAVAILABLE_MESSAGE);
  }

  return buildFrozenBridge('unavailable', dispatch, target, { platform, nativeIntake });
}

/** Minimal `:root` element surface used to stamp Zone A constraint attributes. */
export interface ZoneAConstraintRootLike {
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
}

/** Minimal prefetch scheduler surface receiving Zone A host constraint hints. */
export type ZoneAPrefetchConstraintTarget = Pick<PrefetchScheduler, 'setHostConstraintHint'>;

function setRootFlag(root: ZoneAConstraintRootLike, name: string, enabled: boolean): void {
  if (enabled) {
    if (root.getAttribute(name) !== 'true') root.setAttribute(name, 'true');
  } else if (root.getAttribute(name) !== null) {
    root.removeAttribute(name);
  }
}

function defaultConstraintRoot(): ZoneAConstraintRootLike | null {
  return typeof globalThis.document !== 'undefined' ? (globalThis.document?.documentElement ?? null) : null;
}

function readSharedPrefetchTarget(scope: Record<symbol, unknown>): ZoneAPrefetchConstraintTarget | null {
  const cand = scope[PREFETCH_SCHEDULER_SYMBOL];
  if (cand && typeof cand === 'object' && typeof (cand as { setHostConstraintHint?: unknown }).setHostConstraintHint === 'function') {
    return cand as ZoneAPrefetchConstraintTarget;
  }
  return null;
}

/** Read initial native `data-low-data` / `data-low-power` flags stamped on `:root`. */
export function readHostConstraintsFromRoot(root: ZoneAConstraintRootLike | null | undefined): ZoneAHostConstraints {
  const isOn = (v: string | null | undefined): boolean => v !== null && v !== undefined && v !== 'false';
  return Object.freeze({
    lowData: root ? isOn(root.getAttribute('data-low-data')) : false,
    lowPower: root ? isOn(root.getAttribute('data-low-power')) : false,
  });
}

/** Apply `{ lowData, lowPower }` to `:root`, cache on `imp.prefetch.hint.v1`, and push to any active scheduler. */
export function applyZoneAHostConstraints(
  hint: HostConstraintHint,
  opts: {
    readonly root?: ZoneAConstraintRootLike | null;
    readonly prefetch?: ZoneAPrefetchConstraintTarget | null;
    readonly globalScope?: Record<symbol, unknown> | null;
  } = {},
): ZoneAHostConstraints {
  const frozen: ZoneAHostConstraints = Object.freeze({
    lowData: hint.lowData === true,
    lowPower: hint.lowPower === true,
  });
  const root = opts.root === undefined ? defaultConstraintRoot() : opts.root;
  if (root) {
    setRootFlag(root, 'data-low-data', frozen.lowData);
    setRootFlag(root, 'data-low-power', frozen.lowPower);
  }
  const scope = opts.globalScope === undefined
    ? (globalThis as unknown as Record<symbol, unknown>)
    : opts.globalScope;
  if (scope) {
    try { scope[PREFETCH_HINT_SYMBOL] = frozen; } catch { /* read-only scope */ }
  }
  const explicit = opts.prefetch ?? null;
  const shared = scope ? readSharedPrefetchTarget(scope) : null;
  if (explicit) explicit.setHostConstraintHint(frozen);
  if (shared && shared !== explicit) shared.setHostConstraintHint(frozen);
  return frozen;
}

/** Forward native Zone A `host_constraints` events (and initial `:root` state) into `@imp/core/prefetch`. */
export function attachZoneAHostConstraints(opts: {
  readonly bridge: Pick<ZoneAHostBridge, 'onEvent'> & { readonly platform?: ZoneAHostPlatform };
  readonly root?: ZoneAConstraintRootLike | null;
  readonly prefetch?: ZoneAPrefetchConstraintTarget | null;
  readonly globalScope?: Record<symbol, unknown> | null;
  readonly initial?: HostConstraintHint;
  readonly onChange?: (hint: ZoneAHostConstraints) => void;
  readonly signal?: AbortSignal;
}): {
  get(): ZoneAHostConstraints;
  sync(): ZoneAHostConstraints;
  dispose(): void;
} {
  const root = opts.root === undefined ? defaultConstraintRoot() : opts.root;
  let current: ZoneAHostConstraints = opts.initial
    ? Object.freeze({ lowData: opts.initial.lowData === true, lowPower: opts.initial.lowPower === true })
    : readHostConstraintsFromRoot(root);
  if (opts.signal?.aborted) {
    return Object.freeze({ get: () => current, sync: () => current, dispose: () => {} });
  }
  let disposed = false;
  const apply = (next: HostConstraintHint, notify: boolean): ZoneAHostConstraints => {
    if (disposed) return current;
    const prev = current;
    current = applyZoneAHostConstraints(next, {
      root,
      ...(opts.prefetch !== undefined ? { prefetch: opts.prefetch } : {}),
      ...(opts.globalScope !== undefined ? { globalScope: opts.globalScope } : {}),
    });
    if (notify && (prev.lowData !== current.lowData || prev.lowPower !== current.lowPower)) {
      opts.onChange?.(current);
    }
    return current;
  };
  apply(current, false);
  const unsub = opts.bridge.onEvent((ev) => {
    if (ev.type === 'host_constraints') {
      apply({ lowData: ev.lowData, lowPower: ev.lowPower }, true);
    }
  }, opts.signal);
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    unsub();
    opts.signal?.removeEventListener('abort', dispose);
  };
  opts.signal?.addEventListener('abort', dispose, { once: true });
  return Object.freeze({
    get: () => current,
    sync: () => apply(current, false),
    dispose,
  });
}

/** Tolerance (px) ignoring subpixel rounding between native WKWebView bounds and CSS layout height. */
export const KEYBOARD_LAYOUT_SHRINK_TOLERANCE_PX = 2;

/** Parse a finite non-negative pixel/number string, returning `0` on empty or invalid input. */
export function parseNonNegativePx(raw: string | null | undefined): number {
  const trimmed = raw?.trim() ?? '';
  if (!trimmed) return 0;
  const numeric = trimmed.replace(/px$/i, '').trim();
  if (!numeric) return 0;
  const n = Number(numeric);
  return Number.isFinite(n) && n > 0 ? n : 0;
}

/** True when `visualViewport.scale` is absent or within `tolerance` of `1` (not pinch-zoomed). */
export function isViewportUnzoomed(scale: number | null | undefined, tolerance = 0.05): boolean {
  if (typeof scale !== 'number' || !Number.isFinite(scale) || scale <= 0) return true;
  return Math.abs(scale - 1) < tolerance;
}

/**
 * Returns the remaining `--imp-inset-kb` padding (px) after subtracting layout-viewport
 * shrink already applied by WebKit (`interactive-widget=resizes-content`).
 */
export function computeEffectiveKeyboardInset(args: {
  readonly rawKeyboardPx: number;
  readonly referenceHeightPx: number;
  readonly layoutHeightPx: number;
  readonly zoomScale?: number | null;
}): number {
  const rawKb = Number.isFinite(args.rawKeyboardPx) && args.rawKeyboardPx > 0 ? args.rawKeyboardPx : 0;
  if (rawKb === 0) return 0;
  const refH = Number.isFinite(args.referenceHeightPx) && args.referenceHeightPx > 0 ? args.referenceHeightPx : 0;
  const layoutH = Number.isFinite(args.layoutHeightPx) && args.layoutHeightPx > 0 ? args.layoutHeightPx : 0;
  if (!isViewportUnzoomed(args.zoomScale) || refH === 0 || layoutH === 0) {
    return Math.round(rawKb);
  }
  const diff = refH - layoutH;
  const layoutShrink = diff > KEYBOARD_LAYOUT_SHRINK_TOLERANCE_PX ? diff : 0;
  return Math.max(0, Math.round(rawKb - layoutShrink));
}

/** Snapshot of Zone A viewport dimensions, focus state, and native keyboard inset attributes. */
export interface ZoneAKeyboardInsetSample {
  readonly viewportWidth: number;
  readonly layoutHeight: number;
  readonly zoomScale?: number | null;
  readonly editableFocused: boolean;
  /** Current inline `--imp-inset-kb` value on `:root`. */
  readonly inlineInsetKb: string;
  /** Authoritative `data-imp-host-kb` attribute set by `RootViewController`, if present. */
  readonly hostKbAttr?: string | null;
  /** Authoritative `data-imp-host-height` attribute set by `RootViewController`, if present. */
  readonly hostHeightAttr?: string | null;
}

/** Stateful reconciler producing deduplicated `--imp-inset-kb` values across viewport transitions. */
export interface ZoneAKeyboardInsetTracker {
  /** Computes the next `--imp-inset-kb` CSS value, or `null` when `:root` needs no write. */
  step(sample: ZoneAKeyboardInsetSample): string | null;
}

/**
 * Tracks native iOS keyboard insets against layout-viewport shrink so `interactive-widget=resizes-content`
 * never double-shrinks `<imp-shell>` or `<imp-dialog>`. Uses `data-imp-host-kb` / `data-imp-host-height`
 * when stamped by `RootViewController`, and falls back to baseline layout height for older native hosts
 * receiving a Zone A OTA bundle.
 */
export function createZoneAKeyboardInsetTracker(): ZoneAKeyboardInsetTracker {
  let baseW = 0;
  let baseH = 0;
  let rawKb = 0;
  let prevLayoutH = 0;
  let wasLayoutShrunk = false;
  let lastWrittenKb: string | null = null;

  return Object.freeze({
    step(sample: ZoneAKeyboardInsetSample): string | null {
      const vw = Number.isFinite(sample.viewportWidth) && sample.viewportWidth > 0 ? sample.viewportWidth : 0;
      const lh = Number.isFinite(sample.layoutHeight) && sample.layoutHeight > 0 ? sample.layoutHeight : 0;
      const unzoomed = isViewportUnzoomed(sample.zoomScale);
      const curStyle = sample.inlineInsetKb.trim();
      const hostKbRaw = sample.hostKbAttr?.trim() ?? '';
      const hasHostKb = hostKbRaw !== '' && Number.isFinite(Number(hostKbRaw));
      const widthChanged = vw > 0 && Math.abs(vw - baseW) > KEYBOARD_LAYOUT_SHRINK_TOLERANCE_PX;

      let refH: number;
      if (hasHostKb) {
        rawKb = parseNonNegativePx(hostKbRaw);
        const hostH = parseNonNegativePx(sample.hostHeightAttr);
        if (unzoomed && vw > 0 && lh > 0 && (widthChanged || lh > baseH || (rawKb === 0 && !sample.editableFocused))) {
          baseW = vw;
          baseH = lh;
        }
        refH = hostH > 0 ? hostH : baseH;
      } else {
        const externalWrite = curStyle !== lastWrittenKb;
        if (externalWrite) {
          rawKb = parseNonNegativePx(curStyle);
        }
        if (unzoomed && vw > 0 && lh > 0) {
          // A legacy host writing `0px` while still shrunk matches our own clamped `0px`;
          // reset on width change (rotation) and decay `rawKb` as the layout viewport expands
          // so dismiss never resurrects padding.
          if (!externalWrite && wasLayoutShrunk) {
            if (widthChanged) {
              rawKb = parseNonNegativePx(curStyle);
            } else if (lh > prevLayoutH) {
              const remainingShrink = baseH - lh > KEYBOARD_LAYOUT_SHRINK_TOLERANCE_PX ? baseH - lh : 0;
              rawKb = Math.min(rawKb, remainingShrink);
            }
          }
          if (widthChanged || lh > baseH || (rawKb === 0 && !sample.editableFocused)) {
            baseW = vw;
            baseH = lh;
          }
        }
        refH = baseH;
      }

      const effective = computeEffectiveKeyboardInset({
        rawKeyboardPx: rawKb,
        referenceHeightPx: refH,
        layoutHeightPx: lh,
        zoomScale: sample.zoomScale ?? null,
      });
      wasLayoutShrunk = unzoomed && refH > 0 && lh > 0 && refH - lh > KEYBOARD_LAYOUT_SHRINK_TOLERANCE_PX;
      prevLayoutH = lh;
      const next = `${effective}px`;
      if (curStyle === next || (curStyle === '' && effective === 0)) {
        lastWrittenKb = curStyle === '' ? null : next;
        return null;
      }
      lastWrittenKb = next;
      return next;
    },
  });
}

/** Detect `window.webkit.messageHandlers.impZoneA` if running inside native WKWebView. */
export function detectWebKitZoneAHandler(): WebKitMessageHandlerLike | null {
  if (typeof globalThis.window === 'undefined') return null;
  const win = globalThis.window as unknown as {
    readonly webkit?: {
      readonly messageHandlers?: {
        readonly impZoneA?: WebKitMessageHandlerLike;
      };
    };
  };
  const handler = win.webkit?.messageHandlers?.impZoneA;
  return handler && typeof handler.postMessage === 'function' ? handler : null;
}

/** Detects `'android'` when Zone A runs on `https://appassets.androidplatform.net`, else `'web'`. */
function detectFallbackHostPlatform(
  win: { readonly location?: { readonly origin?: string } } | null | undefined =
    typeof globalThis.window !== 'undefined' ? globalThis.window : null,
): 'android' | 'web' {
  return isAndroidZoneAOrigin(win?.location?.origin) ? 'android' : 'web';
}

/** Detects the active Zone A host platform (`ios`, `android`, or `web`). */
export function detectZoneAHostPlatform(
  win: {
    readonly location?: { readonly origin?: string };
    readonly webkit?: { readonly messageHandlers?: { readonly impZoneA?: WebKitMessageHandlerLike } };
  } | null | undefined =
    typeof globalThis.window !== 'undefined'
      ? (globalThis.window as unknown as {
          readonly location?: { readonly origin?: string };
          readonly webkit?: { readonly messageHandlers?: { readonly impZoneA?: WebKitMessageHandlerLike } };
        })
      : null,
): ZoneAHostPlatform {
  const handler = win?.webkit?.messageHandlers?.impZoneA;
  if (handler && typeof handler.postMessage === 'function') return 'ios';
  return detectFallbackHostPlatform(win);
}

/** Create the active frozen `ZoneAHostBridge` (native WebKit when present, else fail-closed unavailable). */
export function createZoneAHostBridge(opts: {
  readonly handler?: WebKitMessageHandlerLike | null;
  readonly platform?: ZoneAHostPlatform;
  readonly eventTarget?: EventTarget | null;
  readonly nativeIntake?: ImpNativeIntakeBridge | null;
} = {}): ZoneAHostBridge {
  const handler = opts.handler === undefined ? detectWebKitZoneAHandler() : opts.handler;
  if (handler) {
    return createWebKitZoneABridge(handler, {
      ...(opts.eventTarget !== undefined ? { eventTarget: opts.eventTarget } : {}),
      ...(opts.nativeIntake !== undefined ? { nativeIntake: opts.nativeIntake } : {}),
    });
  }
  return createUnavailableZoneABridge({
    ...(opts.platform !== undefined ? { platform: opts.platform } : {}),
    ...(opts.eventTarget !== undefined ? { eventTarget: opts.eventTarget } : {}),
    ...(opts.nativeIntake !== undefined ? { nativeIntake: opts.nativeIntake } : {}),
  });
}

export interface PostWakeItemSummary {
  readonly storeId: string;
  readonly route: InstanceRoute;
  readonly title: string;
  readonly body: string;
  readonly id?: string;
}

export interface PostWakeStoresResult {
  readonly ok: boolean;
  readonly items: readonly PostWakeItemSummary[];
  readonly revokedStores: readonly string[];
  readonly authExpired: boolean;
  readonly headSeq?: number;
  readonly resyncRequired?: boolean;
}

/**
 * Post-wake hydration for zero-content `mode = "wake"` push envelopes (`specs/multi-user.md`):
 * on Direct-Store hosts (`storeApiPrefix` set, e.g. `/api/v1` or `/stores/<id>/api/v1`), fetches
 * bounded `GET <storeMount>/api/push/delta[?since=<sinceSeq>]` (when `sinceSeq` falls behind
 * `sse_max_gap` or trimmed `events_floor_seq`, `store_http` returns `resync_required: true,
 * events: []`, surfaced via `resyncRequired` + `headSeq` for the next wake); on legacy monolith
 * hosts, falls back to Option B `GET /api/{inbox,feed}?stores=all`. Detects confirmed `403`
 * `member_revoked` per shared `store_id` so the caller can trigger single-space cache/push wipe
 * without disturbing `Personal` or sibling pairings.
 */
export async function fetchPostWakeStoresAll(args: {
  readonly baseUrl: string;
  readonly accessToken?: string;
  readonly storeApiPrefix?: string | null;
  readonly sinceSeq?: number;
  readonly fetch?: typeof fetch;
}): Promise<PostWakeStoresResult> {
  const norm = normalizeServerUrl(args.baseUrl, { requireExplicitScheme: true });
  if (!norm.ok) {
    throw new ZoneABridgeError('invalid_url', norm.error);
  }
  const fetchFn = args.fetch ?? (typeof globalThis.fetch === 'function' ? globalThis.fetch.bind(globalThis) : null);
  if (!fetchFn) {
    return { ok: false, items: [], revokedStores: [], authExpired: false };
  }
  const headers: Record<string, string> = { Accept: 'application/json' };
  if (args.accessToken) {
    headers['Authorization'] = `Bearer ${args.accessToken}`;
  }
  const directPrefix = typeof args.storeApiPrefix === 'string' ? args.storeApiPrefix.trim() : '';
  const storeMount = proxiedStoreMountFromApiPrefix(directPrefix);
  const mountedStoreId = storeMount ? storeMount.slice('/stores/'.length) : undefined;
  const isDirectStore = directPrefix.length > 0;
  const sinceQuery =
    typeof args.sinceSeq === 'number' && Number.isSafeInteger(args.sinceSeq) && args.sinceSeq > 0
      ? `?since=${args.sinceSeq}`
      : '';
  const endpoints: ReadonlyArray<{ readonly path: string; readonly defaultView: string }> = isDirectStore
    ? [{ path: `${storeMount}/api/push/delta${sinceQuery}`, defaultView: 'needs_you' }]
    : [
        { path: '/api/inbox?stores=all', defaultView: 'needs_you' },
        { path: '/api/feed?stores=all', defaultView: 'chat' },
      ];

  const items: PostWakeItemSummary[] = [];
  const revokedSet = new Set<string>();
  let authExpired = false;
  let anyOk = false;
  let headSeq: number | undefined;
  let resyncRequired = false;

  const pushItem = (rawItem: unknown, defaultView: string, fallbackStoreId: string): void => {
    if (!rawItem || typeof rawItem !== 'object' || Array.isArray(rawItem)) return;
    const item = rawItem as Record<string, unknown>;
    const rawStore =
      typeof item['store_id'] === 'string'
        ? item['store_id']
        : typeof item['storeId'] === 'string'
          ? item['storeId']
          : fallbackStoreId;
    const storeId = rawStore.trim().toLowerCase() || fallbackStoreId;
    if (item['revoked'] === true && storeId !== 'default' && storeId !== 'personal') {
      revokedSet.add(storeId);
      return;
    }
    const view = typeof item['view'] === 'string' && item['view'].trim() ? item['view'].trim() : defaultView;
    const channel = typeof item['channel'] === 'string' && item['channel'].trim() ? item['channel'].trim() : undefined;
    const thread =
      typeof item['thread_id'] === 'string' && item['thread_id'].trim()
        ? item['thread_id'].trim()
        : typeof item['thread'] === 'string' && item['thread'].trim()
          ? item['thread'].trim()
          : undefined;
    const route = parseInstanceRoute({
      store: storeId,
      view,
      ...(channel !== undefined ? { channel } : {}),
      ...(thread !== undefined ? { thread } : {}),
    });
    if (!route) return;
    items.push(
      Object.freeze({
        storeId,
        route,
        title: typeof item['title'] === 'string' ? item['title'] : '',
        body: typeof item['body'] === 'string' ? item['body'] : typeof item['text'] === 'string' ? item['text'] : '',
        ...(typeof item['id'] === 'string' ? { id: item['id'] } : {}),
      }),
    );
  };

  for (const ep of endpoints) {
    let res: Response;
    try {
      res = await fetchFn(`${norm.value.baseUrl}${ep.path}`, {
        method: 'GET',
        headers,
        cache: 'no-store',
      });
    } catch {
      continue;
    }
    if (res.status === 401) {
      authExpired = true;
      continue;
    }
    const body: unknown = await res.json().catch(() => null);
    if (res.status === 403) {
      const rec = body && typeof body === 'object' && !Array.isArray(body) ? (body as Record<string, unknown>) : null;
      const explicitSid = rec && typeof rec['store_id'] === 'string' ? rec['store_id'].trim().toLowerCase() : '';
      const confirmedMountRevoke =
        !explicitSid &&
        mountedStoreId !== undefined &&
        rec !== null &&
        (rec['error'] === 'member_revoked' || rec['code'] === 'member_revoked' || rec['revoked'] === true);
      const sid = explicitSid || (confirmedMountRevoke ? mountedStoreId : '');
      if (sid && sid !== 'default' && sid !== 'personal') {
        revokedSet.add(sid);
      }
      continue;
    }
    if (!res.ok || !body || typeof body !== 'object' || Array.isArray(body)) {
      continue;
    }
    anyOk = true;
    const rec = body as Record<string, unknown>;
    if (Array.isArray(rec['revoked_stores'])) {
      for (const s of rec['revoked_stores']) {
        if (typeof s === 'string') {
          const clean = s.trim().toLowerCase();
          if (clean && clean !== 'default' && clean !== 'personal') revokedSet.add(clean);
        }
      }
    }
    const envStoreRaw =
      mountedStoreId ??
      (typeof rec['store_id'] === 'string' && rec['store_id'].trim() ? rec['store_id'].trim().toLowerCase() : 'default');
    const fallbackStoreId = envStoreRaw || 'default';
    if (isDirectStore) {
      const rawHead = rec['head_seq'];
      if (typeof rawHead === 'number' && Number.isSafeInteger(rawHead) && rawHead >= 0) {
        headSeq = rawHead;
      }
      if (rec['resync_required'] === true) {
        resyncRequired = true;
      }
      if (Array.isArray(rec['inbox'])) {
        for (const rawItem of rec['inbox']) pushItem(rawItem, 'needs_you', fallbackStoreId);
      }
      if (Array.isArray(rec['messages'])) {
        for (const rawItem of rec['messages']) pushItem(rawItem, 'chat', fallbackStoreId);
      }
      if (Array.isArray(rec['items'])) {
        for (const rawItem of rec['items']) pushItem(rawItem, ep.defaultView, fallbackStoreId);
      }
      if (items.length === 0 && Array.isArray(rec['events'])) {
        for (const rawEv of rec['events']) {
          if (!rawEv || typeof rawEv !== 'object' || Array.isArray(rawEv)) continue;
          const ev = rawEv as Record<string, unknown>;
          const payload =
            ev['payload'] && typeof ev['payload'] === 'object' && !Array.isArray(ev['payload'])
              ? (ev['payload'] as Record<string, unknown>)
              : {};
          const nodeBody =
            payload['body'] && typeof payload['body'] === 'object' && !Array.isArray(payload['body'])
              ? (payload['body'] as Record<string, unknown>)
              : payload;
          // Explicitly project only presentation/route fields from untrusted StoreEvent bodies;
          // never copy `revoked` or `store_id`/`storeId` (prevents spoofed shared-space wipe).
          const projected: Record<string, unknown> = {
            store_id: fallbackStoreId,
          };
          for (const field of ['view', 'channel', 'thread_id', 'thread', 'title', 'body', 'text'] as const) {
            if (typeof nodeBody[field] === 'string') {
              projected[field] = nodeBody[field];
            }
          }
          if (typeof nodeBody['id'] === 'string') {
            projected['id'] = nodeBody['id'];
          } else if (typeof ev['target'] === 'string' && ev['target']) {
            projected['id'] = ev['target'];
          }
          pushItem(projected, 'chat', fallbackStoreId);
        }
      }
      continue;
    }
    const list = Array.isArray(rec['items'])
      ? rec['items']
      : Array.isArray(rec['posts'])
        ? rec['posts']
        : [];
    for (const rawItem of list) {
      pushItem(rawItem, ep.defaultView, fallbackStoreId);
    }
  }

  return Object.freeze({
    ok: anyOk,
    items: Object.freeze(items),
    revokedStores: Object.freeze(Array.from(revokedSet)),
    authExpired,
    ...(headSeq !== undefined ? { headSeq } : {}),
    ...(resyncRequired ? { resyncRequired: true } : {}),
  });
}
