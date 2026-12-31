// Tier 2 device-only Zone A InstanceRegistry v1 (specs/mobile-native.md).
// Strictly excludes Tier 1 secrets and keys every entry by client UUIDv4 pairing_id.

import {DEFAULT_COLOR_SCHEME} from '@imp/theme';

import {
  type DiscoveryHandshake,
  isValidBasePath,
  isValidInstanceId,
  normalizeServerUrl,
} from './discovery.js';

export const REGISTRY_VERSION = 1 as const;
export const MAX_OFFLINE_SHELL_ASSETS = 512;
export const MAX_OFFLINE_SHELL_BYTES = 32 * 1024 * 1024;
export const MAX_ALIAS_LENGTH = 80;
export const MAX_LINKED_WORKBENCHES = 64;
export const MAX_SAVED_SPACES = 64;
export const PRINCIPAL_HASH_RE = /^[0-9a-f]{32}$/;
const SPACE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const PRINCIPAL_RE = /^[A-Za-z0-9._:@+-]{1,128}$/;

const SHA_K = new Uint32Array(64);
const SHA_H = new Uint32Array(8);
const UTF8 = new TextEncoder();
const shaRotr = (x: number, n: number): number => (x >>> n) | (x << (32 - n));
for (let p = 2, n = 0, d = 0; n < 64; p += 1) {
  for (d = 2; d * d <= p && p % d !== 0; d += 1);
  if (d * d > p) {
    if (n < 8) SHA_H[n] = ((p ** 0.5 % 1) * 4294967296) >>> 0;
    SHA_K[n++] = ((Math.cbrt(p) % 1) * 4294967296) >>> 0;
  }
}

/** Compact FIPS 180-4 SHA-256 digest returning raw 32 bytes (zero WebCrypto dependency). */
export function sha256BytesSync(input: Uint8Array | string): Uint8Array {
  const data = typeof input === 'string' ? UTF8.encode(input) : input;
  const bits = data.length * 8;
  const pad = ((data.length + 72) >> 6) << 6;
  const buf = new Uint8Array(pad);
  const dv = new DataView(buf.buffer);
  const h = new Uint32Array(SHA_H);
  const w = new Uint32Array(64);
  buf.set(data);
  buf[data.length] = 128;
  dv.setUint32(pad - 8, Math.floor(bits / 4294967296));
  dv.setUint32(pad - 4, bits >>> 0);
  for (let o = 0; o < pad; o += 64) {
    for (let i = 0; i < 64; i += 1) {
      const x = w[i - 15]!;
      const y = w[i - 2]!;
      w[i] =
        i < 16
          ? dv.getUint32(o + i * 4)
          : (w[i - 16]! + (shaRotr(x, 7) ^ shaRotr(x, 18) ^ (x >>> 3)) + w[i - 7]! + (shaRotr(y, 17) ^ shaRotr(y, 19) ^ (y >>> 10))) >>>
            0;
    }
    let [a, b, c, d, e, f, g, z] = h as unknown as [number, number, number, number, number, number, number, number];
    for (let i = 0; i < 64; i += 1) {
      const t1 = (z + (shaRotr(e, 6) ^ shaRotr(e, 11) ^ shaRotr(e, 25)) + ((e & f) ^ (~e & g)) + SHA_K[i]! + w[i]!) >>> 0;
      z = g;
      g = f;
      f = e;
      e = (d + t1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (t1 + (((shaRotr(b, 2) ^ shaRotr(b, 13) ^ shaRotr(b, 22)) + ((b & d) ^ (c & (b ^ d)))) >>> 0)) >>> 0;
    }
    [a, b, c, d, e, f, g, z].forEach((v, j) => {
      h[j] = (h[j]! + v) >>> 0;
    });
  }
  const out = new Uint8Array(32);
  const outDv = new DataView(out.buffer);
  for (let i = 0; i < 8; i += 1) {
    outDv.setUint32(i * 4, h[i]!);
  }
  return out;
}

/** Synchronous SHA-256 hex digest matching `packages/workbench/ui/offline_cache.ts`. */
export function sha256HexSync(input: Uint8Array | string): string {
  const bytes = sha256BytesSync(input);
  let hex = '';
  for (let i = 0; i < bytes.length; i += 1) {
    hex += bytes[i]!.toString(16).padStart(2, '0');
  }
  return hex;
}

export function isPrincipalHash(value: string): boolean {
  return PRINCIPAL_HASH_RE.test(value);
}

/**
 * Canonical 32-hex `principalHash` matching `computePrincipalHash` in
 * `packages/workbench/ui/offline_cache.ts`, `PrincipalHash.compute` in Swift,
 * and `compute_client_principal_hash` in `clients/web/src/push/delta.rs`.
 */
export function computePrincipalHash(
  userName?: string | null,
  authRequired = true,
  verifiedPrincipal?: string | null,
): string {
  const vp = (verifiedPrincipal ?? '').trim().replace(/^@+/, '');
  if (vp) {
    const canonical = /^(?:human|agent|role|node):/i.test(vp) ? vp : `human:${vp}`;
    return sha256HexSync(canonical).slice(0, 32);
  }
  const c = (userName ?? '').trim().replace(/^human:/, '');
  return sha256HexSync(c ? `human:${c}` : authRequired ? 'human:owner' : 'anon').slice(0, 32);
}

/** Normalize a human/actor principal token (`human:<id>`), rejecting reserved `"store"`. */
export function normalizePrincipalHandle(raw: string | null | undefined): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim().replace(/^@+/, '');
  if (!trimmed || trimmed.toLowerCase() === 'store' || !PRINCIPAL_RE.test(trimmed)) return null;
  if (/^(?:human|agent|role|node):/i.test(trimmed)) {
    const colon = trimmed.indexOf(':');
    const kind = trimmed.slice(0, colon).toLowerCase();
    const body = trimmed.slice(colon + 1);
    return body ? `${kind}:${body}` : null;
  }
  return `human:${trimmed}`;
}

