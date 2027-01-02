// Focused S8 tests for:
// - 32 MiB mobile default remote-blob LRU cap (desktop kept at 64 MiB), preserving outbox/drafts/staged blobs
// - memory-warning off-screen/unpinned blob: URL revocation, preserving visible/playing/pinned/staged blobs,
//   stale-lease release safety, and clean scroll-back re-acquisition (IntersectionObserver + acquireBlobUrl)
// - preserving queued forceFetch across a delayed boot-idle schedule after optimistic-boot promotion
// (Real BridgeEnvelope.swift ImpHost bootstrap, memoryWarning -> attachNativePlatformBridge wiring,
// BOOT_GENERATION stamping, offlineBootGuard disarm, and sandboxed-frame deny-list tests live in
// ios_shell_warm.test.ts.)

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import type { OutboxEntry } from '@imp/core/idb';
import type { TimerHandle, WarmManifest } from '../ios_shell_warm';
import type {
  BlobUrlDocumentLike,
  BlobUrlElementLike,
  BlobUrlObserverEntryLike,
  BlobUrlObserverLike,
  BlobUrlRectLike,
} from '../offline_cache';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const [platformMod, idbMod, ocMod, warmMod] = await Promise.all([
  import('@imp/core/host/platform'),
  import('@imp/core/idb'),
  import('../offline_cache.ts'),
  import('../ios_shell_warm.ts'),
]);

const MIB = 1024 * 1024;
const EIGHT_MIB_BLOB = new Blob([new Uint8Array(8 * MIB)], { type: 'image/png' });
const blobIdOf = (n: number): string => n.toString(16).padStart(64, '0');

async function flushMicrotasks(rounds = 10): Promise<void> {
  for (let i = 0; i < rounds; i++) await Promise.resolve();
}

function makeFakeElement(init: {
  tagName?: string;
  rect?: BlobUrlRectLike;
  isConnected?: boolean;
  hidden?: boolean;
  paused?: boolean;
  ended?: boolean;
  visible?: boolean;
}): BlobUrlElementLike & { rect: BlobUrlRectLike; isConnected: boolean } {
  const attrs = new Map<string, string>();
  const el = {
    tagName: init.tagName ?? 'IMG',
    isConnected: init.isConnected ?? true,
    hidden: init.hidden ?? false,
    ...(init.paused !== undefined ? { paused: init.paused } : {}),
    ...(init.ended !== undefined ? { ended: init.ended } : {}),
    rect: init.rect ?? { top: 0, left: 0, right: 100, bottom: 100, width: 100, height: 100 },
    get src(): string { return attrs.get('src') ?? ''; },
    set src(v: string) { attrs.set('src', v); },
    getAttribute(name: string): string | null { return attrs.get(name) ?? null; },
    setAttribute(name: string, value: string): void { attrs.set(name, value); },
    removeAttribute(name: string): void { attrs.delete(name); },
    getBoundingClientRect(): BlobUrlRectLike { return el.rect; },
    checkVisibility(): boolean { return init.visible ?? !el.hidden; },
  };
  return el;
}

