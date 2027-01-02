// Test-only in-memory `impZoneA` host fake for Zone A unit tests.
// Production Zone A fails closed via `createUnavailableZoneABridge` when no
// native `window.webkit.messageHandlers.impZoneA` bridge is present.

import {
  APP_VERSION,
  probeServerHttp,
  proxiedStoreMountFromApiPrefix,
  type ServerProbeResult,
} from '../src/discovery.ts';
import {
  type AuthOpenSsoArgs,
  type AuthOpenSsoResult,
  createWebKitZoneABridge,
  type ImpNativeIntakeBridge,
  type InstanceOpenArgs,
  type InstanceOpenResult,
  type PairExchangeArgs,
  type PairExchangeResult,
  type ReportIssueArgs,
  type StorageLike,
  ZONE_A_REGISTRY_STORAGE_KEY,
  ZoneABridgeError,
  type ZoneAHostBridge,
  type ZoneAHostPlatform,
  type ZoneAOp,
  type ZoneAOpMap,
  type ZoneARequestEnvelope,
} from '../src/host_bridge.ts';
import {
  classifyPairHttpError,
  describePairError,
  type PairErrorCode,
} from '../src/pairing.ts';
import {
  clearOfflineShell,
  computePrincipalHash,
  createEmptyRegistry,
  type InstanceRegistry,
  isUuidV4,
  parseInstanceRegistry,
  removeInstance,
  setInstancePushMode as applyInstancePushMode,
} from '../src/registry.ts';
import type {UiBundleCheckResult, UiBundleStatus} from '../src/ui_bundle.ts';

const REVOKE_TIMEOUT_MS = 2_000;
const TLS_ERR_RE = /(?:^|[^a-z0-9])(?:tls|ssl|cert|certificate|ats|sec_error|err_cert)(?:$|[^a-z0-9])/i;

function asRecord(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new ZoneABridgeError('invalid_response', `${label} expected a JSON object.`);
  }
  return value as Record<string, unknown>;
}

/** Configuration and per-op hooks for the test-only `createFakeZoneABridge`. */
export interface FakeZoneABridgeOptions {
  readonly storage?: StorageLike | null;
  readonly initialRegistry?: InstanceRegistry;
  readonly initialCredentialPairingIds?: readonly string[];
  readonly fetch?: typeof fetch;
  readonly eventTarget?: EventTarget | null;
  readonly platform?: ZoneAHostPlatform;
  readonly nativeIntake?: ImpNativeIntakeBridge | null;
  readonly onProbe?: (args: { readonly baseUrl: string; readonly timeoutMs?: number }) => Promise<ServerProbeResult>;
  readonly onScanQr?: () => Promise<string | null>;
  readonly onExchange?: (args: PairExchangeArgs) => Promise<PairExchangeResult>;
  readonly onOpenInstance?: (
    args: InstanceOpenArgs,
    ctx: { readonly registry: InstanceRegistry; readonly hasCredential: boolean },
  ) => Promise<InstanceOpenResult>;
  readonly onRevoke?: (args: {
    readonly pairingId: string;
    readonly baseUrl: string;
    readonly deviceId: string | null;
  }) => Promise<boolean>;
  readonly onWipePartition?: (args: {
    readonly pairingId: string;
    readonly instanceId: string;
  }) => Promise<void> | void;
  readonly onOpenSso?: (args: AuthOpenSsoArgs) => Promise<boolean | AuthOpenSsoResult>;
  readonly onOpenExternal?: (url: string) => Promise<boolean>;
  readonly onReportIssue?: (args: ReportIssueArgs) => Promise<boolean>;
  readonly onBiometricUnlock?: (reason: string) => Promise<boolean>;
  readonly onUiBundleStatus?: () => Promise<UiBundleStatus>;
  readonly onUiBundleCheck?: () => Promise<UiBundleCheckResult>;
  readonly onUiBundleApply?: () => Promise<UiBundleStatus>;
  readonly onUiBundleSetPinned?: (pinned: boolean) => Promise<UiBundleStatus>;
  readonly onUiBundleReset?: () => Promise<UiBundleStatus>;
  readonly onSetFullscreen?: (fullscreen: boolean) => void;
}