export const FORBIDDEN_PROTO_KEYS: ReadonlySet<string> = new Set([
  '__proto__',
  'constructor',
  'prototype',
]);

export const FORBIDDEN_TIER1_KEYS: ReadonlySet<string> = new Set([
  'access_token',
  'refresh_token',
  'accessToken',
  'refreshToken',
  'relay_token',
  'revoke_secret',
  'sender_tag',
  'live_activity_token',
  'push_token',
  'private_key',
  'hpke_private_key',
  'proxy_headers',
  'auth_token',
  'imp_ui_session',
  'imp_ui_device',
  '__Host-imp_ui_session',
  '__Host-imp_ui_device',
]);

export type PushMode = 'e2ee' | 'wake';
export type ThemePref = 'system' | 'light' | 'dark';

export type InstanceStatus =
  | 'Connected'
  | 'Online'
  | 'Offline'
  | 'Re-pair required'
  | 'Update needed'
  | 'Identity changed';

export interface OfflineShellState {
  readonly warmed_ui_version: string;
  readonly asset_manifest_hash: string;
  readonly schema_version: number;
  readonly warmed_at: number;
  readonly asset_count: number;
  readonly decoded_bytes: number;
  readonly needs_rewarm: boolean;
}

export interface CachedHandshake {
  readonly protocol_version: number;
  readonly min_protocol_version: number;
  readonly ui_version: string;
  readonly auth_modes: readonly string[];
  readonly capabilities: readonly string[];
  readonly role?: string | null;
  readonly store_api_prefix?: string | null;
}

export interface PushRegistrationMeta {
  readonly enabled: boolean;
  readonly mode: PushMode | null;
  readonly relay_url: string | null;
  readonly route_id: string | null;
  readonly expires_at: number | null;
}

export interface SavedSpaceMeta {
  readonly id: string;
  readonly display_name: string;
  readonly is_shared: boolean;
  readonly is_primary?: boolean;
  readonly store_uid?: string;
  readonly push_enabled?: boolean;
}

export interface LinkedWorkbenchEntry {
  readonly id: string;
  readonly label: string;
  readonly url: string;
  readonly paired_pairing_id?: string | null;
}

export interface SavedInstance {
  readonly pairing_id: string;
  readonly instance_id: string;
  readonly base_url: string;
  readonly display_name: string | null;
  readonly alias: string | null;
  readonly last_connected_at: number | null;
  readonly last_active_at: number | null;
  readonly handshake: CachedHandshake;
  readonly push: PushRegistrationMeta;
  readonly offline_shell: OfflineShellState | null;
  readonly queued_outbox_count: number;
  readonly unread_count: number;
  readonly principal?: string | null;
  readonly principal_hash?: string | null;
  readonly spaces?: readonly SavedSpaceMeta[];
  readonly linked_workbenches?: readonly LinkedWorkbenchEntry[];
}

export interface RegistryPrefs {
  readonly theme: ThemePref;
  readonly biometric_lock: boolean;
  readonly auto_open_last_instance: boolean;
}

export interface InstanceRegistry {
  readonly v: 1;
  readonly active_pairing_id: string | null;
  readonly instances: readonly SavedInstance[];
  readonly prefs: RegistryPrefs;
}

export interface ReconcileCredentialsResult {
  readonly registry: InstanceRegistry;
  readonly missingCredentialIds: readonly string[];
  readonly changed: boolean;
}

const UUID_V4_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;

export function isUuidV4(value: string): boolean {
  return UUID_V4_RE.test(value);
}

function randomUuidV4(): string {
  const cryptoObj = globalThis.crypto;
  if (cryptoObj && typeof cryptoObj.randomUUID === 'function') {
    return cryptoObj.randomUUID().toLowerCase();
  }
  if (!cryptoObj || typeof cryptoObj.getRandomValues !== 'function') {
    throw new Error('Cryptographically secure random generator is unavailable for pairing_id.');
  }
  const bytes = new Uint8Array(16);
  cryptoObj.getRandomValues(bytes);
  bytes[6] = (bytes[6]! & 0x0f) | 0x40;
  bytes[8] = (bytes[8]! & 0x3f) | 0x80;
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/** Mint a fresh lowercase client UUIDv4 `pairing_id` distinct from all existing entries. */
export function mintPairingId(existing?: ReadonlySet<string>): string {
  for (let attempt = 0; attempt < 16; attempt += 1) {
    const id = randomUuidV4();
    if (!existing || !existing.has(id)) return id;
  }
  throw new Error('Unable to mint a unique pairing_id.');
}

function assertCleanObject(value: unknown, path: string): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new Error(`Invalid InstanceRegistry: ${path} must be an object.`);
  }
  const proto = Object.getPrototypeOf(value);
  if (proto !== Object.prototype && proto !== null) {
    throw new Error(`Invalid InstanceRegistry: ${path} must be a plain object.`);
  }
  for (const key of Object.getOwnPropertyNames(value)) {
    if (FORBIDDEN_PROTO_KEYS.has(key)) {
      throw new Error(`Invalid InstanceRegistry: forbidden key "${key}" at ${path}.`);
    }
    if (FORBIDDEN_TIER1_KEYS.has(key)) {
      throw new Error(`Invalid InstanceRegistry: Tier 1 secret key "${key}" forbidden at ${path}.`);
    }
  }
  return value as Record<string, unknown>;
}

