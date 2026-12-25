// Deterministic unit tests for ui/core/host/platform.ts (web defaults & imp-host-v1 bridge)
// and ui/shell/shell_boot.ts native failure reporting (specs/mobile-native.md §4.4).

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  type DeepLinkRoute,
  type SafeInsets,
  type SharedPayload,
  createPlatformAdapter,
  validateExternalUrl,
} from '../core/host/dist/platform.js';
import { createImpClient } from '../core/host/dist/client.js';
import { reportNativeShellFailed } from '../dist/shell_boot.js';

function makeFakeHost(caps: readonly string[] = [
  'auth.session_v1',
  'share.out_v1',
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

describe('PlatformAdapter (ui/core/host/platform.ts)', () => {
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
    assert.equal(limited.calls.length, 0);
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
});