function purgeScopedInstanceKeys(storage: StorageLike | null, instanceId: string): void {
  if (!storage || typeof storage.length !== 'number' || typeof storage.key !== 'function') return;
  const prefixes = [`imp.wb.v2:${instanceId}:`, `imp-ui-v2:lock:${instanceId}:`];
  const exact = `imp:theme:${instanceId}`;
  const toRemove: string[] = [];
  for (let i = 0; i < storage.length; i += 1) {
    const k = storage.key(i);
    if (!k) continue;
    if (k === exact || prefixes.some((p) => k.startsWith(p))) toRemove.push(k);
  }
  for (const k of toRemove) storage.removeItem(k);
}

interface EphemeralCredentialSlot {
  readonly deviceId: string | null;
  readonly accessToken: string | null;
  readonly principal?: string | null;
  readonly principalHash?: string | null;
}

/**
 * Test-only in-memory `impZoneA` host bridge backed by `createWebKitZoneABridge`
 * so unit tests still exercise the real envelope validator, Tier-1 leak guard,
 * and response parser. Never imported by production Zone A code.
 */
export function createFakeZoneABridge(opts: FakeZoneABridgeOptions = {}): ZoneAHostBridge {
  const storage = opts.storage ?? null;
  const fetchFn = opts.fetch ?? (typeof globalThis.fetch === 'function' ? globalThis.fetch.bind(globalThis) : null);
  const platform: ZoneAHostPlatform = opts.platform ?? 'ios';
  const probedStoreMounts = new Map<string, string>();
  const recordProbedStoreMount = (baseUrl: string, mount: string): void => {
    probedStoreMounts.delete(baseUrl);
    if (!mount) return;
    probedStoreMounts.set(baseUrl, mount);
    while (probedStoreMounts.size > 16) {
      const oldest = probedStoreMounts.keys().next().value;
      if (oldest === undefined) break;
      probedStoreMounts.delete(oldest);
    }
  };

  let memoryRegistry: InstanceRegistry = opts.initialRegistry
    ? parseInstanceRegistry(opts.initialRegistry)
    : createEmptyRegistry();
  let loadedFromStorage = false;

  // Private closure-only Tier 1 slot map: never serialized to DOM storage.
  const credentials = new Map<string, EphemeralCredentialSlot>();
  for (const id of opts.initialCredentialPairingIds ?? []) {
    if (isUuidV4(id)) credentials.set(id.toLowerCase(), { deviceId: null, accessToken: null });
  }

  function readRegistry(): InstanceRegistry {
    if (!loadedFromStorage && !opts.initialRegistry && storage) {
      loadedFromStorage = true;
      const raw = storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY);
      if (raw) {
        const parsed: unknown = JSON.parse(raw);
        memoryRegistry = parseInstanceRegistry(parsed);
      }
    }
    return memoryRegistry;
  }

  function writeRegistry(next: InstanceRegistry): void {
    const validated = parseInstanceRegistry(next);
    memoryRegistry = validated;
    loadedFromStorage = true;
    if (storage) {
      storage.setItem(ZONE_A_REGISTRY_STORAGE_KEY, JSON.stringify(validated));
    }
  }

  let pinnedBundle = false;

  async function dispatch<K extends ZoneAOp>(envelope: ZoneARequestEnvelope<K>): Promise<unknown> {
    switch (envelope.op) {
      case 'registry.load':
        return {
          registry: readRegistry(),
          credentialPairingIds: Array.from(credentials.keys()),
        };
      case 'registry.save': {
        const { registry } = envelope.args as ZoneAOpMap['registry.save']['args'];
        writeRegistry(registry);
        return { ok: true };
      }
      case 'server.probe': {
        const args = envelope.args as ZoneAOpMap['server.probe']['args'];
        const result = opts.onProbe
          ? await opts.onProbe(args)
          : fetchFn
            ? await probeServerHttp(args.baseUrl, {
                ...(args.timeoutMs !== undefined ? { timeoutMs: args.timeoutMs } : {}),
                fetch: fetchFn,
              })
            : ({ status: 'unreachable', baseUrl: args.baseUrl, error: 'Network fetch is unavailable.' } as const);
        if (result.status === 'ok') {
          recordProbedStoreMount(
            result.baseUrl,
            proxiedStoreMountFromApiPrefix(result.handshake.store_api_prefix),
          );
        }
        return result;
      }
      case 'pair.scanQr':
        return { uri: opts.onScanQr ? await opts.onScanQr() : null };
      case 'pair.exchange': {
        const args = envelope.args as PairExchangeArgs;
        if (opts.onExchange) {
          const out = await opts.onExchange(args);
          if (out.instanceId !== args.expectedInstanceId) {
            throw new ZoneABridgeError('identity_mismatch', describePairError('identity_mismatch'));
          }
          credentials.set(args.pairingId.toLowerCase(), {
            deviceId: out.deviceId,
            accessToken: null,
            principal: out.principal,
            principalHash: out.principal ? computePrincipalHash(null, true, out.principal) : null,
          });
          return out;
        }
        if (!fetchFn) {
          throw new ZoneABridgeError('network_error', describePairError('network_error'));
        }
        let res: Response;
        const reqBody = JSON.stringify({
          code: args.code,
          device_label: args.deviceLabel,
          platform,
          app_version: APP_VERSION,
        });
        const savedInst = readRegistry().instances.find(
          (i) => i.pairing_id === args.pairingId.toLowerCase() && i.base_url === args.baseUrl,
        );
        const storeMount =
          proxiedStoreMountFromApiPrefix(savedInst?.handshake.store_api_prefix) ||
          probedStoreMounts.get(args.baseUrl) ||
          '';
        try {
          res = await fetchFn(`${args.baseUrl}${storeMount}/api/auth/pair/exchange`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
            cache: 'no-store',
            body: reqBody,
          });
          if (res.status === 404) {
            res = await fetchFn(`${args.baseUrl}${storeMount}/api/v1/auth/pair/exchange`, {
              method: 'POST',
              headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
              cache: 'no-store',
              body: reqBody,
            });
          }
        } catch (err) {
          const baseMsg = err instanceof Error ? `${err.name} ${err.message}` : String(err);
          const causeMsg =
            err instanceof Error && err.cause
              ? err.cause instanceof Error
                ? ` ${err.cause.name} ${err.cause.message}`
                : ` ${String(err.cause)}`
              : '';
          const code: PairErrorCode = TLS_ERR_RE.test(baseMsg + causeMsg) ? 'tls_failed' : 'network_error';
          throw new ZoneABridgeError(code, describePairError(code));
        }
        const body: unknown = await res.json().catch(() => null);
        if (!res.ok) {
          const code = classifyPairHttpError(res.status, body);
          throw new ZoneABridgeError(code, describePairError(code));
        }
        const rec = asRecord(body, 'pair.exchange HTTP');
        const deviceId = rec['device_id'];
        const instanceId = rec['instance_id'];
        const principal = rec['principal'];
        const scopes = rec['scopes'];
        if (
          typeof deviceId !== 'string' ||
          typeof instanceId !== 'string' ||
          typeof principal !== 'string' ||
          !Array.isArray(scopes) ||
          !scopes.every((s) => typeof s === 'string')
        ) {
          throw new ZoneABridgeError('invalid_response', 'Server returned malformed pairing response.');
        }
        if (instanceId !== args.expectedInstanceId) {
          throw new ZoneABridgeError('identity_mismatch', describePairError('identity_mismatch'));
        }
        const accessToken = typeof rec['access_token'] === 'string' ? rec['access_token'] : null;
        credentials.set(args.pairingId.toLowerCase(), {
          deviceId,
          accessToken,
          principal,
          principalHash: computePrincipalHash(null, true, principal),
        });
        // Never return access_token or refresh_token to Zone A callers.
        return {
          pairingId: args.pairingId.toLowerCase(),
          deviceId,
          instanceId,
          principal,
          scopes: [...scopes],
        };
      }
      case 'instance.open': {
        const args = envelope.args as InstanceOpenArgs;
        const key = args.pairingId.toLowerCase();
        const current = readRegistry();
        const hasCredential = credentials.has(key);
        if (opts.onOpenInstance) {
          const res = await opts.onOpenInstance(args, { registry: current, hasCredential });
          if (res.registry) writeRegistry(res.registry);
          return res;
        }
        if (!hasCredential) {
          return { state: 'fallback', reason: 'auth_required', registry: current };
        }
        if (args.mode === 'offline') {
          const cleared = clearOfflineShell(current, key);
          if (cleared !== current) writeRegistry(cleared);
          return {
            state: 'fallback',
            reason: 'Cached offline shell is unavailable in the web fallback host.',
            registry: cleared,
          };
        }
        return { state: 'opened_online', registry: current };
      }
      case 'instance.disconnect': {
        const { pairingId } = envelope.args as ZoneAOpMap['instance.disconnect']['args'];
        const key = pairingId.toLowerCase();
        const current = readRegistry();
        const inst = current.instances.find((i) => i.pairing_id === key);
        const slot = credentials.get(key) ?? null;
        let serverRevoked = false;
        if (inst) {
          try {
            if (opts.onRevoke) {
              serverRevoked = await opts.onRevoke({
                pairingId: key,
                baseUrl: inst.base_url,
                deviceId: slot?.deviceId ?? null,
              });
            } else if (fetchFn && slot?.deviceId && slot.accessToken) {
              const ac = new AbortController();
              const timer = setTimeout(() => ac.abort(), REVOKE_TIMEOUT_MS);
              const storeMount = proxiedStoreMountFromApiPrefix(inst.handshake.store_api_prefix);
              try {
                const res = await fetchFn(
                  `${inst.base_url}${storeMount}/api/auth/devices/${encodeURIComponent(slot.deviceId)}`,
                  {
                    method: 'DELETE',
                    headers: { Authorization: `Bearer ${slot.accessToken}` },
                    cache: 'no-store',
                    signal: ac.signal,
                  },
                );
                serverRevoked = res.ok || res.status === 404;
              } finally {
                clearTimeout(timer);
              }
            }
          } catch {
            serverRevoked = false;
          }
        }
        // Unconditional local teardown even when offline or server revoke fails (specs/mobile-native.md).
        const next = removeInstance(current, key);
        if (inst) {
          try {
            await opts.onWipePartition?.({ pairingId: key, instanceId: inst.instance_id });
          } catch {
            // Continue deleting Tier 1 and Tier 2 records.
          }
          const sharedInstanceId = next.instances.some((i) => i.instance_id === inst.instance_id);
          if (!sharedInstanceId) {
            purgeScopedInstanceKeys(storage, inst.instance_id);
          }
        }
        credentials.delete(key);
        writeRegistry(next);
        return { ok: true, serverRevoked, registry: next };
      }
      case 'instance.setPushMode': {
        const { pairingId, mode } = envelope.args as ZoneAOpMap['instance.setPushMode']['args'];
        const next = applyInstancePushMode(readRegistry(), pairingId, mode);
        writeRegistry(next);
        return { ok: true, status: mode === 'off' ? 'prompt' : 'granted', registry: next };
      }
      case 'instance.wipeSpacePartition':
        return { wiped: true };
      case 'auth.openSso': {
        const args = envelope.args as AuthOpenSsoArgs;
        if (!opts.onOpenSso) return { completed: false };
        const res = await opts.onOpenSso(args);
        return typeof res === 'boolean' ? { completed: res } : res;
      }
      case 'system.openExternal': {
        const { url } = envelope.args as ZoneAOpMap['system.openExternal']['args'];
        if (opts.onOpenExternal) return { opened: await opts.onOpenExternal(url) };
        if (typeof globalThis.window !== 'undefined' && typeof globalThis.window.open === 'function') {
          const win = globalThis.window.open(url, '_blank', 'noopener,noreferrer');
          return { opened: win !== null };
        }
        return { opened: false };
      }
      case 'system.reportIssue': {
        const args = envelope.args as ReportIssueArgs;
        return { submitted: opts.onReportIssue ? await opts.onReportIssue(args) : true };
      }
      case 'biometric.unlock': {
        const { reason } = envelope.args as ZoneAOpMap['biometric.unlock']['args'];
        return { unlocked: opts.onBiometricUnlock ? await opts.onBiometricUnlock(reason) : true };
      }
      case 'uiBundle.status': {
        if (opts.onUiBundleStatus) return opts.onUiBundleStatus();
        return {
          activeSource: 'bundled',
          activeVersion: 'bundled',
          bundledVersion: 'bundled',
          pinnedToBundled: pinnedBundle,
        } satisfies UiBundleStatus;
      }
      case 'uiBundle.check': {
        if (opts.onUiBundleCheck) return opts.onUiBundleCheck();
        return {
          outcome: pinnedBundle ? 'pinned' : 'up_to_date',
          status: {
            activeSource: 'bundled',
            activeVersion: 'bundled',
            bundledVersion: 'bundled',
            pinnedToBundled: pinnedBundle,
          },
        } satisfies UiBundleCheckResult;
      }
      case 'uiBundle.apply': {
        if (opts.onUiBundleApply) return opts.onUiBundleApply();
        return {
          activeSource: 'bundled',
          activeVersion: 'bundled',
          bundledVersion: 'bundled',
          pinnedToBundled: pinnedBundle,
        } satisfies UiBundleStatus;
      }
      case 'uiBundle.setPinned': {
        const { pinned } = envelope.args as ZoneAOpMap['uiBundle.setPinned']['args'];
        pinnedBundle = pinned;
        if (opts.onUiBundleSetPinned) return opts.onUiBundleSetPinned(pinned);
        return {
          activeSource: 'bundled',
          activeVersion: 'bundled',
          bundledVersion: 'bundled',
          pinnedToBundled: pinnedBundle,
        } satisfies UiBundleStatus;
      }
      case 'uiBundle.reset': {
        if (opts.onUiBundleReset) return opts.onUiBundleReset();
        return {
          activeSource: 'bundled',
          activeVersion: 'bundled',
          bundledVersion: 'bundled',
          pinnedToBundled: pinnedBundle,
        } satisfies UiBundleStatus;
      }
      case 'switcher.setFullscreen':
        opts.onSetFullscreen?.((envelope.args as ZoneAOpMap['switcher.setFullscreen']['args']).fullscreen);
        return { ok: true as const };
      default:
        throw new ZoneABridgeError('invalid_envelope', `Unsupported fake impZoneA op: ${String(envelope.op)}`);
    }
  }

  const bridge = createWebKitZoneABridge(
    {
      postMessage: (message: unknown) => dispatch(message as ZoneARequestEnvelope<ZoneAOp>),
    },
    {
      ...(opts.eventTarget !== undefined ? { eventTarget: opts.eventTarget } : {}),
      ...(opts.nativeIntake !== undefined ? { nativeIntake: opts.nativeIntake } : {}),
    },
  );
  if (platform === bridge.platform) return bridge;
  return Object.freeze({ ...bridge, platform });
}