function readNonNegInt(value: unknown, path: string): number {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) {
    throw new Error(`Invalid InstanceRegistry: ${path} must be a non-negative integer.`);
  }
  return value;
}

function readNullableEpoch(value: unknown, path: string): number | null {
  if (value === null) return null;
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) {
    throw new Error(`Invalid InstanceRegistry: ${path} must be a non-negative epoch ms or null.`);
  }
  return Math.trunc(value);
}

function readNullableString(value: unknown, path: string): string | null {
  if (value === null) return null;
  if (typeof value !== 'string') {
    throw new Error(`Invalid InstanceRegistry: ${path} must be a string or null.`);
  }
  return value;
}

function readStringArray(value: unknown, path: string): readonly string[] {
  if (!Array.isArray(value) || !value.every((item) => typeof item === 'string')) {
    throw new Error(`Invalid InstanceRegistry: ${path} must be a string array.`);
  }
  return Object.freeze([...value]);
}

function parseOfflineShell(raw: unknown, path: string): OfflineShellState | null {
  if (raw === null) return null;
  const obj = assertCleanObject(raw, path);
  const warmedUiVersion = obj['warmed_ui_version'];
  const assetManifestHash = obj['asset_manifest_hash'];
  if (typeof warmedUiVersion !== 'string' || !warmedUiVersion.trim()) {
    throw new Error(`Invalid InstanceRegistry: ${path}.warmed_ui_version must be non-empty.`);
  }
  if (typeof assetManifestHash !== 'string' || !assetManifestHash.trim()) {
    throw new Error(`Invalid InstanceRegistry: ${path}.asset_manifest_hash must be non-empty.`);
  }
  const schemaVersion = readNonNegInt(obj['schema_version'], `${path}.schema_version`);
  const warmedAt = readNullableEpoch(obj['warmed_at'], `${path}.warmed_at`);
  if (warmedAt === null) {
    throw new Error(`Invalid InstanceRegistry: ${path}.warmed_at must be a number.`);
  }
  const assetCount = readNonNegInt(obj['asset_count'], `${path}.asset_count`);
  if (assetCount > MAX_OFFLINE_SHELL_ASSETS) {
    throw new Error(`Invalid InstanceRegistry: ${path}.asset_count exceeds ${MAX_OFFLINE_SHELL_ASSETS}.`);
  }
  const decodedBytes = readNonNegInt(obj['decoded_bytes'], `${path}.decoded_bytes`);
  if (decodedBytes > MAX_OFFLINE_SHELL_BYTES) {
    throw new Error(`Invalid InstanceRegistry: ${path}.decoded_bytes exceeds ${MAX_OFFLINE_SHELL_BYTES}.`);
  }
  if (typeof obj['needs_rewarm'] !== 'boolean') {
    throw new Error(`Invalid InstanceRegistry: ${path}.needs_rewarm must be a boolean.`);
  }
  return Object.freeze({
    warmed_ui_version: warmedUiVersion.trim(),
    asset_manifest_hash: assetManifestHash.trim(),
    schema_version: schemaVersion,
    warmed_at: warmedAt,
    asset_count: assetCount,
    decoded_bytes: decodedBytes,
    needs_rewarm: obj['needs_rewarm'],
  });
}

function parseSavedSpaces(raw: unknown, path: string): readonly SavedSpaceMeta[] {
  if (!Array.isArray(raw) || raw.length > MAX_SAVED_SPACES) {
    throw new Error(`Invalid InstanceRegistry: ${path} must be an array of at most ${MAX_SAVED_SPACES} spaces.`);
  }
  const seen = new Set<string>();
  const out: SavedSpaceMeta[] = [];
  for (let i = 0; i < raw.length; i += 1) {
    const obj = assertCleanObject(raw[i], `${path}[${i}]`);
    const idRaw = obj['id'];
    if (typeof idRaw !== 'string' || !SPACE_ID_RE.test(idRaw.trim().toLowerCase())) {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].id is invalid.`);
    }
    const id = idRaw.trim().toLowerCase();
    if (seen.has(id)) {
      throw new Error(`Invalid InstanceRegistry: duplicate space id "${id}" at ${path}.`);
    }
    seen.add(id);
    const displayRaw = obj['display_name'];
    if (typeof displayRaw !== 'string' || !displayRaw.trim()) {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].display_name must be non-empty.`);
    }
    if (typeof obj['is_shared'] !== 'boolean') {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].is_shared must be a boolean.`);
    }
    const isPrimary = obj['is_primary'];
    if (isPrimary !== undefined && typeof isPrimary !== 'boolean') {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].is_primary must be a boolean.`);
    }
    const storeUid = obj['store_uid'];
    if (storeUid !== undefined && (typeof storeUid !== 'string' || !storeUid.trim())) {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].store_uid must be a non-empty string.`);
    }
    const pushEnabled = obj['push_enabled'];
    if (pushEnabled !== undefined && typeof pushEnabled !== 'boolean') {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].push_enabled must be a boolean.`);
    }
    out.push(
      Object.freeze({
        id,
        display_name: displayRaw.trim().slice(0, MAX_ALIAS_LENGTH),
        is_shared: obj['is_shared'],
        ...(isPrimary !== undefined ? { is_primary: isPrimary } : {}),
        ...(typeof storeUid === 'string' ? { store_uid: storeUid.trim() } : {}),
        ...(pushEnabled !== undefined ? { push_enabled: pushEnabled } : {}),
      }),
    );
  }
  return Object.freeze(out);
}

