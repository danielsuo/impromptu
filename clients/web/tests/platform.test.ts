// Deterministic unit tests for clients/web/core/host/platform.ts (web defaults & imp-host-v1 bridge)
// and clients/web/shell/shell_boot.ts native failure reporting (specs/mobile-native.md).

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  type BackgroundCapabilities,
  type DeepLinkRoute,
  type SafeInsets,
  type SharedPayload,
  type StagedDeltaRecord,
  createPlatformAdapter,
  detectBackgroundCapabilities,
  isIosNavigator,
  isMobileNavigator,
  isValidSpaceId,
  isWebViewNavigator,
  normalizeStagedDelta,
  validateExternalUrl,
} from '../core/host/dist/platform.js';
import { createImpClient } from '../core/host/dist/client.js';
import { reportNativeShellFailed } from '../dist/shell_boot.js';

function makeFakeHost(caps: readonly string[] = [
  'auth.session_v1',
  'haptics.v1',
  'lifecycle.v1',
  'insets.v1',
  'status_bar.v1',
  'offline.shell_warm_v1',
  'switcher.v1',
]) {
  const capSet = new Set(caps);
  const capabilities = Object.freeze({
    get size() { return capSet.size; },
    has: (v: string) => capSet.has(v),
    values: () => capSet.values(),
    keys: () => capSet.keys(),
    entries: () => capSet.entries(),
    forEach: (cb: (v: string, k: string, s: unknown) => void) => capSet.forEach((v) => cb(v, v, capabilities)),
    [Symbol.iterator]: () => capSet.values(),
  });
  const calls: Array<{ op: string; args: unknown[] }> = [];
  const listeners = {
    resume: new Set<(x: unknown) => void>(),
    pause: new Set<() => void>(),
    network: new Set<(x: unknown) => void>(),
    deepLink: new Set<(x: unknown) => void>(),
    memoryWarning: new Set<(x?: unknown) => void>(),
    insets: new Set<(x: unknown) => void>(),
    share: new Set<(x: unknown) => void>(),
  };
  const pendingDeepLinks: unknown[] = [];
  let refreshImpl: () => Promise<boolean> = async () => true;
  let currentInsets: SafeInsets = { top: 47, right: 0, bottom: 34, left: 0, keyboard: 0 };
  const sub = <T>(set: Set<(x: T) => void>, fn: (x: T) => void, replay = false) => {
    set.add(fn);
    if (replay && pendingDeepLinks.length) {
      for (const r of pendingDeepLinks.splice(0)) fn(r as T);
    }
    return () => { set.delete(fn); };
  };
  const host = Object.freeze({
    kind: 'ios',
    protocol: 'imp-host-v1',
    version: 1,
    bridgeVersion: 1,
    capabilities,
    auth: {
      getSessionState: async () => {
        calls.push({ op: 'auth.getSessionState', args: [] });
        return { authenticated: true, expiresAtMs: 1_800_000_000_000, deviceId: 'dev_1' };
      },
      refreshSession: () => {
        calls.push({ op: 'auth.refreshSession', args: [] });
        return refreshImpl();
      },
      signOut: async () => { calls.push({ op: 'auth.signOut', args: [] }); },
    },
    push: {
      getStatus: async () => 'unsupported',
      enable: async (mode: string) => { calls.push({ op: 'push.enable', args: [mode] }); return false; },
      disable: async () => { calls.push({ op: 'push.disable', args: [] }); },
    },
    share: {
      out: async (item: unknown) => { calls.push({ op: 'share.out', args: [item] }); return true; },
      onIncoming: (fn: (x: unknown) => void) => sub(listeners.share, fn),
    },
    haptics: {
      trigger: (kind: string) => { calls.push({ op: 'haptics.trigger', args: [kind] }); },
    },
    statusBar: {
      setStyle: (appearance: unknown) => { calls.push({ op: 'statusBar.setStyle', args: [appearance] }); },
    },
    lifecycle: {
      onResume: (fn: (x: unknown) => void) => sub(listeners.resume, fn),
      onPause: (fn: () => void) => sub(listeners.pause, fn),
      onNetworkChange: (fn: (x: unknown) => void) => sub(listeners.network, fn),
      onDeepLink: (fn: (x: unknown) => void) => sub(listeners.deepLink, fn, true),
      onMemoryWarning: (fn: () => void) => sub(listeners.memoryWarning, fn),
    },
    insets: {
      get: () => currentInsets,
      onChange: (fn: (x: unknown) => void) => sub(listeners.insets, fn),
    },
    offline: {
      getWarmPolicy: async () => {
        calls.push({ op: 'offline.getWarmPolicy', args: [] });
        return {
          warmedUiVersion: 'v1',
          warmedSchemaVersion: 2,
          warmedAtMs: 1000,
          needsRewarm: false,
          isExpensive: true,
          isConstrained: false,
          lowStorage: false,
        };
      },
      reportWarm: async (info: unknown) => { calls.push({ op: 'offline.reportWarm', args: [info] }); },
      reportShellState: async (state: unknown) => { calls.push({ op: 'offline.reportShellState', args: [state] }); },
      reportQueuedCount: (count: number) => { calls.push({ op: 'offline.reportQueuedCount', args: [count] }); },
      clearShellCache: async () => { calls.push({ op: 'offline.clearShellCache', args: [] }); },
    },
    openExternal: async (url: string) => { calls.push({ op: 'openExternal', args: [url] }); return true; },
    openInstanceSwitcher: () => { calls.push({ op: 'openInstanceSwitcher', args: [] }); },
  });
  return {
    host,
    calls,
    listeners,
    pendingDeepLinks,
    setRefresh: (fn: () => Promise<boolean>) => { refreshImpl = fn; },
    setInsets: (ins: SafeInsets) => { currentInsets = ins; },
  };
}

