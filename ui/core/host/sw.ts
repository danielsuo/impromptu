// Host-only Service Worker registration and cache-purge facade (withheld from sandboxed frames).
import type { PurgeSwOptions, RegisterSwOptions, SwHandle } from '../sw.js';
export type {
  PurgeSwOptions, RegisterSwOptions, SwAckMsg, SwClientMsg, SwController, SwControllerOptions,
  SwDeepLinkResult, SwHandle, SwMode, SwModeInput, SwNotificationClickResult, SwNotificationLike,
  SwPreloadResponse, SwPushContext, SwPushResult, SwPushRoute, SwPushSubscriptionLike,
  SwRegistrationLike, SwSyncResult, SwVersionMiss, SwWindowClientLike,
} from '../sw.js';

export const SW_CACHE_PREFIX = 'imp-sw-v2:',
  LEGACY_SW_CACHE_PREFIX = 'imp-sw-v1:',
  SW_MAX_CACHE_BYTES = 12_582_912,
  SW_OUTBOX_SYNC_TAG = 'imp-outbox-flush',
  SW_DELTA_PERIODIC_TAG = 'imp-delta-refresh',
  SW_STAGED_DELTA_KEY = 'imp.push.staged_delta.v1';

export const instanceCachePrefix = (id?: string): string =>
  SW_CACHE_PREFIX + (/^[A-Za-z0-9._-]{1,64}$/.test(id = (id ?? '').trim()) ? id : 'default') + ':';
export const versionCacheName = (v: string, id?: string): string => instanceCachePrefix(id) + 'ver:' + v;
export const isNativeZoneAOrigin = (o?: string): boolean =>
  o === 'capacitor://localhost' || o === 'https://appassets.androidplatform.net';

const noop = (): void => {}, g = globalThis, PA = { type: 'PURGE_AUTH' } as const, CTX_PFX = 'imp-sw-ctx-v2:';
const safe = <T>(fn: () => T): T | 0 => { try { return fn(); } catch { return 0; } };
const delIdb = (f: IDBFactory, name: string): Promise<void> => new Promise((ok) => {
  const t = setTimeout(ok, 30), fin = (): void => { clearTimeout(t); ok(); };
  try { const r = f.deleteDatabase(name); r.onsuccess = r.onerror = r.onblocked = fin; } catch { fin(); }
});
const ask = (sw: ServiceWorker | null | undefined, ms: number): Promise<void> => new Promise((ok) => {
  if (!sw) return ok();
  const mc = new MessageChannel(), p = mc.port1, fin = (): void => { clearTimeout(t); p.onmessage = null; p.close(); ok(); }, t = setTimeout(fin, ms);
  p.onmessage = fin;
  safe(() => (sw.postMessage(PA, [mc.port2]), 1)) || (mc.port2.close(), fin());
});

export async function purgeServiceWorkerCaches(o: PurgeSwOptions = {}): Promise<void> {
  const { serviceWorker: swc = g.navigator?.serviceWorker, caches: cs = g.caches, scope, instanceId, unregister } = o;
  const idb = o.indexedDB !== undefined ? o.indexedDB : (safe(() => g.indexedDB) || null);
  const sc = scope && safe(() => new URL(scope, g.location?.origin).href);
  const pfx = instanceId !== undefined ? instanceCachePrefix(instanceId) : SW_CACHE_PREFIX;
  let t: ReturnType<typeof setTimeout> | undefined;
  const swP = Promise.all([
    ask(swc?.controller, 80),
    swc?.getRegistrations?.().then((rs) => Promise.all(rs.map(async (r) =>
      (!sc || r.scope === sc) && (r.active && r.active !== swc.controller && await ask(r.active, 70), unregister && await r.unregister().catch(noop))
    )), noop),
  ]).then(() => !idb ? undefined
    : instanceId !== undefined ? delIdb(idb, CTX_PFX + encodeURIComponent(pfx.slice(10, -1)))
    : idb.databases?.().then((ds) => Promise.all(ds.filter((d) => d.name?.startsWith(CTX_PFX)).map((d) => delIdb(idb, d.name!))), noop));
  const cP = cs && cs.keys().then((ks) => Promise.all(ks.map((k) => (k.startsWith(pfx) || k.startsWith(LEGACY_SW_CACHE_PREFIX)) && cs.delete(k).catch(noop))), noop);
  await Promise.race([Promise.all([cP, swP]), new Promise((r) => { t = setTimeout(r, 90); })]).finally(() => clearTimeout(t));
}

export async function registerServiceWorker(o: RegisterSwOptions = {}): Promise<SwHandle> {
  return (await import('../sw.js')).registerServiceWorker(o);
}