function parseLinkedWorkbenches(raw: unknown, path: string): readonly LinkedWorkbenchEntry[] {
  if (!Array.isArray(raw) || raw.length > MAX_LINKED_WORKBENCHES) {
    throw new Error(
      `Invalid InstanceRegistry: ${path} must be an array of at most ${MAX_LINKED_WORKBENCHES} linked workbenches.`,
    );
  }
  const seen = new Set<string>();
  const out: LinkedWorkbenchEntry[] = [];
  for (let i = 0; i < raw.length; i += 1) {
    const obj = assertCleanObject(raw[i], `${path}[${i}]`);
    const idRaw = obj['id'];
    if (typeof idRaw !== 'string' || !SPACE_ID_RE.test(idRaw.trim().toLowerCase())) {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].id is invalid.`);
    }
    const id = idRaw.trim().toLowerCase();
    if (seen.has(id)) {
      throw new Error(`Invalid InstanceRegistry: duplicate linked workbench id "${id}" at ${path}.`);
    }
    seen.add(id);
    const labelRaw = obj['label'];
    if (typeof labelRaw !== 'string' || !labelRaw.trim()) {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].label must be non-empty.`);
    }
    const urlRaw = obj['url'];
    if (typeof urlRaw !== 'string') {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].url must be a string.`);
    }
    const norm = normalizeServerUrl(urlRaw, { requireExplicitScheme: true });
    if (!norm.ok) {
      throw new Error(`Invalid InstanceRegistry: ${path}[${i}].url invalid (${norm.error})`);
    }
    const pairedRaw = obj['paired_pairing_id'];
    let pairedPairingId: string | null | undefined;
    if (pairedRaw !== undefined) {
      if (pairedRaw === null) {
        pairedPairingId = null;
      } else if (typeof pairedRaw === 'string' && isUuidV4(pairedRaw)) {
        pairedPairingId = pairedRaw.toLowerCase();
      } else {
        throw new Error(`Invalid InstanceRegistry: ${path}[${i}].paired_pairing_id must be a UUIDv4 or null.`);
      }
    }
    out.push(
      Object.freeze({
        id,
        label: labelRaw.trim().slice(0, MAX_ALIAS_LENGTH),
        url: norm.value.baseUrl,
        ...(pairedPairingId !== undefined ? { paired_pairing_id: pairedPairingId } : {}),
      }),
    );
  }
  return Object.freeze(out);
}

function parseSavedInstance(raw: unknown, index: number): SavedInstance {
  const path = `instances[${index}]`;
  const obj = assertCleanObject(raw, path);
  const pairingId = obj['pairing_id'];
  if (typeof pairingId !== 'string' || !isUuidV4(pairingId)) {
    throw new Error(`Invalid InstanceRegistry: ${path}.pairing_id must be a UUIDv4.`);
  }
  const instanceId = obj['instance_id'];
  if (typeof instanceId !== 'string' || !isValidInstanceId(instanceId)) {
    throw new Error(`Invalid InstanceRegistry: ${path}.instance_id is invalid.`);
  }
  const baseUrlRaw = obj['base_url'];
  if (typeof baseUrlRaw !== 'string') {
    throw new Error(`Invalid InstanceRegistry: ${path}.base_url must be a string.`);
  }
  const normUrl = normalizeServerUrl(baseUrlRaw, { requireExplicitScheme: true });
  if (!normUrl.ok) {
    throw new Error(`Invalid InstanceRegistry: ${path}.base_url invalid (${normUrl.error})`);
  }

  const displayName = readNullableString(obj['display_name'], `${path}.display_name`);
  const alias = readNullableString(obj['alias'], `${path}.alias`);
  const hs = assertCleanObject(obj['handshake'], `${path}.handshake`);
  const uiVersion = hs['ui_version'];
  if (typeof uiVersion !== 'string' || !uiVersion.trim()) {
    throw new Error(`Invalid InstanceRegistry: ${path}.handshake.ui_version must be non-empty.`);
  }
  const push = assertCleanObject(obj['push'], `${path}.push`);
  if (typeof push['enabled'] !== 'boolean') {
    throw new Error(`Invalid InstanceRegistry: ${path}.push.enabled must be a boolean.`);
  }
  const pushMode = push['mode'];
  if (pushMode !== null && pushMode !== 'e2ee' && pushMode !== 'wake') {
    throw new Error(`Invalid InstanceRegistry: ${path}.push.mode must be 'e2ee', 'wake', or null.`);
  }

  const rawRole = hs['role'];
  let role: string | undefined;
  if (rawRole !== undefined && rawRole !== null) {
    if (typeof rawRole !== 'string' || !rawRole.trim()) {
      throw new Error(`Invalid InstanceRegistry: ${path}.handshake.role must be a non-empty string.`);
    }
    role = rawRole.trim();
  }
  const rawStorePrefix = hs['store_api_prefix'];
  let storeApiPrefix: string | undefined;
  if (rawStorePrefix !== undefined && rawStorePrefix !== null) {
    if (typeof rawStorePrefix !== 'string' || !rawStorePrefix.startsWith('/') || !isValidBasePath(rawStorePrefix)) {
      throw new Error(`Invalid InstanceRegistry: ${path}.handshake.store_api_prefix must be a valid path.`);
    }
    storeApiPrefix = rawStorePrefix;
  }

  let principal: string | null | undefined;
  if (obj['principal'] !== undefined) {
    if (obj['principal'] === null) {
      principal = null;
    } else if (typeof obj['principal'] === 'string') {
      const normalized = normalizePrincipalHandle(obj['principal']);
      if (!normalized) {
        throw new Error(`Invalid InstanceRegistry: ${path}.principal is invalid.`);
      }
      principal = normalized;
    } else {
      throw new Error(`Invalid InstanceRegistry: ${path}.principal must be a string or null.`);
    }
  }

  let principalHash: string | null | undefined;
  if (obj['principal_hash'] !== undefined) {
    if (obj['principal_hash'] === null) {
      principalHash = null;
    } else if (typeof obj['principal_hash'] === 'string' && isPrincipalHash(obj['principal_hash'])) {
      principalHash = obj['principal_hash'];
    } else {
      throw new Error(`Invalid InstanceRegistry: ${path}.principal_hash must be a 32-hex digest or null.`);
    }
  }
  if (typeof principal === 'string') {
    const expectedHash = computePrincipalHash(null, true, principal);
    if (typeof principalHash === 'string' && principalHash !== expectedHash) {
      throw new Error(`Invalid InstanceRegistry: ${path}.principal_hash does not match principal.`);
    }
    if (principalHash === undefined) {
      principalHash = expectedHash;
    }
  }

  const spaces = obj['spaces'] !== undefined ? parseSavedSpaces(obj['spaces'], `${path}.spaces`) : undefined;
  const linkedWorkbenches =
    obj['linked_workbenches'] !== undefined
      ? parseLinkedWorkbenches(obj['linked_workbenches'], `${path}.linked_workbenches`)
      : undefined;

  return Object.freeze({
    pairing_id: pairingId.toLowerCase(),
    instance_id: instanceId,
    base_url: normUrl.value.baseUrl,
    display_name: displayName === null ? null : displayName.trim() || null,
    alias: alias === null ? null : alias.trim().slice(0, MAX_ALIAS_LENGTH) || null,
    last_connected_at: readNullableEpoch(obj['last_connected_at'], `${path}.last_connected_at`),
    last_active_at: readNullableEpoch(obj['last_active_at'], `${path}.last_active_at`),
    handshake: Object.freeze({
      protocol_version: readNonNegInt(hs['protocol_version'], `${path}.handshake.protocol_version`),
      min_protocol_version: readNonNegInt(hs['min_protocol_version'], `${path}.handshake.min_protocol_version`),
      ui_version: uiVersion.trim(),
      auth_modes: readStringArray(hs['auth_modes'], `${path}.handshake.auth_modes`),
      capabilities: readStringArray(hs['capabilities'], `${path}.handshake.capabilities`),
      ...(role !== undefined ? { role } : {}),
      ...(storeApiPrefix !== undefined ? { store_api_prefix: storeApiPrefix } : {}),
    }),
    push: Object.freeze({
      enabled: push['enabled'],
      mode: pushMode,
      relay_url: readNullableString(push['relay_url'], `${path}.push.relay_url`),
      route_id: readNullableString(push['route_id'], `${path}.push.route_id`),
      expires_at: readNullableEpoch(push['expires_at'], `${path}.push.expires_at`),
    }),
    offline_shell: parseOfflineShell(obj['offline_shell'], `${path}.offline_shell`),
    queued_outbox_count: readNonNegInt(obj['queued_outbox_count'], `${path}.queued_outbox_count`),
    unread_count: readNonNegInt(obj['unread_count'], `${path}.unread_count`),
    ...(principal !== undefined ? { principal } : {}),
    ...(principalHash !== undefined ? { principal_hash: principalHash } : {}),
    ...(spaces !== undefined ? { spaces } : {}),
    ...(linkedWorkbenches !== undefined ? { linked_workbenches: linkedWorkbenches } : {}),
  });
}

export function createDefaultPrefs(): RegistryPrefs {
  return Object.freeze({
    theme: DEFAULT_COLOR_SCHEME,
    biometric_lock: false,
    auto_open_last_instance: true,
  });
}

export function createEmptyPushMeta(): PushRegistrationMeta {
  return Object.freeze({
    enabled: false,
    mode: null,
    relay_url: null,
    route_id: null,
    expires_at: null,
  });
}

export function createEmptyRegistry(): InstanceRegistry {
  return Object.freeze({
    v: REGISTRY_VERSION,
    active_pairing_id: null,
    instances: Object.freeze([]),
    prefs: createDefaultPrefs(),
  });
}

/** Strictly validate and deep-freeze a v1 `InstanceRegistry`. */
export function parseInstanceRegistry(raw: unknown): InstanceRegistry {
  const obj = assertCleanObject(raw, 'registry');
  if (obj['v'] !== REGISTRY_VERSION) {
    throw new Error(`Invalid InstanceRegistry: unsupported version ${String(obj['v'])} (expected 1).`);
  }
  const activeRaw = obj['active_pairing_id'];
  if (activeRaw !== null && (typeof activeRaw !== 'string' || !isUuidV4(activeRaw))) {
    throw new Error('Invalid InstanceRegistry: active_pairing_id must be a UUIDv4 or null.');
  }
  if (!Array.isArray(obj['instances'])) {
    throw new Error('Invalid InstanceRegistry: instances must be an array.');
  }
  const seen = new Set<string>();
  const instances: SavedInstance[] = [];
  for (let i = 0; i < obj['instances'].length; i += 1) {
    const inst = parseSavedInstance(obj['instances'][i], i);
    if (seen.has(inst.pairing_id)) {
      throw new Error(`Invalid InstanceRegistry: duplicate pairing_id "${inst.pairing_id}".`);
    }
    seen.add(inst.pairing_id);
    instances.push(inst);
  }
  const prefsRaw = assertCleanObject(obj['prefs'], 'prefs');
  const theme = prefsRaw['theme'];
  if (theme !== 'system' && theme !== 'light' && theme !== 'dark') {
    throw new Error("Invalid InstanceRegistry: prefs.theme must be 'system', 'light', or 'dark'.");
  }
  if (typeof prefsRaw['biometric_lock'] !== 'boolean') {
    throw new Error('Invalid InstanceRegistry: prefs.biometric_lock must be a boolean.');
  }
  if (typeof prefsRaw['auto_open_last_instance'] !== 'boolean') {
    throw new Error('Invalid InstanceRegistry: prefs.auto_open_last_instance must be a boolean.');
  }
  const activeNorm = activeRaw === null ? null : activeRaw.toLowerCase();
  return Object.freeze({
    v: REGISTRY_VERSION,
    active_pairing_id: activeNorm !== null && seen.has(activeNorm) ? activeNorm : null,
    instances: Object.freeze(instances),
    prefs: Object.freeze({
      theme,
      biometric_lock: prefsRaw['biometric_lock'],
      auto_open_last_instance: prefsRaw['auto_open_last_instance'],
    }),
  });
}

/**
 * Reconcile Tier 2 entries against present Tier 1 Keychain `pairing_id`s (§3.5).
 * Any entry missing Tier 1 credentials clears `offline_shell = null` and
 * `queued_outbox_count = 0` so Zone A marks it `Re-pair required`.
 */
export function reconcileRegistryCredentials(
  registry: InstanceRegistry,
  credentialPairingIds: Iterable<string>,
): ReconcileCredentialsResult {
  const present = new Set<string>();
  for (const id of credentialPairingIds) {
    if (typeof id === 'string' && id.trim()) present.add(id.toLowerCase());
  }
  const missing: string[] = [];
  let changed = false;
  const nextInstances = registry.instances.map((inst) => {
    if (present.has(inst.pairing_id.toLowerCase())) return inst;
    missing.push(inst.pairing_id);
    if (inst.offline_shell !== null || inst.queued_outbox_count !== 0) {
      changed = true;
      return Object.freeze({
        ...inst,
        offline_shell: null,
        queued_outbox_count: 0,
      });
    }
    return inst;
  });
  return Object.freeze({
    registry: changed
      ? Object.freeze({ ...registry, instances: Object.freeze(nextInstances) })
      : registry,
    missingCredentialIds: Object.freeze(missing),
    changed,
  });
}

export function toCachedHandshake(h: DiscoveryHandshake): CachedHandshake {
  return Object.freeze({
    protocol_version: h.protocol_version,
    min_protocol_version: h.min_protocol_version,
    ui_version: h.ui_version,
    auth_modes: Object.freeze([...h.auth_modes]),
    capabilities: Object.freeze([...h.capabilities]),
    ...(typeof h.role === 'string' && h.role.trim() ? { role: h.role.trim() } : {}),
    ...(typeof h.store_api_prefix === 'string' && h.store_api_prefix.trim()
      ? { store_api_prefix: h.store_api_prefix.trim() }
      : {}),
  });
}

export function effectiveDisplayName(inst: SavedInstance): string {
  const alias = inst.alias?.trim();
  if (alias) return alias;
  const display = inst.display_name?.trim();
  if (display) return display;
  try {
    return new URL(inst.base_url).host;
  } catch {
    return inst.base_url;
  }
}

export function activeInstance(registry: InstanceRegistry): SavedInstance | null {
  if (!registry.active_pairing_id) return null;
  return registry.instances.find((i) => i.pairing_id === registry.active_pairing_id) ?? null;
}

export function activeInstanceId(registry: InstanceRegistry): string | null {
  return activeInstance(registry)?.instance_id ?? null;
}

/** Resolve the canonical 32-hex `principal_hash` for a saved instance if bound to an account. */
export function resolvedPrincipalHash(inst: SavedInstance): string | null {
  if (typeof inst.principal_hash === 'string' && isPrincipalHash(inst.principal_hash)) {
    return inst.principal_hash;
  }
  if (typeof inst.principal === 'string' && inst.principal.trim()) {
    return computePrincipalHash(null, true, inst.principal);
  }
  return null;
}

/**
 * Find an existing pairing with the exact `(origin, base_path, instance_id)` tuple.
 * When `principal` is supplied, matches ONLY the same verified `PrincipalHash` so two
 * distinct accounts (`human:alice` vs `human:bob`) on the same host receive disjoint
 * `pairing_id`s with zero credential/session collisions (`specs/multi-user.md`).
 */
export function findDuplicatePairing(
  registry: InstanceRegistry,
  baseUrl: string,
  instanceId: string,
  principal?: string | null,
): SavedInstance | null {
  const norm = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  const target = norm.ok ? norm.value.baseUrl : baseUrl;
  if (principal !== undefined && principal !== null && principal.trim()) {
    const targetHash = computePrincipalHash(null, true, principal);
    return (
      registry.instances.find(
        (i) => i.base_url === target && i.instance_id === instanceId && resolvedPrincipalHash(i) === targetHash,
      ) ?? null
    );
  }
  return registry.instances.find((i) => i.base_url === target && i.instance_id === instanceId) ?? null;
}

/** Find a saved instance matching `(base_url, instance_id, principal_hash)`. */
export function findPairingByAccount(
  registry: InstanceRegistry,
  baseUrl: string,
  instanceId: string,
  principal: string,
): SavedInstance | null {
  const norm = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  const target = norm.ok ? norm.value.baseUrl : baseUrl;
  const targetHash = computePrincipalHash(null, true, principal);
  return (
    registry.instances.find(
      (i) => i.base_url === target && i.instance_id === instanceId && resolvedPrincipalHash(i) === targetHash,
    ) ?? null
  );
}

export interface ZoneBSpaceInput {
  readonly id: string;
  readonly displayName?: string;
  readonly display_name?: string;
  readonly isShared?: boolean;
  readonly is_shared?: boolean;
  readonly isPrimary?: boolean;
  readonly is_primary?: boolean;
  readonly storeUid?: string;
  readonly store_uid?: string;
  readonly pushEnabled?: boolean;
  readonly push_enabled?: boolean;
}

export interface ZoneBLinkedWorkbenchInput {
  readonly id: string;
  readonly label: string;
  readonly url: string;
}

/** Align Zone A `SavedInstance` metadata with Zone B spaces & Linked Workbenches (`specs/multi-user.md`). */
export function alignInstanceWithZoneB(
  registry: InstanceRegistry,
  pairingId: string,
  opts: {
    readonly spaces?: readonly ZoneBSpaceInput[];
    readonly linkedWorkbenches?: readonly ZoneBLinkedWorkbenchInput[];
  },
): InstanceRegistry {
  const key = pairingId.toLowerCase();
  const inst = registry.instances.find((i) => i.pairing_id === key);
  if (!inst) return registry;

  const patch: {
    spaces?: readonly SavedSpaceMeta[];
    linked_workbenches?: readonly LinkedWorkbenchEntry[];
  } = {};

  if (opts.spaces !== undefined) {
    const mapped: SavedSpaceMeta[] = [];
    const seen = new Set<string>();
    for (const sp of opts.spaces) {
      const id = sp.id.trim().toLowerCase();
      if (!SPACE_ID_RE.test(id) || seen.has(id)) continue;
      seen.add(id);
      const disp = (sp.display_name ?? sp.displayName ?? id).trim().slice(0, MAX_ALIAS_LENGTH) || id;
      const isShared = sp.is_shared ?? sp.isShared ?? (id !== 'default' && id !== 'personal');
      const isPrimary = sp.is_primary ?? sp.isPrimary;
      const storeUid = (sp.store_uid ?? sp.storeUid)?.trim();
      const pushEnabled = sp.push_enabled ?? sp.pushEnabled;
      mapped.push(
        Object.freeze({
          id,
          display_name: disp,
          is_shared: Boolean(isShared),
          ...(isPrimary !== undefined ? { is_primary: isPrimary } : {}),
          ...(storeUid ? { store_uid: storeUid } : {}),
          ...(pushEnabled !== undefined ? { push_enabled: pushEnabled } : {}),
        }),
      );
      if (mapped.length >= MAX_SAVED_SPACES) break;
    }
    patch.spaces = Object.freeze(mapped);
  }

  if (opts.linkedWorkbenches !== undefined) {
    const mapped: LinkedWorkbenchEntry[] = [];
    const seen = new Set<string>();
    for (const wb of opts.linkedWorkbenches) {
      const id = wb.id.trim().toLowerCase();
      if (!SPACE_ID_RE.test(id) || seen.has(id)) continue;
      const norm = normalizeServerUrl(wb.url, { requireExplicitScheme: true });
      if (!norm.ok) continue;
      seen.add(id);
      const matched = registry.instances.find((i) => i.base_url === norm.value.baseUrl);
      mapped.push(
        Object.freeze({
          id,
          label: wb.label.trim().slice(0, MAX_ALIAS_LENGTH) || norm.value.host,
          url: norm.value.baseUrl,
          paired_pairing_id: matched ? matched.pairing_id : null,
        }),
      );
      if (mapped.length >= MAX_LINKED_WORKBENCHES) break;
    }
    patch.linked_workbenches = Object.freeze(mapped);
  }

  return updateInstance(registry, key, patch);
}

/** Refresh `paired_pairing_id` cross-links across all instances' `linked_workbenches`. */
export function reconcileLinkedWorkbenches(registry: InstanceRegistry): InstanceRegistry {
  let changed = false;
  const nextInstances = registry.instances.map((inst) => {
    if (!inst.linked_workbenches || inst.linked_workbenches.length === 0) return inst;
    let instChanged = false;
    const nextLinks = inst.linked_workbenches.map((wb) => {
      const matched =
        registry.instances.find(
          (candidate) =>
            candidate.base_url === wb.url &&
            resolvedPrincipalHash(candidate) !== null &&
            resolvedPrincipalHash(candidate) === resolvedPrincipalHash(inst),
        ) ?? registry.instances.find((candidate) => candidate.base_url === wb.url);
      const expectedId = matched ? matched.pairing_id : null;
      if ((wb.paired_pairing_id ?? null) === expectedId) return wb;
      instChanged = true;
      return Object.freeze({ ...wb, paired_pairing_id: expectedId });
    });
    if (!instChanged) return inst;
    changed = true;
    return Object.freeze({ ...inst, linked_workbenches: Object.freeze(nextLinks) });
  });
  return changed
    ? Object.freeze({ ...registry, instances: Object.freeze(nextInstances) })
    : registry;
}

/**
 * Purge ONLY a revoked shared `storeId` from one `pairing_id`'s cached `spaces` metadata.
 * Refuses to strip `personal` / `default` and leaves all sibling spaces and sibling
 * `pairing_id`s completely intact (`specs/multi-user.md`).
 */
export function purgeRevokedSpaceFromInstance(
  registry: InstanceRegistry,
  pairingId: string,
  storeIdRaw: string,
): InstanceRegistry {
  const key = pairingId.toLowerCase();
  const storeId = storeIdRaw.trim().toLowerCase();
  if (!storeId || storeId === 'default' || storeId === 'personal') {
    return registry;
  }
  const inst = registry.instances.find((i) => i.pairing_id === key);
  if (!inst || !inst.spaces) return registry;
  const filtered = inst.spaces.filter((sp) => sp.id !== storeId || sp.is_primary === true || !sp.is_shared);
  if (filtered.length === inst.spaces.length) return registry;
  return updateInstance(registry, key, { spaces: Object.freeze(filtered) });
}

export function upsertInstance(
  registry: InstanceRegistry,
  instance: SavedInstance,
  opts: { readonly makeActive?: boolean } = {},
): InstanceRegistry {
  const validated = parseSavedInstance(instance, 0);
  const idx = registry.instances.findIndex((i) => i.pairing_id === validated.pairing_id);
  const next = [...registry.instances];
  if (idx === -1) next.push(validated);
  else next[idx] = validated;
  return Object.freeze({
    ...registry,
    active_pairing_id: opts.makeActive ? validated.pairing_id : registry.active_pairing_id,
    instances: Object.freeze(next),
  });
}

export function updateInstance(
  registry: InstanceRegistry,
  pairingId: string,
  patch: Partial<Omit<SavedInstance, 'pairing_id'>>,
  opts: { readonly makeActive?: boolean } = {},
): InstanceRegistry {
  const key = pairingId.toLowerCase();
  const idx = registry.instances.findIndex((i) => i.pairing_id === key);
  if (idx === -1) return registry;
  const merged = parseSavedInstance({ ...registry.instances[idx]!, ...patch, pairing_id: key }, idx);
  const next = [...registry.instances];
  next[idx] = merged;
  return Object.freeze({
    ...registry,
    active_pairing_id: opts.makeActive ? key : registry.active_pairing_id,
    instances: Object.freeze(next),
  });
}

export function renameInstanceAlias(
  registry: InstanceRegistry,
  pairingId: string,
  alias: string | null,
): InstanceRegistry {
  const cleaned = alias === null ? null : alias.trim().slice(0, MAX_ALIAS_LENGTH) || null;
  return updateInstance(registry, pairingId, { alias: cleaned });
}

export function supportedPushModes(inst: SavedInstance): readonly PushMode[] {
  const modes: PushMode[] = [];
  if (inst.handshake.capabilities.includes('push.relay_e2ee_v1')) modes.push('e2ee');
  if (inst.handshake.capabilities.includes('push.relay_wake_v1')) modes.push('wake');
  return Object.freeze(modes);
}

export function setInstancePushMode(
  registry: InstanceRegistry,
  pairingId: string,
  mode: PushMode | 'off',
): InstanceRegistry {
  const inst = registry.instances.find((i) => i.pairing_id === pairingId.toLowerCase());
  if (!inst) return registry;
  if (mode !== 'off' && !supportedPushModes(inst).includes(mode)) {
    throw new Error(`Push mode "${mode}" is not supported by server capabilities.`);
  }
  return updateInstance(registry, pairingId, {
    push: Object.freeze({
      ...inst.push,
      enabled: mode !== 'off',
      mode: mode === 'off' ? null : mode,
    }),
  });
}

/** Clear `offline_shell` while preserving `queued_outbox_count` (offline boot fallback, §3.3). */
export function clearOfflineShell(registry: InstanceRegistry, pairingId: string): InstanceRegistry {
  const inst = registry.instances.find((i) => i.pairing_id === pairingId.toLowerCase());
  if (!inst || inst.offline_shell === null) return registry;
  return updateInstance(registry, pairingId, { offline_shell: null });
}

/** Remove a `SavedInstance` by `pairing_id`, clearing `active_pairing_id` if it matched. */
export function removeInstance(registry: InstanceRegistry, pairingId: string): InstanceRegistry {
  const key = pairingId.toLowerCase();
  const next = registry.instances.filter((i) => i.pairing_id !== key);
  const nextActive = registry.active_pairing_id === key ? null : registry.active_pairing_id;
  if (next.length === registry.instances.length && nextActive === registry.active_pairing_id) {
    return registry;
  }
  return Object.freeze({
    ...registry,
    active_pairing_id: nextActive,
    instances: Object.freeze(next),
  });
}

export function updatePrefs(
  registry: InstanceRegistry,
  patch: Partial<RegistryPrefs>,
): InstanceRegistry {
  return parseInstanceRegistry({
    ...registry,
    prefs: { ...registry.prefs, ...patch },
  });
}