describe('PlatformAdapter (clients/web/core/host/platform.ts)', () => {
  it('validates outbound external URLs strictly (http/https, no credentials, no control bytes)', () => {
    assert.equal(validateExternalUrl('https://example.org/a?b=1'), 'https://example.org/a?b=1');
    assert.equal(validateExternalUrl('http://127.0.0.1:7700/'), 'http://127.0.0.1:7700/');
    for (const bad of [
      '',
      'javascript:alert(1)',
      'data:text/html,hi',
      'file:///etc/passwd',
      'impromptu://open?view=chat',
      'https://user:pass@example.org/',
      'https://@example.org/',
      'https://example.org:0/',
      'https://example.org/a b',
      'https://example.org/a\nb',
      'https://example.org/a\x00b',
      `https://example.org/${'a'.repeat(8200)}`,
    ]) {
      assert.equal(validateExternalUrl(bad), null, `expected null for ${bad.slice(0, 40)}`);
    }
  });

  it('provides web defaults when window.ImpHost is absent or in a subframe', async () => {
    const winTarget = new EventTarget();
    const vvTarget = new EventTarget();
    const docTarget = new EventTarget();
    let vis = 'visible';
    let clock = 1_000;
    let onLine = true;
    let active = true;
    const opened: string[][] = [];
    const shared: unknown[] = [];
    const insetVars: Record<string, string> = { '--imp-inset-top': '12px', '--imp-inset-kb': '0px' };
    const fakeDoc = Object.assign(docTarget, { documentElement: {} }) as unknown as Document;
    Object.defineProperty(fakeDoc, 'visibilityState', { get: () => vis });
    const fakeWin = Object.assign(winTarget, {
      document: fakeDoc,
      visualViewport: vvTarget,
      getComputedStyle: () => ({ getPropertyValue: (k: string) => insetVars[k] ?? '' }),
      open: (u: string, t: string, f: string) => { opened.push([u, t, f]); return null; },
    }) as unknown as Window;
    (fakeWin as unknown as Record<string, unknown>)['top'] = fakeWin;
    const fakeNav = {
      get onLine() { return onLine; },
      userActivation: { get isActive() { return active; } },
      share: async (item: unknown) => { shared.push(item); },
    } as unknown as Navigator;

    const p = createPlatformAdapter({ window: fakeWin, document: fakeDoc, navigator: fakeNav, now: () => clock });
    assert.equal(p.kind, 'web');
    assert.equal(p.bridgeVersion, 0);
    assert.equal(p.capabilities.size, 0);
    assert.deepEqual(await p.auth.getSessionState(), { authenticated: false, expiresAtMs: null, deviceId: null });
    assert.equal(await p.auth.refreshSession(), false);
    onLine = false;
    await assert.rejects(() => p.auth.refreshSession(), (e: unknown) => (e as { code?: string }).code === 'network_error');
    onLine = true;
    assert.equal(await p.push.getStatus(), 'unsupported');
    assert.equal(await p.push.enable('e2ee'), false);
    assert.deepEqual(await p.offline.getWarmPolicy(), {
      warmedUiVersion: null,
      warmedSchemaVersion: null,
      warmedAtMs: null,
      needsRewarm: false,
      isExpensive: false,
      isConstrained: false,
      lowStorage: false,
    });
    await p.offline.clearShellCache();
    p.offline.reportQueuedCount(5);
    p.haptics.trigger('light');
    p.openInstanceSwitcher();

    // Gesture-gated openExternal & share.out.
    assert.equal(await p.openExternal('https://example.org/ok'), true);
    assert.deepEqual(opened, [['https://example.org/ok', '_blank', 'noopener,noreferrer']]);
    assert.equal(await p.openExternal('javascript:alert(1)'), false);
    assert.equal(await p.share.out({ title: 'Hi', url: 'https://example.org' }), true);
    assert.equal(shared.length, 1);
    active = false;
    assert.equal(await p.openExternal('https://example.org/blocked'), false);
    assert.equal(await p.share.out({ text: 'blocked' }), false);

    // Lifecycle & insets.
    let pauses = 0;
    const resumes: number[] = [];
    const nets: boolean[] = [];
    const ins: SafeInsets[] = [];
    const u1 = p.lifecycle.onPause(() => { pauses += 1; });
    const u2 = p.lifecycle.onResume((i) => resumes.push(i.hiddenMs));
    const u3 = p.lifecycle.onNetworkChange((o) => nets.push(o));
    const u4 = p.insets.onChange((i) => ins.push(i));
    let webMemWarnings = 0;
    const u5 = p.lifecycle.onMemoryWarning(() => { webMemWarnings += 1; });
    vis = 'hidden';
    docTarget.dispatchEvent(new Event('visibilitychange'));
    clock = 4_500;
    vis = 'visible';
    docTarget.dispatchEvent(new Event('visibilitychange'));
    winTarget.dispatchEvent(new Event('offline'));
    winTarget.dispatchEvent(new Event('online'));
    insetVars['--imp-inset-kb'] = '280px';
    vvTarget.dispatchEvent(new Event('resize'));
    assert.equal(pauses, 1);
    assert.deepEqual(resumes, [3_500]);
    assert.deepEqual(nets, [false, true]);
    assert.deepEqual(ins, [{ top: 12, right: 0, bottom: 0, left: 0, keyboard: 280 }]);
    assert.equal(webMemWarnings, 0);
    u1(); u2(); u3(); u4(); u5();

    // Subframe ignores window.ImpHost even if present.
    const { host } = makeFakeHost();
    const subWin = { top: {}, ImpHost: host } as unknown as Window;
    assert.equal(createPlatformAdapter({ window: subWin, document: null, navigator: null }).kind, 'web');
    // Wrong protocol/version falls back to web.
    assert.equal(createPlatformAdapter({ host: { ...host, bridgeVersion: 2 } }).kind, 'web');
    assert.equal(createPlatformAdapter({ host: { ...host, protocol: 'imp-host-v2' } }).kind, 'web');
  });

  it('adapts imp-host-v1 window.ImpHost 1:1, validates envelopes, and preserves refreshSession rejections', async () => {
    const fake = makeFakeHost();
    let onLine = true;
    let active = true;
    const nav = {
      get onLine() { return onLine; },
      userActivation: { get isActive() { return active; } },
    } as unknown as Navigator;
    fake.pendingDeepLinks.push(
      { view: 'chat', channel: 'imp::flywheel', thread: 'msg-1' },
      { view: 'chat', channel: 'bad/channel' },
    );

    const p = createPlatformAdapter({ host: fake.host, navigator: nav });
    assert.equal(p.kind, 'ios');
    assert.equal(p.bridgeVersion, 1);
    assert.equal(p.capabilities.has('offline.shell_warm_v1'), true);
    assert.equal(p.capabilities.has('switcher.v1'), true);
    assert.equal('add' in p.capabilities, false);

    assert.deepEqual(await p.auth.getSessionState(), {
      authenticated: true,
      expiresAtMs: 1_800_000_000_000,
      deviceId: 'dev_1',
    });
    assert.equal(await p.auth.refreshSession(), true);
    fake.setRefresh(async () => false);
    assert.equal(await p.auth.refreshSession(), false);
    const netErr = Object.assign(new Error('The Internet connection appears to be offline.'), { code: 'network_error' });
    fake.setRefresh(async () => { throw netErr; });
    await assert.rejects(() => p.auth.refreshSession(), (e: unknown) => e === netErr);

    // ImpClient cookie refreshSession preserves transport rejection without firing onAuthRequired or returning 401.
    let authRequiredCount = 0;
    let refreshCount = 0;
    fake.setRefresh(async () => { refreshCount += 1; throw netErr; });
    const cl = createImpClient({
      auth: { kind: 'cookie', refreshSession: () => p.auth.refreshSession() },
      onAuthRequired: () => { authRequiredCount += 1; },
      fetch: async () => new Response('expired', { status: 401 }),
    });
    const settled = await Promise.allSettled([cl.fetch('/api/a'), cl.fetch('/api/b')]);
    assert.equal(settled[0]?.status, 'rejected');
    assert.equal(settled[1]?.status, 'rejected');
    assert.equal((settled[0] as PromiseRejectedResult).reason, netErr);
    assert.equal(refreshCount, 1);
    assert.equal(authRequiredCount, 0);

    // Confirmed auth failure (`false`) still surfaces 401 + single onAuthRequired.
    fake.setRefresh(async () => false);
    const denied = await cl.fetch('/api/c');
    assert.equal(denied.status, 401);
    assert.equal(authRequiredCount, 1);

    // status_bar.v1 validates style + strict #rrggbb hex and normalizes lowercase.
    p.statusBar.setStyle({ style: 'light-content', backgroundColor: '#282C34' });
    p.statusBar.setStyle({ style: 'dark-content', backgroundColor: '#f3f4f6' });
    p.statusBar.setStyle({ style: 'auto' });
    p.statusBar.setStyle({ style: 'dark' as 'dark-content', backgroundColor: '#282c34' });
    p.statusBar.setStyle({ style: 'light-content', backgroundColor: '#fff' });
    p.statusBar.setStyle({ style: 'light-content', backgroundColor: '#282c34ff' });
    p.statusBar.setStyle({ style: 'light-content', backgroundColor: 'rgb(0,0,0)' });
    assert.deepEqual(
      fake.calls.filter((c) => c.op === 'statusBar.setStyle').map((c) => c.args[0]),
      [
        { style: 'light-content', backgroundColor: '#282c34' },
        { style: 'dark-content', backgroundColor: '#f3f4f6' },
        { style: 'auto' },
      ],
    );

    // Offline warm validation & clamping.
    await p.offline.reportWarm({
      uiVersion: 'abc123',
      assetManifestHash: '0123456789abcdef',
      schemaVersion: 2,
      assetCount: 10,
      decodedBytes: 4096,
    });
    await assert.rejects(() => p.offline.reportWarm({
      uiVersion: 'bad/ver',
      assetManifestHash: 'h1',
      schemaVersion: 1,
      assetCount: 1,
      decodedBytes: 1,
    }));
    await assert.rejects(() => p.offline.reportWarm({
      uiVersion: 'v1',
      assetManifestHash: 'h1',
      schemaVersion: 1,
      assetCount: 513,
      decodedBytes: 1,
    }));
    await p.offline.reportShellState({ status: 'ready', uiVersion: 'abc123' });
    await p.offline.reportShellState({ status: 'invalidate', reason: 'schema_changed' });
    p.offline.reportQueuedCount(-5);
    p.offline.reportQueuedCount(42.9);
    p.offline.reportQueuedCount(99_999);
    p.offline.reportQueuedCount(Number.NaN);
    const queued = fake.calls.filter((c) => c.op === 'offline.reportQueuedCount').map((c) => c.args[0]);
    assert.deepEqual(queued, [0, 42, 10_000]);

    // clearShellCache requires online + user activation.
    onLine = false;
    await assert.rejects(() => p.offline.clearShellCache(), (e: unknown) => (e as { code?: string }).code === 'online_required');
    onLine = true;
    active = false;
    await assert.rejects(() => p.offline.clearShellCache(), (e: unknown) => (e as { code?: string }).code === 'user_activation_required');
    active = true;
    await p.offline.clearShellCache();
    assert.equal(fake.calls.some((c) => c.op === 'offline.clearShellCache'), true);

    // Buffered deep links, memory warnings, incoming share sanitization, haptics, insets, switcher.
    const routes: DeepLinkRoute[] = [];
    p.lifecycle.onDeepLink((r) => routes.push(r));
    assert.deepEqual(routes, [{ view: 'chat', channel: 'imp::flywheel', thread: 'msg-1' }]);
    const memArgs: number[] = [];
    const unsubMem = p.lifecycle.onMemoryWarning((...args: unknown[]) => { memArgs.push(args.length); });
    for (const fn of fake.listeners.memoryWarning) fn('ignored');
    unsubMem();
    for (const fn of fake.listeners.memoryWarning) fn();
    assert.deepEqual(memArgs, [0]);
    const olderHost = createPlatformAdapter({
      host: { ...fake.host, lifecycle: {}, push: { getStatus: async () => 123 } },
      navigator: nav,
    });
    olderHost.lifecycle.onMemoryWarning(() => {})();
    assert.equal(await olderHost.push.getStatus(), 'unsupported');
    await assert.rejects(() => p.offline.reportShellState({ status: 42 } as unknown as { status: 'ready' }));
    await assert.rejects(() => p.offline.reportShellState({ status: 'failed', reason: 42 } as unknown as { status: 'failed' }));
    const shares: SharedPayload[] = [];
    p.share.onIncoming((s) => shares.push(s));
    for (const fn of fake.listeners.share) {
      fn({ text: 'note', url: 'javascript:bad', files: [{ name: 'a.png', mimeType: 'image/png', sizeBytes: 12, blobId: 'b1' }] });
    }
    assert.deepEqual(shares, [{ text: 'note', files: [{ name: 'a.png', mimeType: 'image/png', sizeBytes: 12, blobId: 'b1' }] }]);
    assert.deepEqual(p.insets.get(), { top: 47, right: 0, bottom: 34, left: 0, keyboard: 0 });
    p.haptics.trigger('success');
    p.openInstanceSwitcher();
    assert.equal(fake.calls.some((c) => c.op === 'openInstanceSwitcher'), true);

    // Missing capabilities gate warm & switcher cleanly, and hosts without lifecycle.v1
    // (such as embedded Demo Mode's impHostDemoCapabilities) fall back to DOM visibility/network events.
    const limited = makeFakeHost(['auth.session_v1']);
    const demoEvents = new Map<string, Set<() => void>>();
    const demoDoc = {
      visibilityState: 'visible',
      addEventListener(type: string, fn: () => void) {
        let s = demoEvents.get(type);
        if (!s) { s = new Set(); demoEvents.set(type, s); }
        s.add(fn);
      },
      removeEventListener(type: string, fn: () => void) { demoEvents.get(type)?.delete(fn); },
    } as unknown as Document;
    const winEvents = new Map<string, Set<() => void>>();
    const demoWin = {
      addEventListener(type: string, fn: () => void) {
        let s = winEvents.get(type);
        if (!s) { s = new Set(); winEvents.set(type, s); }
        s.add(fn);
      },
      removeEventListener(type: string, fn: () => void) { winEvents.get(type)?.delete(fn); },
    } as unknown as Window;
    const lp = createPlatformAdapter({ host: limited.host, navigator: nav, document: demoDoc, window: demoWin });
    lp.openInstanceSwitcher();
    lp.statusBar.setStyle({ style: 'light-content', backgroundColor: '#282c34' });
    await lp.offline.reportShellState({ status: 'ready', uiVersion: 'v1' });
    assert.deepEqual(lp.insets.get(), { top: 0, right: 0, bottom: 0, left: 0, keyboard: 0 });
    assert.equal(limited.calls.length, 0);

    // Native hosts without ImpHost.share fall back to gesture-gated navigator.share; legacy hosts still use ImpHost.share.out.
    const { share: _legacyShare, ...hostWithoutShare } = fake.host;
    const webShared: unknown[] = [];
    let shareActive = true;
    const shareNav = {
      get userActivation() { return { isActive: shareActive }; },
      share: async (item: unknown) => { webShared.push(item); },
    } as unknown as Navigator;
    const noShareAdapter = createPlatformAdapter({ host: Object.freeze(hostWithoutShare), navigator: shareNav });
    assert.equal(await noShareAdapter.share.out({ title: 'Doc', url: 'https://example.org/doc' }), true);
    assert.deepEqual(webShared, [{ title: 'Doc', url: 'https://example.org/doc' }]);
    assert.equal(await noShareAdapter.share.out({ url: 'javascript:alert(1)' }), false);
    shareActive = false;
    assert.equal(await noShareAdapter.share.out({ text: 'blocked' }), false);
    assert.equal(webShared.length, 1);
    const noNavShare = createPlatformAdapter({ host: Object.freeze(hostWithoutShare), navigator: { userActivation: { isActive: true } } as unknown as Navigator });
    assert.equal(await noNavShare.share.out({ text: 'none' }), false);
    shareActive = true;
    const legacyShareAdapter = createPlatformAdapter({ host: fake.host, navigator: shareNav });
    assert.equal(await legacyShareAdapter.share.out({ text: 'via-host' }), true);
    assert.equal(webShared.length, 1);
    let paused = 0;
    let resumed = 0;
    const netStates: boolean[] = [];
    const offPause = lp.lifecycle.onPause(() => { paused += 1; });
    const offResume = lp.lifecycle.onResume(() => { resumed += 1; });
    const offNet = lp.lifecycle.onNetworkChange((on) => netStates.push(on));
    (demoDoc as unknown as { visibilityState: string }).visibilityState = 'hidden';
    for (const fn of demoEvents.get('visibilitychange') ?? []) fn();
    (demoDoc as unknown as { visibilityState: string }).visibilityState = 'visible';
    for (const fn of demoEvents.get('visibilitychange') ?? []) fn();
    for (const fn of winEvents.get('offline') ?? []) fn();
    for (const fn of winEvents.get('online') ?? []) fn();
    assert.equal(paused, 1);
    assert.equal(resumed, 1);
    assert.deepEqual(netStates, [false, true]);
    offPause(); offResume(); offNet();

    // shell_boot native failure helper maps reasons cleanly and ignores non-warm hosts.
    assert.equal(reportNativeShellFailed('no_session', 'v1', fake.host), true);
    assert.equal(reportNativeShellFailed('version_mismatch', 'v1', fake.host), true);
    assert.equal(reportNativeShellFailed('import_failed', 'v1', fake.host), true);
    assert.equal(reportNativeShellFailed('no_session', 'v1', limited.host), false);
    const failedStates = fake.calls
      .filter((c) => c.op === 'offline.reportShellState')
      .map((c) => c.args[0] as { status: string; reason?: string })
      .filter((s) => s.status === 'failed');
    assert.deepEqual(failedStates.map((s) => s.reason), ['no_session', 'version_mismatch', 'missing_asset']);
  });

  it('selects adaptive background/push tiers across native ImpHost, PWA, browser, iOS Safari, and sandboxed subframes', async () => {
    // 1. Native ImpHost with push + background capabilities routes badge, staged deltas, and outbox handoff natively
    //    and strictly suppresses competing Web Push / SW sync.
    const stagedListeners = new Set<(x: unknown) => void>();
    const bgCalls: Array<{ op: string; args: unknown[] }> = [];
    const rawDelta = {
      v: 1,
      instanceId: 'inst_1',
      principalHash: 'ph_1',
      storeId: 'default',
      storeUid: 'uid_1',
      schemaVersion: 2,
      sinceSeq: 10,
      headSeq: 14,
      eventsFloorSeq: 1,
      resyncRequired: false,
      badges: { unread: 2, mentions: 1, waiting: 1, decide: 0 },
      messages: [{ id: 'msg-14', channel: 'main', author: 'agent:lead', body: 'Done', seq: 14, created_at: 1000 }],
      threads: [],
      inbox: [],
      brief: [],
    };
    const fake = makeFakeHost([
      'auth.session_v1',
      'push.relay_e2ee_v1',
      'push.relay_wake_v1',
      'background.v1',
    ]);
    const nativeHost = Object.freeze({
      ...fake.host,
      push: {
        getStatus: async () => 'granted',
        enable: async (mode: string) => { bgCalls.push({ op: 'push.enable', args: [mode] }); return true; },
        disable: async () => { bgCalls.push({ op: 'push.disable', args: [] }); },
      },
      background: {
        setBadge: async (n: number) => { bgCalls.push({ op: 'background.setBadge', args: [n] }); return true; },
        clearBadge: async () => { bgCalls.push({ op: 'background.clearBadge', args: [] }); return true; },
        drainStagedDeltas: async () => {
          bgCalls.push({ op: 'background.drainStagedDeltas', args: [] });
          return [
            rawDelta,
            { bad: true },
            { ...rawDelta, headSeq: -1 },
            { ...rawDelta, principalHash: '' },
            { ...rawDelta, principalHash: '   ' },
          ];
        },
        onStagedDelta: (fn: (x: unknown) => void) => {
          stagedListeners.add(fn);
          return () => { stagedListeners.delete(fn); };
        },
        handoffOutbox: async (items: unknown[]) => {
          bgCalls.push({ op: 'background.handoffOutbox', args: [items] });
          return true;
        },
        clearStagedDeltas: async () => { bgCalls.push({ op: 'background.clearStagedDeltas', args: [] }); },
      },
    });
    const np = createPlatformAdapter({ host: nativeHost, window: null, document: null, navigator: null });
    const nCaps: BackgroundCapabilities = detectBackgroundCapabilities(np);
    assert.equal(nCaps.surface, 'native');
    assert.equal(nCaps.tier, 'native');
    assert.equal(nCaps.nativePush, true);
    assert.equal(nCaps.nativeBackground, true);
    assert.equal(nCaps.suppressedWebPush, true);
    assert.equal(nCaps.backgroundSync, false);
    assert.equal(await np.push.getStatus(), 'granted');
    assert.equal(await np.push.enable('e2ee'), true);
    assert.equal(await np.background.setBadge(42.9), true);
    assert.equal(await np.background.clearBadge(), true);
    const drained = await np.background.drainStagedDeltas();
    assert.equal(drained.length, 1);
    assert.equal(drained[0]!.headSeq, 14);
    assert.equal(drained[0]!.badges.unread, 2);
    const liveDeltas: StagedDeltaRecord[] = [];
    const offDelta = np.background.onStagedDelta((d) => liveDeltas.push(d));
    for (const fn of stagedListeners) {
      fn(rawDelta);
      fn({ v: 1, instanceId: '', storeId: 'default', headSeq: 1 });
    }
    offDelta();
    assert.equal(liveDeltas.length, 1);
    assert.equal(await np.background.handoffOutbox([
      { clientOpId: 'op-1', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 100 },
      { clientOpId: 'bad id!', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 100 },
    ]), true);
    await np.background.clearStagedDeltas();
    const handoffCall = bgCalls.find((c) => c.op === 'background.handoffOutbox');
    assert.equal((handoffCall?.args[0] as unknown[]).length, 1);
    assert.equal(bgCalls.some((c) => c.op === 'background.setBadge' && c.args[0] === 42), true);
    assert.equal(bgCalls.some((c) => c.op === 'background.clearBadge'), true);
    assert.equal(bgCalls.some((c) => c.op === 'background.clearStagedDeltas'), true);

    // 1b. Granular background.delta_v1 and background.outbox_v1 gate their respective bridge ops.
    const deltaOnly = createPlatformAdapter({
      host: Object.freeze({
        ...nativeHost,
        capabilities: new Set(['background.delta_v1']),
        background: {
          ...nativeHost.background,
          drainStagedDeltas: async () => [{
            ...rawDelta, next_since: 12, has_more: true, truncated: true,
            badges: { unread: 2, mentions: 1, waiting: 2, decide: 1, needs_you: 2 },
          }],
        },
      }),
      window: null, document: null, navigator: null,
    });
    const dOnly = await deltaOnly.background.drainStagedDeltas();
    assert.equal(dOnly.length, 1);
    assert.equal(dOnly[0]!.hasMore, true);
    assert.equal(dOnly[0]!.truncated, true);
    assert.equal(dOnly[0]!.nextSince, 12);
    assert.equal(dOnly[0]!.badges.needsYou, 2);
    assert.equal(await deltaOnly.background.handoffOutbox([
      { clientOpId: 'op-d', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 1 },
    ]), false);

    const outboxOnly = createPlatformAdapter({
      host: Object.freeze({ ...nativeHost, capabilities: new Set(['background.outbox_v1']) }),
      window: null, document: null, navigator: null,
    });
    assert.deepEqual(await outboxOnly.background.drainStagedDeltas(), []);
    assert.equal(await outboxOnly.background.handoffOutbox([
      { clientOpId: 'op-o', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 1 },
    ]), true);

    // 2. Installed PWA with PushManager + Badging + Sync + PeriodicSync.
    let badgeSet: number | null = null;
    let badgeCleared = 0;
    const pwaWin = {
      origin: 'https://imp.example.test',
      PushManager: function PushManager() {},
      Notification: { permission: 'default' },
      matchMedia: (q: string) => ({ matches: q.includes('standalone') }),
    } as unknown as Window;
    (pwaWin as unknown as Record<string, unknown>)['top'] = pwaWin;
    const pwaNav = {
      userAgent: 'Mozilla/5.0 Chrome/130.0.0.0',
      serviceWorker: {},
      setAppBadge: async (n?: number) => { badgeSet = n ?? 0; },
      clearAppBadge: async () => { badgeCleared += 1; },
    } as unknown as Navigator;
    const pwaReg = {
      pushManager: {},
      sync: { register: async () => {} },
      periodicSync: { register: async () => {} },
    } as unknown as ServiceWorkerRegistration;
    const wp = createPlatformAdapter({ host: null, window: pwaWin, document: null, navigator: pwaNav });
    const pwaCaps = detectBackgroundCapabilities(wp, { window: pwaWin, navigator: pwaNav, serviceWorkerRegistration: pwaReg });
    assert.equal(pwaCaps.surface, 'pwa');
    assert.equal(pwaCaps.tier, 'webpush');
    assert.equal(pwaCaps.pushSupported, true);
    assert.equal(pwaCaps.badging, true);
    assert.equal(pwaCaps.backgroundSync, true);
    assert.equal(pwaCaps.periodicSync, true);
    assert.equal(pwaCaps.suppressedWebPush, false);
    assert.equal(await wp.background.setBadge(7), true);
    assert.equal(badgeSet, 7);
    assert.equal(await wp.background.clearBadge(), true);
    assert.equal(badgeCleared, 1);

    // 3. iOS non-installed Safari (no PushManager in tab) -> honest ios-install-required guidance.
    const iosWin = {
      origin: 'https://imp.example.test',
      matchMedia: () => ({ matches: false }),
    } as unknown as Window;
    (iosWin as unknown as Record<string, unknown>)['top'] = iosWin;
    const iosNav = {
      userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile/15E148 Safari/604.1',
      serviceWorker: {},
    } as unknown as Navigator;
    const iosAdapter = createPlatformAdapter({ host: null, window: iosWin, document: null, navigator: iosNav });
    const iosCaps = detectBackgroundCapabilities(iosAdapter, { window: iosWin, navigator: iosNav });
    assert.equal(iosCaps.surface, 'browser');
    assert.equal(iosCaps.tier, 'ios-install-required');
    assert.equal(iosCaps.requiresInstall, true);
    assert.equal(iosCaps.pushSupported, false);

    // 4. Sandboxed <imp-frame> / subframe strictly withholds all push & background APIs.
    const frameWin = {
      origin: 'null',
      top: {},
      PushManager: function PushManager() {},
      Notification: { permission: 'granted' },
    } as unknown as Window;
    const frameNav = {
      serviceWorker: {},
      setAppBadge: async () => { throw new Error('must not be called in subframe'); },
      clearAppBadge: async () => { throw new Error('must not be called in subframe'); },
    } as unknown as Navigator;
    const fp = createPlatformAdapter({ host: nativeHost, window: frameWin, document: null, navigator: frameNav });
    assert.equal(fp.kind, 'web');
    const frameCaps = detectBackgroundCapabilities(fp, { window: frameWin, navigator: frameNav, serviceWorkerRegistration: pwaReg });
    assert.equal(frameCaps.surface, 'frame');
    assert.equal(frameCaps.tier, 'unsupported');
    assert.equal(frameCaps.pushSupported, false);
    assert.equal(frameCaps.badging, false);
    assert.equal(frameCaps.backgroundSync, false);
    assert.equal(frameCaps.periodicSync, false);
    assert.equal(frameCaps.suppressedWebPush, true);
    assert.equal(await fp.background.setBadge(3), false);
    assert.equal(await fp.background.clearBadge(), false);
    assert.deepEqual(await fp.background.drainStagedDeltas(), []);
    assert.deepEqual(await fp.background.drainOutboxReceipts(), []);
    assert.equal(await fp.background.handoffOutbox([
      { clientOpId: 'op-frame', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 1, ops: [{ DeleteNode: { id: 'n1' } }] },
    ]), false);
    let frameRcptCalls = 0;
    const offFrameRcpt = fp.background.onOutboxReceipts(() => { frameRcptCalls += 1; });
    offFrameRcpt();
    assert.equal(frameRcptCalls, 0);
  });

  it('forwards eligible outbox payloads within 64 KiB, downgrades one-way/oversized/tainted ops to hints, and adapts drainOutboxReceipts/onOutboxReceipts (incl. N-1 hosts)', async () => {
    const handoffBatches: unknown[][] = [];
    const rcptListeners = new Set<(x: unknown) => void>();
    const rcptPages: unknown[][] = [
      [
        { clientOpId: 'op-ack', storeId: 'default', kind: 'commit', status: 'acked', deduped: true, seq: 42, httpStatus: 200, settledAtMs: 1000 },
        { clientOpId: 'op-cf', storeId: 'default', kind: 'commit', status: 'conflict', deduped: false, httpStatus: 409, settledAtMs: 1001 },
        { clientOpId: 'op-fail', storeId: 'default', kind: 'commit', status: 'failed', deduped: false, httpStatus: 200, settledAtMs: 1002 },
        { clientOpId: 'op-unk', storeId: 'default', kind: 'commit', status: 'unknown', deduped: false, settledAtMs: 1003 },
        { clientOpId: 'op-nf', storeId: 'default', kind: 'commit', status: 'not_found', deduped: false, httpStatus: 404, settledAtMs: 1004 },
        { clientOpId: 'op-blob', storeId: 'default', kind: 'blob.upload', status: 'acked', deduped: false, blobId: 'a'.repeat(64), httpStatus: 201, settledAtMs: 1005 },
        // Malformed / invalid receipts must be dropped fail-closed.
        { clientOpId: 'bad id!', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, settledAtMs: 1006 },
        { clientOpId: 'op-bad-st', storeId: 'default', kind: 'commit', status: 'bogus', deduped: false, settledAtMs: 1007 },
        { clientOpId: 'op-no-ts', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, settledAtMs: -1 },
      ],
    ];
    const fake = makeFakeHost(['background.outbox_v1']);
    const host = Object.freeze({
      ...fake.host,
      background: {
        handoffOutbox: async (items: unknown[]) => {
          handoffBatches.push(items);
          return true;
        },
        drainOutboxReceipts: async () => rcptPages.shift() ?? [],
        onOutboxReceipts: (fn: (x: unknown) => void) => {
          rcptListeners.add(fn);
          return () => { rcptListeners.delete(fn); };
        },
      },
    });
    const np = createPlatformAdapter({ host, window: null, document: null, navigator: null });

    // Eligible commit + blob payloads pass through; one-way, oversized (> 64 KiB), and tainted (Tier-1/proto/deep) downgrade to probe-only hints.
    let deep: Record<string, unknown> = { leaf: 1 };
    for (let i = 0; i < 16; i += 1) deep = { nested: deep };
    const oversizedText = 'x'.repeat(70_000);
    const ok = await np.background.handoffOutbox([
      {
        clientOpId: 'op-commit', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 10, needsProbe: true,
        preconditions: [{ NodeVersion: { id: 'n1', expected: 1 } }],
        ops: [{ PatchNode: { id: 'n1', patch: { title: 'hi' } } }],
      },
      {
        clientOpId: 'op-blob', storeId: 'default', door: 'two-way', kind: 'blob.upload', createdAt: 11,
        blobBase64: 'aGVsbG8=', mimeType: 'text/plain', filename: 'note.txt', blobId: 'b'.repeat(64),
      },
      {
        clientOpId: 'op-oneway', storeId: 'default', door: 'one-way', kind: 'commit', createdAt: 12, needsProbe: true,
        ops: [{ DeleteNode: { id: 'n2' } }],
      },
      {
        clientOpId: 'op-big', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 13,
        ops: [{ PutNode: { id: 'n3', body: { text: oversizedText } } }],
      },
      {
        clientOpId: 'op-tainted', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 14,
        ops: [{ PutNode: { id: 'n4', body: { access_token: 'secret' } } }],
      },
      {
        clientOpId: 'op-tainted-dev', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 14,
        ops: [{ PutNode: { id: 'n4b', body: { imp_ui_device: 'secret' } } }],
      },
      {
        clientOpId: 'op-tainted-hs', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 14,
        ops: [{ PutNode: { id: 'n4c', body: { '__Host-imp_ui_session': 'secret' } } }],
      },
      {
        clientOpId: 'op-tainted-hd', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 14,
        ops: [{ PutNode: { id: 'n4d', body: { '__Host-imp_ui_device': 'secret' } } }],
      },
      {
        clientOpId: 'op-deep', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 15,
        ops: [{ PutNode: { id: 'n5', body: deep } }],
      },
    ]);
    assert.equal(ok, true);
    const flat = handoffBatches.flat() as Array<Record<string, unknown>>;
    assert.equal(flat.length, 9);
    const byId = new Map(flat.map((x) => [String(x['clientOpId']), x]));
    assert.equal(Array.isArray(byId.get('op-commit')?.['ops']), true);
    assert.equal(byId.get('op-commit')?.['needsProbe'], true);
    assert.equal(byId.get('op-blob')?.['blobBase64'], 'aGVsbG8=');
    assert.equal(byId.get('op-blob')?.['mimeType'], 'text/plain');
    assert.equal(byId.get('op-blob')?.['filename'], 'note.txt');
    assert.equal('ops' in byId.get('op-oneway')!, false, 'one-way op must never carry raw payload');
    assert.equal(byId.get('op-oneway')?.['needsProbe'], true);
    assert.equal('ops' in byId.get('op-big')!, false, 'oversized op must downgrade to probe-only hint');
    for (const id of ['op-tainted', 'op-tainted-dev', 'op-tainted-hs', 'op-tainted-hd']) {
      assert.equal('ops' in byId.get(id)!, false, `${id} must downgrade to probe-only hint`);
    }
    assert.equal('ops' in byId.get('op-deep')!, false, 'depth>16 op must downgrade to probe-only hint');

    // Multi-item batch exceeding 64 KiB splits across multiple calls so each envelope stays <= 64 KiB.
    handoffBatches.length = 0;
    const chunkText = 'y'.repeat(35_000);
    assert.equal(await np.background.handoffOutbox([
      { clientOpId: 'op-c1', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 20, ops: [{ PutNode: { id: 'c1', body: { text: chunkText } } }] },
      { clientOpId: 'op-c2', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 21, ops: [{ PutNode: { id: 'c2', body: { text: chunkText } } }] },
    ]), true);
    assert.equal(handoffBatches.length, 2, 'two 35 KiB items must split into 2 <=64 KiB bridge calls');

    // drainOutboxReceipts & onOutboxReceipts normalize all 5 valid statuses and drop malformed items.
    const drained = await np.background.drainOutboxReceipts();
    assert.deepEqual(drained.map((r) => [r.clientOpId, r.status]), [
      ['op-ack', 'acked'],
      ['op-cf', 'conflict'],
      ['op-fail', 'failed'],
      ['op-unk', 'unknown'],
      ['op-nf', 'not_found'],
      ['op-blob', 'acked'],
    ]);
    assert.equal(drained[0]!.deduped, true);
    assert.equal(drained[0]!.seq, 42);
    assert.equal(drained[5]!.blobId, 'a'.repeat(64));

    const pushed: unknown[] = [];
    const offRcpts = np.background.onOutboxReceipts((list) => pushed.push(list));
    for (const fn of rcptListeners) {
      fn([{ clientOpId: 'op-live', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 50, settledAtMs: 2000 }]);
      fn([{ clientOpId: 'bad!', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, settledAtMs: 2001 }]);
    }
    offRcpts();
    assert.equal(pushed.length, 1);

    // Older N-1 native ImpHost lacking drainOutboxReceipts/onOutboxReceipts degrades cleanly.
    const nMinus1 = createPlatformAdapter({
      host: Object.freeze({
        ...fake.host,
        background: { handoffOutbox: async () => true },
      }),
      window: null, document: null, navigator: null,
    });
    assert.deepEqual(await nMinus1.background.drainOutboxReceipts(), []);
    const offOld = nMinus1.background.onOutboxReceipts(() => { throw new Error('must not fire'); });
    offOld();

    // Capability gating: background.delta_v1-only withholds drainOutboxReceipts/onOutboxReceipts.
    const deltaOnly = createPlatformAdapter({
      host: Object.freeze({
        ...host,
        capabilities: new Set(['background.delta_v1']),
      }),
      window: null, document: null, navigator: null,
    });
    assert.deepEqual(await deltaOnly.background.drainOutboxReceipts(), []);
  });

  it('normalizes Option B StagedDeltaRecord extensions (camel/snake, <=256 KiB UTF-8 stagedSyncJson) while preserving N-1 legacy records', () => {
    const base = {
      v: 1,
      instance_id: 'inst_1',
      principal_hash: 'ph_1',
      store_id: 'default',
      store_uid: 'uid_1',
      schema_version: 2,
      since_seq: 10,
      head_seq: 20,
      events_floor_seq: 1,
      resync_required: false,
      badges: { unread: 2, mentions: 1, waiting: 0, decide: 0 },
      messages: [],
      threads: [],
      inbox: [],
      brief: [],
    };
    // N-1 legacy record without events/fences/stagedSyncJson normalizes unchanged.
    const legacy = normalizeStagedDelta(base);
    assert.ok(legacy);
    assert.equal('events' in legacy, false);
    assert.equal('revEpoch' in legacy, false);
    assert.equal('aclEpoch' in legacy, false);
    assert.equal('viewerScope' in legacy, false);
    assert.equal('stagedSyncJson' in legacy, false);

    // Snake_case and camelCase Option B fields normalize cleanly, capping events to 100 objects.
    const syncJson = JSON.stringify({ v: 1, eventsPage: { head_seq: 20, events: [] } });
    const events120 = Array.from({ length: 120 }, (_, i) => ({ seq: i + 1, kind: 'node.put' }));
    const snake = normalizeStagedDelta({
      ...base,
      rev_epoch: ' ep_abc ',
      acl_epoch: 7,
      viewer_scope: ' vs_alice ',
      events: [...events120, 'bad-non-obj', null],
      staged_sync_json: syncJson,
    });
    assert.ok(snake);
    assert.equal(snake.revEpoch, 'ep_abc');
    assert.equal(snake.aclEpoch, 7);
    assert.equal(snake.viewerScope, 'vs_alice');
    assert.equal(snake.events?.length, 100);
    assert.equal(snake.stagedSyncJson, syncJson);

    const camel = normalizeStagedDelta({
      ...base,
      revEpoch: 'ep_camel',
      aclEpoch: 0,
      viewerScope: 'vs_bob',
      stagedSyncJson: syncJson,
    });
    assert.ok(camel);
    assert.equal(camel.revEpoch, 'ep_camel');
    assert.equal(camel.aclEpoch, 0);
    assert.equal(camel.viewerScope, 'vs_bob');
    assert.equal(camel.stagedSyncJson, syncJson);

    // Oversized stagedSyncJson (> 262,144 ASCII chars or > 262,144 UTF-8 multi-byte bytes) or blank is
    // stripped without discarding the valid base StagedDeltaRecord.
    const overAscii = normalizeStagedDelta({ ...base, staged_sync_json: 'a'.repeat(262_145) });
    assert.ok(overAscii);
    assert.equal(overAscii.headSeq, 20);
    assert.equal(overAscii.stagedSyncJson, undefined);

    // 100,000 3-byte UTF-8 chars = 300,000 bytes (> 262,144 B) even though .length <= 262,144.
    const overUtf8 = normalizeStagedDelta({ ...base, stagedSyncJson: '\u2603'.repeat(100_000) });
    assert.ok(overUtf8);
    assert.equal(overUtf8.headSeq, 20);
    assert.equal(overUtf8.stagedSyncJson, undefined);

    const blankSync = normalizeStagedDelta({ ...base, stagedSyncJson: '   ' });
    assert.ok(blankSync);
    assert.equal(blankSync.stagedSyncJson, undefined);

    const badAcl = normalizeStagedDelta({ ...base, acl_epoch: -1 });
    assert.ok(badAcl);
    assert.equal(badAcl.aclEpoch, undefined);
  });

  it('validates deep-link route.store strictly and never widens clearStagedDeltas to a full-pairing wipe', async () => {
    const invalidStores: readonly unknown[] = [
      '', '   ', 'all', 'ALL', 'Team-Core', ' team-core ', '../x', '.a', '-a', 'a'.repeat(65), 123, {}, [],
    ];
    const validStores = ['team-core', 'default', 'a', 'a.b_c-1', 'a'.repeat(64)] as const;
    for (const s of validStores) assert.equal(isValidSpaceId(s), true, `expected valid: ${s}`);
    for (const s of [null, undefined, ...invalidStores]) assert.equal(isValidSpaceId(s), false, `expected invalid: ${JSON.stringify(s)}`);

    const fake = makeFakeHost(['lifecycle.v1', 'background.delta_v1']);
    const clearCalls: unknown[][] = [];
    const host = Object.freeze({
      ...fake.host,
      background: {
        clearStagedDeltas: async (...args: unknown[]) => { clearCalls.push(args); },
      },
    });
    const p = createPlatformAdapter({ host, window: null, document: null, navigator: null });
    const routes: DeepLinkRoute[] = [];
    p.lifecycle.onDeepLink((r) => routes.push(r));
    const emit = (r: unknown): void => { for (const fn of fake.listeners.deepLink) fn(r); };

    emit({ view: 'chat', store: undefined });
    emit({ view: 'tasks', store: null, channel: 'ops' });
    for (const store of validStores) {
      emit({ view: 'chat', store, channel: 'main', thread: 't-1' });
    }
    for (const store of invalidStores) {
      emit({ view: 'chat', store, channel: 'main', thread: 't-bad' });
    }

    assert.equal(routes.length, 2 + validStores.length);
    assert.deepEqual(routes[0], { view: 'chat' });
    assert.equal('store' in routes[0]!, false);
    assert.deepEqual(routes[1], { view: 'tasks', channel: 'ops' });
    assert.equal('store' in routes[1]!, false);
    validStores.forEach((store, i) => {
      assert.deepEqual(routes[2 + i], { view: 'chat', store, channel: 'main', thread: 't-1' });
      assert.equal(Object.isFrozen(routes[2 + i]), true);
    });

    await p.background.clearStagedDeltas();
    await p.background.clearStagedDeltas(undefined);
    await p.background.clearStagedDeltas('team-core');
    await p.background.clearStagedDeltas('default');
    await p.background.clearStagedDeltas('a.b_c-1');
    for (const bad of [null, ...invalidStores, true, () => 'team-core']) {
      await p.background.clearStagedDeltas(bad as unknown as string);
    }
    assert.deepEqual(clearCalls, [[], [], ['team-core'], ['default'], ['a.b_c-1']]);

    // Missing background.delta_v1 / background.v1 makes 0 host calls.
    const noCapCalls: unknown[][] = [];
    const noCap = createPlatformAdapter({
      host: Object.freeze({
        ...fake.host,
        capabilities: new Set(['background.outbox_v1']),
        background: { clearStagedDeltas: async (...args: unknown[]) => { noCapCalls.push(args); } },
      }),
      window: null, document: null, navigator: null,
    });
    await noCap.background.clearStagedDeltas();
    await noCap.background.clearStagedDeltas('team-core');
    assert.deepEqual(noCapCalls, []);

    // Subframe makes 0 host calls.
    const frameCalls: unknown[][] = [];
    const frameWin = { top: {}, origin: 'https://imp.example.test' } as unknown as Window;
    const fp = createPlatformAdapter({
      host: Object.freeze({
        ...fake.host,
        background: { clearStagedDeltas: async (...args: unknown[]) => { frameCalls.push(args); } },
      }),
      window: frameWin, document: null, navigator: null,
    });
    await fp.background.clearStagedDeltas();
    await fp.background.clearStagedDeltas('team-core');
    assert.deepEqual(frameCalls, []);
  });

  it('classifies iOS/iPadOS, mobile, and WebView navigators via shared helpers', () => {
    const ipad = { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 5 };
    const mac = { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 0 };
    const iphone = { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)' };
    const android = { userAgent: 'Mozilla/5.0 (Linux; Android 15; Pixel 9) Mobile' };
    const wv = { userAgent: 'Mozilla/5.0 (Linux; Android 15; wv)' };
    assert.equal(isIosNavigator(ipad), true);
    assert.equal(isIosNavigator(iphone), true);
    assert.equal(isIosNavigator(mac), false);
    assert.equal(isIosNavigator(android), false);
    assert.equal(isIosNavigator(null), false);
    assert.equal(isWebViewNavigator(wv), true);
    assert.equal(isWebViewNavigator({ userAgent: 'Capacitor/6' }), true);
    assert.equal(isWebViewNavigator(android), false);
    assert.equal(isMobileNavigator(ipad), true);
    assert.equal(isMobileNavigator(iphone), true);
    assert.equal(isMobileNavigator(android), true);
    assert.equal(isMobileNavigator(wv), true);
    assert.equal(isMobileNavigator({ userAgent: '', userAgentData: { mobile: true } }), true);
    assert.equal(isMobileNavigator(mac), false);
    assert.equal(isMobileNavigator(undefined), false);
  });
});
