// Tier 2 device-only Zone A InstanceRegistry v1 (specs/mobile-native.md §3.5).
// Strictly excludes Tier 1 secrets and keys every entry by client UUIDv4 pairing_id.

import {DEFAULT_COLOR_SCHEME} from '@imp/theme';

import {
  type DiscoveryHandshake,
  isValidInstanceId,
  normalizeServerUrl,
} from './discovery.js';

export const REGISTRY_VERSION = 1 as const;
export const MAX_OFFLINE_SHELL_ASSETS = 512;
export const MAX_OFFLINE_SHELL_BYTES = 32 * 1024 * 1024;
export const MAX_ALIAS_LENGTH = 80;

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
  'private_key',
  'hpke_private_key',
  'proxy_headers',
  'auth_token',
  'imp_ui_session',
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
}

export interface PushRegistrationMeta {
  readonly enabled: boolean;
  readonly mode: PushMode | null;
  readonly relay_url: string | null;
  readonly route_id: string | null;
  readonly expires_at: number | null;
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

/**
 * Find an existing pairing with the exact `(origin, base_path, instance_id)` tuple.
 * A different server reporting the same `instance_id` never matches (anti-spoofing).
 */
export function findDuplicatePairing(
  registry: InstanceRegistry,
  baseUrl: string,
  instanceId: string,
): SavedInstance | null {
  const norm = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  const target = norm.ok ? norm.value.baseUrl : baseUrl;
  return registry.instances.find((i) => i.base_url === target && i.instance_id === instanceId) ?? null;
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