function makeFakeObserverClass() {
  const instances: Array<{
    observed: Set<BlobUrlElementLike>;
    disconnected: boolean;
    trigger(entries: readonly BlobUrlObserverEntryLike[]): void;
  }> = [];
  class FakeIntersectionObserver implements BlobUrlObserverLike {
    readonly observed = new Set<BlobUrlElementLike>();
    disconnected = false;
    readonly #cb: (entries: readonly BlobUrlObserverEntryLike[]) => void;
    constructor(cb: (entries: readonly BlobUrlObserverEntryLike[]) => void) {
      this.#cb = cb;
      instances.push(this);
    }
    observe(target: BlobUrlElementLike): void { this.observed.add(target); }
    unobserve(target: BlobUrlElementLike): void { this.observed.delete(target); }
    disconnect(): void { this.disconnected = true; this.observed.clear(); }
    trigger(entries: readonly BlobUrlObserverEntryLike[]): void { this.#cb(entries); }
  }
  return { FakeIntersectionObserver, instances };
}

describe('S8 mobile blob budget, memory-warning revocation & iOS warm scheduling', () => {
  it('1. enforces 32 MiB mobile and 64 MiB desktop default blob LRU caps while preserving outbox/drafts/staged blobs', async () => {
    assert.equal(ocMod.MAX_MOBILE_CACHED_BLOBS_BYTES, 32 * MIB);
    assert.equal(ocMod.MAX_CACHED_BLOBS_BYTES, 64 * MIB);
    assert.equal(ocMod.MAX_MOBILE_CACHED_PAGES_BYTES, 128 * MIB);
    assert.equal(ocMod.MAX_CACHED_PAGES_BYTES, 256 * MIB);

    const iosHost = { kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1 };
    const unsupportedAndroidHost = { kind: 'android', bridgeVersion: 1 };
    assert.equal(ocMod.resolveDefaultMaxPagesBytes({ host: iosHost, window: null, navigator: null }), 128 * MIB);
    assert.equal(ocMod.resolveDefaultMaxPagesBytes({ window: null, navigator: { userAgent: 'Mozilla/5.0 (X11; Linux x86_64)', maxTouchPoints: 0 } }), 256 * MIB);
    assert.equal(ocMod.resolveDefaultMaxBlobsBytes({ host: iosHost, window: null, navigator: null }), 32 * MIB);
    assert.equal(ocMod.resolveDefaultMaxBlobsBytes({ host: unsupportedAndroidHost, window: null, navigator: null }), 64 * MIB);
    assert.equal(
      ocMod.resolveDefaultMaxBlobsBytes({
        window: null,
        navigator: { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) Mobile/15E148' },
      }),
      32 * MIB,
    );
    assert.equal(
      ocMod.resolveDefaultMaxBlobsBytes({
        window: null,
        navigator: { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 5 },
      }),
      32 * MIB,
    );
    assert.equal(
      ocMod.resolveDefaultMaxBlobsBytes({
        window: null,
        navigator: { userAgent: 'Mozilla/5.0 (X11; Linux x86_64)', userAgentData: { mobile: true } },
      }),
      32 * MIB,
    );
    assert.equal(
      ocMod.resolveDefaultMaxBlobsBytes({
        window: { matchMedia: (q) => ({ matches: q === '(pointer: coarse)' }) },
        navigator: { userAgent: 'Mozilla/5.0 (X11; Linux x86_64)', maxTouchPoints: 0 },
      }),
      32 * MIB,
    );
    // Subframe ImpHost is ignored; desktop stays 64 MiB.
    assert.equal(
      ocMod.resolveDefaultMaxBlobsBytes({
        window: { top: {}, ImpHost: iosHost } as unknown as Window,
        navigator: { userAgent: 'Mozilla/5.0 (X11; Linux x86_64)', maxTouchPoints: 0 },
      }),
      64 * MIB,
    );

    // Auto-detection inside createOfflineCache when opts.maxBlobsBytes is omitted.
    const g = globalThis as Record<string, unknown>;
    const prevWin = g['window'];
    const fakeWin: Record<string, unknown> = { ImpHost: iosHost };
    fakeWin['top'] = fakeWin;
    g['window'] = fakeWin;
    let now = 1_000;
    const ph = ocMod.computePrincipalHash('human:owner', true);
    assert.equal(ph, '3e42b57309fcaff36495f8aa68182fc5');

    const mobIdb = idbMod.createIdbStorage({ instanceId: 'inst-s8', principalHash: ph, storeId: 'default', indexedDB: null });
    const mobCache = ocMod.createOfflineCache({ idb: mobIdb, now: () => (now += 10), document: null });
    if (prevWin === undefined) delete g['window'];
    else g['window'] = prevWin;

    assert.equal(mobCache.maxBlobsBytes, 32 * MIB);
    const staged = await mobCache.stageBlob(new Blob(['queued-photo'], { type: 'image/png' }), {
      pinRef: 'op:send-1',
      filename: 'queued.png',
    });
    const unpinnedStagedId = blobIdOf(0x99);
    assert.equal(
      await mobCache.putBlob(unpinnedStagedId, new Blob(['staged-raw'], { type: 'image/png' }), { state: 'staged', pinned: 0 }),
      true,
    );
    await mobCache.putDraft('chat:main', { text: 'unsent draft' });
    const outboxEntry: OutboxEntry = {
      order: 1,
      clientOpId: 'send-1',
      storeId: 'default',
      action: ocMod.ACTION_REPLY_SEND,
      payload: { body: 'hi' },
      status: 'queued',
      attempts: 0,
      createdAt: 1_000,
      blobRefs: [staged.id],
    };
    await mobIdb.saveOutbox([outboxEntry]);

    // Insert 5 x 8 MiB (40 MiB) remote blobs -> oldest evicted to stay at 32 MiB (4 x 8 MiB).
    for (let i = 1; i <= 5; i++) {
      assert.equal(await mobCache.putBlob(blobIdOf(i), EIGHT_MIB_BLOB, { mime: 'image/png' }), true);
    }
    assert.equal(await mobCache.getBlob(blobIdOf(1)), null, 'oldest 8 MiB remote blob evicted past 32 MiB');
    for (let i = 2; i <= 5; i++) {
      assert.ok(await mobCache.getBlob(blobIdOf(i)), `blob ${i} retained`);
    }
    // Touch blob 2, then insert blob 6 -> blob 3 (LRU) evicted.
    await mobCache.getBlob(blobIdOf(2));
    assert.equal(await mobCache.putBlob(blobIdOf(6), EIGHT_MIB_BLOB, { mime: 'image/png' }), true);
    assert.equal(await mobCache.getBlob(blobIdOf(3)), null);
    assert.ok(await mobCache.getBlob(blobIdOf(2)));
    assert.ok(await mobCache.getBlob(staged.id), 'pinned staged blob preserved');
    assert.ok(await mobCache.getBlob(unpinnedStagedId), 'state=staged blob preserved');
    assert.deepEqual(await mobCache.getDraft('chat:main'), { text: 'unsent draft' });
    assert.equal((await mobIdb.loadOutbox()).length, 1);
    const mobStats = await mobCache.stats();
    assert.deepEqual(mobStats.cachedBlobs, { count: 4, bytes: 32 * MIB });
    assert.equal(mobStats.stagedBlobs.count, 2);
    mobCache.dispose();
    mobIdb.close();

    // Desktop retains 8 x 8 MiB (64 MiB tail) and evicts on the 9th.
    const deskIdb = idbMod.createIdbStorage({ instanceId: 'inst-s8-d', principalHash: ph, storeId: 'default', indexedDB: null });
    const deskCache = ocMod.createOfflineCache({ idb: deskIdb, isMobile: false, now: () => (now += 10), document: null });
    assert.equal(deskCache.maxBlobsBytes, 64 * MIB);
    for (let i = 1; i <= 8; i++) {
      assert.equal(await deskCache.putBlob(blobIdOf(i), EIGHT_MIB_BLOB, { mime: 'image/png' }), true);
    }
    assert.deepEqual((await deskCache.stats()).cachedBlobs, { count: 8, bytes: 64 * MIB });
    assert.equal(await deskCache.putBlob(blobIdOf(9), EIGHT_MIB_BLOB, { mime: 'image/png' }), true);
    assert.equal(await deskCache.getBlob(blobIdOf(1)), null);
    assert.deepEqual((await deskCache.stats()).cachedBlobs, { count: 8, bytes: 64 * MIB });
    deskCache.dispose();
    deskIdb.close();
  });

  it('2. revokes off-screen/unpinned blob: URLs on memory warning, keeps visible/pinned/staged, and re-acquires on scroll-back', async () => {
    const ph = ocMod.computePrincipalHash('alice', true);
    const idb = idbMod.createIdbStorage({ instanceId: 'inst-s8-mem', principalHash: ph, storeId: 'default', indexedDB: null });
    const { FakeIntersectionObserver, instances } = makeFakeObserverClass();
    const visibleImg = makeFakeElement({ rect: { top: 100, left: 20, right: 220, bottom: 300, width: 200, height: 200 } });
    const offscreenImg = makeFakeElement({ rect: { top: 1200, left: 20, right: 220, bottom: 1400, width: 200, height: 200 } });
    const playingAudio = makeFakeElement({
      tagName: 'AUDIO',
      paused: false,
      ended: false,
      rect: { top: 2000, left: 0, right: 100, bottom: 2040, width: 100, height: 40 },
    });
    const elements: BlobUrlElementLike[] = [visibleImg, offscreenImg, playingAudio];
    const doc: BlobUrlDocumentLike = {
      documentElement: { clientWidth: 443, clientHeight: 862 },
      defaultView: { innerWidth: 443, innerHeight: 862, IntersectionObserver: FakeIntersectionObserver },
      querySelectorAll: () => elements.filter((el) => (el.getAttribute?.('src') ?? '').startsWith('blob:')),
    };

    let seq = 0;
    const revokedUrls: string[] = [];
    const cache = ocMod.createOfflineCache({
      idb,
      isMobile: true,
      isOnline: () => false,
      document: doc,
      createObjectUrl: () => `blob:https://lab.example.com/${++seq}`,
      revokeObjectUrl: (u) => { revokedUrls.push(u); },
    });

    const mkPng = (label: string) => new Blob([label], { type: 'image/png' });
    const idVisDom = blobIdOf(1);
    const idOffDom = blobIdOf(2);
    const idUnref = blobIdOf(3);
    const idVisFlag = blobIdOf(4);
    const idPinnedLease = blobIdOf(5);
    const idPlaying = blobIdOf(6);
    for (const id of [idVisDom, idOffDom, idUnref, idVisFlag, idPinnedLease, idPlaying]) {
      await cache.putBlob(id, mkPng(id), { mime: 'image/png' });
    }
    const staged = await cache.stageBlob(mkPng('staged'), { pinRef: 'op:1', filename: 's.png' });

    const offAc = new AbortController();
    let offRevokeCalls = 0;
    const lVisDom = await cache.acquireBlobUrl(idVisDom);
    visibleImg.src = lVisDom.url;
    const lOffDom = await cache.acquireBlobUrl(idOffDom, { signal: offAc.signal, onRevoke: () => { offRevokeCalls += 1; } });
    offscreenImg.src = lOffDom.url;
    const lUnref = await cache.acquireBlobUrl(idUnref);
    const lVisFlag = await cache.acquireBlobUrl(idVisFlag, { visible: true });
    const lPinnedLease = await cache.acquireBlobUrl(idPinnedLease, { pinned: true });
    const lPlaying = await cache.acquireBlobUrl(idPlaying);
    playingAudio.src = lPlaying.url;
    const lStaged = await cache.acquireBlobUrl(staged.id);

    const count = cache.handleMemoryWarning();
    assert.equal(count, 2);
    assert.deepEqual(revokedUrls.sort(), [lOffDom.url, lUnref.url].sort());
    assert.equal(offRevokeCalls, 1);
    assert.equal(lOffDom.revoked, true);
    assert.equal(lUnref.revoked, true);
    assert.equal(lVisDom.revoked, false);
    assert.equal(lVisFlag.revoked, false);
    assert.equal(lPinnedLease.revoked, false);
    assert.equal(lPlaying.revoked, false);
    assert.equal(lStaged.revoked, false);
    assert.equal(visibleImg.src, lVisDom.url);
    assert.equal(offscreenImg.getAttribute?.('src'), null);
    // Underlying cached blob remains intact for offline re-acquisition.
    assert.ok(await cache.getBlob(idOffDom));
    assert.ok(await cache.getBlob(idUnref));

    // Scroll-back triggers IntersectionObserver -> fresh blob: URL restored offline.
    assert.equal(instances.length, 1);
    assert.equal(instances[0]!.observed.has(offscreenImg), true);
    offscreenImg.rect = { top: 200, left: 20, right: 220, bottom: 400, width: 200, height: 200 };
    instances[0]!.trigger([{ target: offscreenImg, isIntersecting: true }]);
    await flushMicrotasks();
    const restoredUrl = offscreenImg.src;
    assert.ok(restoredUrl.startsWith('blob:') && restoredUrl !== lOffDom.url);
    assert.equal(instances[0]!.disconnected, true);

    // Calling release() on the stale revoked lease must NOT revoke the newly restored URL.
    lOffDom.release();
    assert.equal(revokedUrls.includes(restoredUrl), false);

    // Direct re-acquisition of unreferenced blob works offline; toggling setVisible(false) allows revocation.
    const lUnref2 = await cache.acquireBlobUrl(idUnref, { visible: true });
    assert.notEqual(lUnref2.url, lUnref.url);
    lUnref.release();
    assert.equal(lUnref2.revoked, false);
    lVisFlag.setVisible(false);
    assert.equal(cache.handleMemoryWarning(), 1);
    assert.equal(lVisFlag.revoked, true);
    assert.equal(lUnref2.revoked, false);
    assert.equal(revokedUrls.includes(restoredUrl), false, 'restored visible image stays alive');

    // Aborting the original mount signal releases the restored lease cleanly.
    offAc.abort();
    assert.equal(revokedUrls.includes(restoredUrl), true);

    cache.dispose();
    idb.close();
  });

  it('3. preserves queued forceFetch when a delayed boot-idle warm schedule follows promotion', async () => {
    const timers = new Map<number, () => void>();
    let nextTimer = 1;
    let manifestFetches = 0;
    const hash = '1111111111111111';
    const v1Manifest: WarmManifest = {
      ok: true,
      uiVersion: 'v1',
      assetManifestHash: 'h1',
      shellUrl: '/shell.html',
      uiAssets: [`/assets/${hash}/ui/core.js`],
      enabled: [],
    };
    const v2Manifest: WarmManifest = {
      ok: true,
      uiVersion: 'v2',
      assetManifestHash: 'h2',
      shellUrl: '/shell.html',
      uiAssets: [`/assets/${hash}/ui/core.js`],
      enabled: [],
    };
    const reported: string[] = [];
    const host = {
      kind: 'ios',
      protocol: 'imp-host-v1',
      version: 1,
      bridgeVersion: 1,
      capabilities: new Set(['offline.shell_warm_v1']),
      offline: {
        getWarmPolicy: async () => ({
          warmedUiVersion: 'v1',
          warmedSchemaVersion: 1,
          warmedAtMs: 1_000,
          needsRewarm: true,
          isExpensive: false,
          isConstrained: false,
          lowStorage: false,
        }),
        reportWarm: async (r: { uiVersion: string }) => { reported.push(r.uiVersion); },
        reportShellState: async () => {},
        reportQueuedCount: () => {},
        clearShellCache: async () => {},
      },
    };
    const platform = platformMod.createPlatformAdapter({ host, navigator: { onLine: true } as unknown as Navigator });
    const warmer = warmMod.createIosShellWarmer({
      platform,
      origin: 'https://lab.example.com',
      instanceId: 'inst_1',
      liveUiVersion: 'v1',
      getSchemaVersion: () => 1,
      isOnline: () => true,
      fetchManifest: async () => { manifestFetches += 1; return v2Manifest; },
      fetch: async (url) => {
        if (url.includes('/shell.html')) {
          return new Response(
            '<!doctype html><html><head>'
            + '<meta name="imp-static-shell" content="1">'
            + '<meta name="imp-instance-id" content="inst_1">'
            + '<meta name="imp-ui-build-id" content="v2">'
            + '<meta name="imp-asset-manifest" content="h2">'
            + '</head><body></body></html>',
            { status: 200, headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'public, max-age=31536000, immutable' } },
          );
        }
        return new Response('export {};', {
          status: 200,
          headers: { 'content-type': 'text/javascript', 'cache-control': 'public, max-age=31536000, immutable' },
        });
      },
      persistManifest: async () => true,
      now: () => 2_000,
      setTimer: (fn) => { const id = nextTimer++; timers.set(id, fn); return id as unknown as TimerHandle; },
      clearTimer: (h) => { timers.delete(h as unknown as number); },
    });

    warmer.schedule({ reason: 'resume', forceFetch: true });
    warmer.schedule({ reason: 'idle', manifest: v1Manifest, hintUiVersion: 'v1' });
    assert.equal(timers.size, 1);
    const fn = [...timers.values()][0]!;
    timers.clear();
    fn();
    await flushMicrotasks(40);
    assert.equal(manifestFetches, 1, 'must fetch v2 manifest instead of re-warming stale v1 seed');
    assert.deepEqual(reported, ['v2']);
    warmer.dispose();
  });
});
