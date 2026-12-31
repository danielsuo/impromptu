// Deterministic unit tests for packages/workbench/ui/ios_shell_warm.ts and native Zone B wiring
// (specs/mobile-native.md; specs/offline.md).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import vm from 'node:vm';
import type { SafeInsets, SessionState, ShellStateReport, WarmPolicy, WarmReport } from '@imp/core/host/platform';
import type { DeepLinkPatch, TimerHandle, WarmManifest } from '../ios_shell_warm';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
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

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [platformMod, clientMod, idbMod, storeMod, warmMod, ocMod, shellMod, settingsMod] = await Promise.all([
  import('@imp/core/host/platform'),
  import('@imp/core/host/client'),
  import('@imp/core/idb'),
  import('@imp/core/host/store'),
  import('../ios_shell_warm.ts'),
  import('../offline_cache.ts'),
  import('../shell.ts'),
  import('../settings.ts'),
]);

const ORIGIN = 'https://box.example.ts.net';
const BASE = '/imp';
const INST = 'inst_abc123';
const HASH1 = '1111111111111111';
const HASH2 = '2222222222222222';
const HASH3 = '3333333333333333';

function makeClock(start = 1_000_000) {
  let t = start;
  let seq = 1;
  const timers = new Map<number, { at: number; fn: () => void }>();
  return {
    now: () => t,
    setTimer: (fn: () => void, ms: number): TimerHandle => {
      const id = seq++;
      timers.set(id, { at: t + Math.max(0, ms), fn });
      return id as unknown as TimerHandle;
    },
    clearTimer: (h: TimerHandle): void => {
      timers.delete(h as unknown as number);
    },
    pendingDelays: (): number[] => [...timers.values()].map((x) => x.at - t).sort((a, b) => a - b),
    async advance(ms: number): Promise<void> {
      const target = t + ms;
      while (true) {
        let nextId: number | null = null;
        let nextAt = Infinity;
        for (const [id, item] of timers) {
          if (item.at <= target && item.at < nextAt) {
            nextId = id;
            nextAt = item.at;
          }
        }
        if (nextId === null) break;
        const item = timers.get(nextId)!;
        timers.delete(nextId);
        t = item.at;
        item.fn();
        await flushMicrotasks();
      }
      t = target;
      await flushMicrotasks();
    },
  };
}

async function flushMicrotasks(rounds = 8): Promise<void> {
  for (let i = 0; i < rounds; i++) await Promise.resolve();
}

function makeFakeNative(initialPolicy?: Partial<WarmPolicy>) {
  let policy: WarmPolicy = {
    warmedUiVersion: null,
    warmedSchemaVersion: null,
    warmedAtMs: null,
    needsRewarm: false,
    isExpensive: false,
    isConstrained: false,
    lowStorage: false,
    ...initialPolicy,
  };
  let session: SessionState = { authenticated: true, expiresAtMs: 9_000_000, deviceId: 'dev_1' };
  let insets: SafeInsets = { top: 44, right: 0, bottom: 34, left: 0, keyboard: 0 };
  let refreshFn: () => Promise<boolean> = async () => true;
  let reportWarmFail: Error | null = null;
  let onReportWarm: ((r: WarmReport) => void) | null = null;
  const warmReports: WarmReport[] = [];
  const shellStates: ShellStateReport[] = [];
  const queuedCounts: number[] = [];
  const events = {
    pause: new Set<() => void>(),
    resume: new Set<(x: { hiddenMs: number }) => void>(),
    network: new Set<(o: boolean) => void>(),
    deepLink: new Set<(r: unknown) => void>(),
    insets: new Set<(i: SafeInsets) => void>(),
  };
  let signOuts = 0;
  const host = {
    kind: 'ios',
    protocol: 'imp-host-v1',
    version: 1,
    bridgeVersion: 1,
    capabilities: new Set([
      'auth.session_v1',
      'haptics.v1',
      'lifecycle.v1',
      'insets.v1',
      'offline.shell_warm_v1',
      'switcher.v1',
    ]),
    auth: {
      getSessionState: async () => session,
      refreshSession: () => refreshFn(),
      signOut: async () => { signOuts += 1; },
    },
    lifecycle: {
      onPause: (fn: () => void) => { events.pause.add(fn); return () => events.pause.delete(fn); },
      onResume: (fn: (x: { hiddenMs: number }) => void) => { events.resume.add(fn); return () => events.resume.delete(fn); },
      onNetworkChange: (fn: (o: boolean) => void) => { events.network.add(fn); return () => events.network.delete(fn); },
      onDeepLink: (fn: (r: unknown) => void) => { events.deepLink.add(fn); return () => events.deepLink.delete(fn); },
    },
    insets: {
      get: () => insets,
      onChange: (fn: (i: SafeInsets) => void) => { events.insets.add(fn); return () => events.insets.delete(fn); },
    },
    offline: {
      getWarmPolicy: async () => ({ ...policy }),
      reportWarm: async (info: WarmReport) => {
        if (reportWarmFail) throw reportWarmFail;
        warmReports.push(info);
        onReportWarm?.(info);
        policy = {
          ...policy,
          warmedUiVersion: info.uiVersion,
          warmedSchemaVersion: info.schemaVersion,
          needsRewarm: false,
        };
      },
      reportShellState: async (st: ShellStateReport) => {
        shellStates.push(st);
        if (st.status === 'invalidate') {
          policy = { ...policy, warmedUiVersion: null, warmedSchemaVersion: null, warmedAtMs: null };
        } else if (st.status === 'needs_rewarm') {
          policy = { ...policy, needsRewarm: true };
        }
      },
      reportQueuedCount: (n: number) => { queuedCounts.push(n); },
      clearShellCache: async () => {
        policy = { ...policy, warmedUiVersion: null, warmedSchemaVersion: null, warmedAtMs: null };
      },
    },
    openExternal: async () => true,
    openInstanceSwitcher: () => {},
  };
  const platform = platformMod.createPlatformAdapter({
    host,
    navigator: { onLine: true, userActivation: { isActive: true } } as unknown as Navigator,
  });
  return {
    platform,
    get policy() { return policy; },
    setPolicy: (patch: Partial<WarmPolicy>) => { policy = { ...policy, ...patch }; },
    setSession: (s: SessionState) => { session = s; },
    setRefresh: (fn: () => Promise<boolean>) => { refreshFn = fn; },
    setReportWarmFail: (e: Error | null) => { reportWarmFail = e; },
    setOnReportWarm: (fn: ((r: WarmReport) => void) | null) => { onReportWarm = fn; },
    warmReports,
    shellStates,
    queuedCounts,
    get signOuts() { return signOuts; },
    emitPause: () => { for (const f of events.pause) f(); },
    emitResume: (hiddenMs = 1000) => { for (const f of events.resume) f({ hiddenMs }); },
    emitNetwork: (online: boolean) => { for (const f of events.network) f(online); },
    emitDeepLink: (r: unknown) => { for (const f of events.deepLink) f(r); },
    emitInsets: (i: SafeInsets) => { insets = i; for (const f of events.insets) f(i); },
  };
}

function makeManifest(ver: string, hash: string, extraUi: string[] = [], extraPlugin: string[] = []): WarmManifest {
  return {
    uiVersion: ver,
    assetManifestHash: hash,
    shellUrl: `${BASE}/shell.html`,
    uiAssets: [
      `${BASE}/assets/${hash}/ui/shell_boot.js`,
      `${BASE}/assets/${hash}/ui/bundle.css`,
      `${BASE}/manifest.webmanifest`,
      `${BASE}/api/plugins/widget.js`,
      `${BASE}/favicon.svg?v=logo1`,
      ...extraUi,
    ],
    enabled: [
      { name: 'workbench', assetUrls: [`${BASE}/plugin-assets/workbench/${hash}/ui/dist/boot.js`] },
      {
        name: 'swarm',
        assetUrls: [
          `${BASE}/plugin-assets/swarm/${hash}/ui/dist/index.js`,
          `${BASE}/plugin-assets/swarm/unhashed/widget.js`,
          ...extraPlugin,
        ],
      },
    ],
  };
}

function makeShellHtml(inst = INST, ver = 'v2', hash = HASH2): string {
  return `<!doctype html><html><head>
    <meta charset="utf-8">
    <meta name="imp-instance-id" content="${inst}">
    <meta name="imp-ui-build-id" content="${ver}">
    <meta name="imp-asset-manifest" content="${hash}">
    <meta name="imp-static-shell" content="1">
  </head><body><div id="imp-root"></div></body></html>`;
}

function okRes(body: string | Uint8Array, contentType: string, headers: Record<string, string> = {}): Response {
  return new Response(body, {
    status: 200,
    headers: {
      'content-type': contentType,
      'cache-control': 'public, max-age=31536000, immutable',
      ...headers,
    },
  });
}

function sizedRes(byteLength: number, contentType = 'text/javascript', headers: Record<string, string> = {}): Response {
  const h = new Headers({
    'content-type': contentType,
    'cache-control': 'public, max-age=31536000, immutable',
    ...headers,
  });
  return {
    status: 200,
    ok: true,
    redirected: false,
    type: 'basic',
    headers: h,
    body: null,
    arrayBuffer: async () => ({ byteLength } as ArrayBuffer),
  } as unknown as Response;
}

function makeMemStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() { return m.size; },
    clear: () => m.clear(),
    getItem: (k) => m.get(k) ?? null,
    key: (i) => [...m.keys()][i] ?? null,
    removeItem: (k) => { m.delete(k); },
    setItem: (k, v) => { m.set(k, String(v)); },
  };
}

function makeCache(now: () => number) {
  const idb = idbMod.createIdbStorage({
    instanceId: INST,
    principalHash: 'a'.repeat(32),
    storeId: 'default',
    indexedDB: null,
  });
  return ocMod.createOfflineCache({ idb, now });
}

function assertNoUnexpandedSwiftInterpolations(rawSwiftBody: string): void {
  const unexpanded = rawSwiftBody
    .split('\n')
    .map((line, idx) => ({ lineNo: idx + 1, line: line.trim() }))
    .filter(({ line }) => /(?:^|[^\\])(?:\\\\)*\\\(/.test(line));
  assert.equal(
    unexpanded.length,
    0,
    'Unexpanded Swift interpolation(s) remaining in BridgeEnvelope.swift bootstrap script; update extractSwiftBootstrapScript:\n'
      + unexpanded.map(({ lineNo, line }) => `  +${lineNo}: ${line}`).join('\n'),
  );
}

function extractSwiftBootstrapScript(vars: {
  origin: string;
  basePath: string;
  channel: string;
  token: string;
  guard: boolean;
  bootGeneration: number | null;
  isDemoContext?: boolean;
  capabilities?: string[];
}): string {
  const swift = readFileSync(
    resolve(REPO_ROOT, 'clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift'),
    'utf8',
  );
  const startMarker = '        return """\n';
  const endMarker = '\n        """\n    }\n\n    private static func jsonLiteral';
  const start = swift.indexOf(startMarker);
  const end = swift.indexOf(endMarker, start);
  assert.ok(start >= 0 && end > start, 'expected makeBootstrapScript literal in BridgeEnvelope.swift');
  const caps = vars.capabilities ?? [
    'auth.session_v1',
    'haptics.v1',
    'lifecycle.v1',
    'insets.v1',
    'offline.shell_warm_v1',
    'switcher.v1',
  ];
  const isDemoContext = vars.isDemoContext ?? false;
  const raw = swift.slice(start + startMarker.length, end)
    .split('\n')
    .map((line) => (line.startsWith('        ') ? line.slice(8) : line))
    .join('\n');
  const substituted = raw
    .replaceAll('\\(originJSON)', JSON.stringify(vars.origin))
    .replaceAll('\\(basePathJSON)', JSON.stringify(vars.basePath))
    .replaceAll('\\(channelJSON)', JSON.stringify(vars.channel))
    .replaceAll('\\(tokenJSON)', JSON.stringify(vars.token))
    .replaceAll('\\(guardFlag)', vars.guard ? 'true' : 'false')
    .replaceAll('\\(bootGenJSON)', vars.bootGeneration === null ? 'null' : String(vars.bootGeneration))
    .replaceAll('\\(capsJSON)', JSON.stringify(caps))
    .replaceAll('\\(isDemoContext ? "true" : "false")', isDemoContext ? 'true' : 'false')
    .replaceAll('\\(insetsJSON)', JSON.stringify({ top: 44, right: 0, bottom: 34, left: 0, keyboard: 0 }));
  assertNoUnexpandedSwiftInterpolations(substituted);
  return substituted.replace(/\\\\/g, '\\');
}

function runBootstrapInVm(opts: {
  pathname: string;
  isSubframe?: boolean;
  guard?: boolean;
  bootGeneration?: number | null;
  isDemoContext?: boolean;
  capabilities?: string[];
  eventSourceCtor?: unknown;
}) {
  const posted: Array<Record<string, unknown>> = [];
  const win = new EventTarget() as EventTarget & Record<string, unknown>;
  const doc = new EventTarget() as EventTarget & Record<string, unknown>;
  doc['documentElement'] = { style: { setProperty: () => {} } };
  win['top'] = opts.isSubframe ? {} : win;
  win['location'] = { origin: 'https://lab.example.com', pathname: opts.pathname };
  if (opts.eventSourceCtor !== undefined) {
    win['EventSource'] = opts.eventSourceCtor;
  }
  win['webkit'] = {
    messageHandlers: {
      impHost: {
        postMessage: (env: Record<string, unknown>) => {
          posted.push(env);
          if (env['op'] === 'auth.getSessionState') {
            return Promise.resolve({ authenticated: true, expiresAtMs: Date.now() + 600_000, deviceId: 'dev_1' });
          }
          return Promise.resolve({ ok: true });
        },
      },
    },
  };
  const channel = '__imp_test_ch';
  const token = 'tok_secret';
  const source = extractSwiftBootstrapScript({
    origin: 'https://lab.example.com',
    basePath: '/imp',
    channel,
    token,
    guard: opts.guard ?? true,
    bootGeneration: opts.bootGeneration ?? null,
    isDemoContext: opts.isDemoContext ?? false,
    capabilities: opts.capabilities,
  });
  const run = vm.compileFunction(source, ['window', 'document']);
  run(win, doc);
  const emitNative = (kind: string, payload: unknown = null, overrideToken = token): void => {
    win.dispatchEvent(new CustomEvent(channel, { detail: { token: overrideToken, kind, payload } }));
  };
  return { win, posted, emitNative, source };
}

describe('iOS WKWebsiteDataStore offline shell warmer & Zone B bridge', () => {
  it('enforces strict same-origin allowlist and tier prioritization', () => {
    const mf = makeManifest('v2', HASH2, [
      `${BASE}/assets/${HASH2}/ui/components/canvas_annotator.js`,
      `${BASE}/assets/${HASH2}/ui/gallery/demo.js`,
      `${BASE}/assets/${HASH2}/ui/..%2fsecret.js`,
      `${BASE}/favicon.svg`,
      `${BASE}/sw.js`,
      `${BASE}/auth/login`,
      `${BASE}/widget_frame`,
      `https://evil.example/imp/assets/${HASH2}/ui/boot.js`,
      `/assets/${HASH2}/ui/outside-base.js`,
    ], [
      `${BASE}/plugin-assets/swarm/${HASH2}/assets/banner.png`,
    ]);
    const items = warmMod.collectWarmAssets(mf, ORIGIN, BASE);
    assert.deepEqual(
      items.map((i) => [i.tier, i.required, i.relPath]),
      [
        [1, true, `/assets/${HASH2}/ui/bundle.css`],
        [1, true, `/assets/${HASH2}/ui/shell_boot.js`],
        [1, true, `/plugin-assets/workbench/${HASH2}/ui/dist/boot.js`],
        [2, true, `/plugin-assets/swarm/${HASH2}/ui/dist/index.js`],
        [3, false, `/assets/${HASH2}/ui/components/canvas_annotator.js`],
        [3, false, `/favicon.svg`],
        [3, false, `/plugin-assets/swarm/${HASH2}/assets/banner.png`],
      ],
    );
    assert.equal(warmMod.resolveWarmShellUrl(`${BASE}/shell.html`, ORIGIN, BASE, 'v2'), `${ORIGIN}${BASE}/shell.html?v=v2`);
    assert.equal(warmMod.resolveWarmShellUrl('https://evil.example/shell.html', ORIGIN, BASE, 'v2'), null);
    assert.equal(warmMod.resolveWarmShellUrl(`${BASE}/other.html`, ORIGIN, BASE, 'v2'), null);
  });

  it('commits atomic v1 -> v2 -> v3 warm (reportWarm last, <= 2 pinned manifests) and preserves v1 on reportWarm failure', async () => {
    const clock = makeClock();
    const cache = makeCache(clock.now);
    await cache.putPage({ key: 'snap:mvp_plugins:v1', scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { ui_version: 'v1' } });
    const native = makeFakeNative({ warmedUiVersion: 'v1', warmedSchemaVersion: 1, warmedAtMs: clock.now() - 10_000 });
    const order: string[] = [];
    const seenInits = new Map<string, RequestInit>();
    const updates: string[] = [];
    native.setOnReportWarm((r) => {
      order.push(`reportWarm:${r.uiVersion}`);
      native.setPolicy({ warmedAtMs: clock.now() });
    });

    const warmer = warmMod.createIosShellWarmer({
      platform: native.platform,
      origin: ORIGIN,
      basePath: BASE,
      instanceId: INST,
      liveUiVersion: 'v1',
      getSchemaVersion: () => 1,
      isOnline: () => true,
      now: clock.now,
      setTimer: clock.setTimer,
      clearTimer: clock.clearTimer,
      fetchManifest: async () => makeManifest('v2', HASH2),
      fetch: async (url, init) => {
        seenInits.set(url, init);
        if (url.includes('/shell.html?v=')) {
          const ver = url.split('?v=')[1]!;
          const hash = ver === 'v3' ? HASH3 : HASH2;
          order.push(`shell:${ver}`);
          return okRes(makeShellHtml(INST, ver, hash), 'text/html; charset=utf-8', {
            'cache-control': 'public, max-age=0, must-revalidate',
          });
        }
        order.push(`asset:${url.split('/').pop()}`);
        const isPlugin = url.includes('/plugin-assets/');
        return okRes('export {}', url.endsWith('.css') ? 'text/css' : 'text/javascript', {
          'cache-control': isPlugin ? 'private, max-age=31536000, immutable' : 'public, max-age=31536000, immutable',
        });
      },
      persistManifest: async (mf, ctx) => {
        order.push(`persist:${mf.uiVersion}`);
        const preserveKeys = [ctx.priorWarmedVersion, ctx.liveVersion, mf.uiVersion]
          .filter((v): v is string => Boolean(v))
          .map((v) => `snap:mvp_plugins:${v}`);
        return cache.putPage({
          key: `snap:mvp_plugins:${mf.uiVersion}`,
          scopeKey: 'snap',
          kind: 'snap',
          pinned: 1,
          schemaVersion: ctx.schemaVersion,
          payload: { ui_version: mf.uiVersion ?? '' },
          preserveKeys,
        });
      },
      pruneManifests: async (keep) => {
        order.push(`prune:${keep.join(',')}`);
        return cache.prunePluginManifests(keep);
      },
      onUpdateReady: (v) => updates.push(v),
    });

    const out = await warmer.runNow({ manifest: makeManifest('v2', HASH2) });
    assert.equal(out.status, 'warmed');
    assert.equal(native.policy.warmedUiVersion, 'v2');
    assert.deepEqual(updates, ['v2']);
    assert.ok(order.indexOf('shell:v2') > order.indexOf('asset:index.js'));
    assert.ok(order.indexOf('persist:v2') > order.indexOf('shell:v2'));
    assert.ok(order.indexOf('reportWarm:v2') > order.indexOf('persist:v2'));
    assert.ok(order.indexOf('prune:v1,v2') > order.indexOf('reportWarm:v2'));

    const assetInit = seenInits.get(`${ORIGIN}${BASE}/assets/${HASH2}/ui/shell_boot.js`)!;
    assert.equal(assetInit.mode, 'cors');
    assert.equal(assetInit.credentials, 'same-origin');
    assert.equal(assetInit.cache, 'default');
    assert.equal(assetInit.redirect, 'error');
    const shellInit = seenInits.get(`${ORIGIN}${BASE}/shell.html?v=v2`)!;
    assert.equal(shellInit.mode, 'same-origin');
    assert.equal(shellInit.cache, 'reload');
    assert.equal(shellInit.redirect, 'error');
    assert.equal(shellInit.headers, undefined);
    assert.equal(seenInits.has(`${ORIGIN}${BASE}/manifest.webmanifest`), false);

    // If v3 reportWarm fails while live=v1 and warmed=v2, v1 and v2 stay pinned and v3 is pruned.
    native.setReportWarmFail(new Error('bridge_error'));
    const failV3 = await warmer.runNow({ manifest: makeManifest('v3', HASH3) });
    assert.equal(failV3.status, 'failed');
    assert.equal(native.policy.warmedUiVersion, 'v2');
    assert.ok(await cache.getPage('snap:mvp_plugins:v1'));
    assert.ok(await cache.getPage('snap:mvp_plugins:v2'));
    assert.equal(await cache.getPage('snap:mvp_plugins:v3'), null);

    // Once v3 succeeds, only live v1 and warmed v3 remain (<= 2).
    native.setReportWarmFail(null);
    const okV3 = await warmer.runNow({ manifest: makeManifest('v3', HASH3), manual: true });
    assert.equal(okV3.status, 'warmed');
    assert.ok(await cache.getPage('snap:mvp_plugins:v1'));
    assert.equal(await cache.getPage('snap:mvp_plugins:v2'), null);
    assert.ok(await cache.getPage('snap:mvp_plugins:v3'));
    warmer.dispose();
  });

  it('aborts partial v2 warm on bad headers, redirects, SSO HTML, meta mismatch, and budgets with 30s..15m backoff', async () => {
    const cases: Array<{
      name: string;
      expectedReason: string;
      manifest?: WarmManifest;
      expensive?: boolean;
      transfer?: number;
      respond: (url: string) => Response;
    }> = [
      { name: 'non-200', expectedReason: 'http_503', respond: () => new Response('err', { status: 503 }) },
      { name: 'no-store', expectedReason: 'no_store', respond: () => okRes('x', 'text/javascript', { 'cache-control': 'no-store' }) },
      { name: 'pragma', expectedReason: 'pragma_no_cache', respond: () => okRes('x', 'text/javascript', { pragma: 'no-cache' }) },
      { name: 'vary-star', expectedReason: 'bad_vary', respond: () => okRes('x', 'text/javascript', { vary: '*' }) },
      { name: 'vary-cookie', expectedReason: 'bad_vary', respond: () => okRes('x', 'text/javascript', { vary: 'Accept-Encoding, Cookie' }) },
      {
        name: 'redirect',
        expectedReason: 'redirect',
        respond: () => ({ status: 200, redirected: true, type: 'basic', headers: new Headers(), body: null } as unknown as Response),
      },
      { name: 'asset-sso-html', expectedReason: 'sso_html', respond: () => okRes('<html>login</html>', 'text/html') },
      { name: 'asset-oversize', expectedReason: 'asset_too_large', respond: () => sizedRes(warmMod.MAX_WARM_ASSET_BYTES + 1) },
      {
        name: 'too-many-urls',
        expectedReason: 'too_many_assets',
        manifest: makeManifest('v2', HASH2, Array.from({ length: 510 }, (_, i) => `${BASE}/assets/${HASH2}/ui/m${i}.js`)),
        respond: () => okRes('x', 'text/javascript'),
      },
      {
        name: 'decoded-over-32m',
        expectedReason: 'decoded_budget_exceeded',
        manifest: makeManifest('v2', HASH2, Array.from({ length: 14 }, (_, i) => `${BASE}/assets/${HASH2}/ui/b${i}.js`)),
        transfer: 0,
        respond: () => sizedRes(2 * 1024 * 1024),
      },
      {
        name: 'transfer-over-16m',
        expectedReason: 'transfer_budget_exceeded',
        manifest: makeManifest('v2', HASH2, Array.from({ length: 6 }, (_, i) => `${BASE}/assets/${HASH2}/ui/t${i}.js`)),
        respond: () => sizedRes(2 * 1024 * 1024),
      },
      {
        name: 'expensive-over-8m',
        expectedReason: 'transfer_budget_exceeded',
        expensive: true,
        manifest: makeManifest('v2', HASH2, [`${BASE}/assets/${HASH2}/ui/e1.js`]),
        respond: () => sizedRes(2 * 1024 * 1024),
      },
      {
        name: 'shell-sso-html',
        expectedReason: 'sso_html',
        respond: (u) => u.includes('/shell.html') ? okRes('<html><head><title>Sign in</title></head></html>', 'text/html') : okRes('x', 'text/javascript'),
      },
      {
        name: 'meta-instance',
        expectedReason: 'meta_mismatch',
        respond: (u) => u.includes('/shell.html') ? okRes(makeShellHtml('other', 'v2', HASH2), 'text/html') : okRes('x', 'text/javascript'),
      },
      {
        name: 'meta-version',
        expectedReason: 'meta_mismatch',
        respond: (u) => u.includes('/shell.html') ? okRes(makeShellHtml(INST, 'v3', HASH2), 'text/html') : okRes('x', 'text/javascript'),
      },
      {
        name: 'meta-hash',
        expectedReason: 'meta_mismatch',
        respond: (u) => u.includes('/shell.html') ? okRes(makeShellHtml(INST, 'v2', HASH1), 'text/html') : okRes('x', 'text/javascript'),
      },
    ];

    for (const tc of cases) {
      const clock = makeClock();
      const cache = makeCache(clock.now);
      await cache.putPage({ key: 'snap:mvp_plugins:v1', scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { ui_version: 'v1' } });
      const native = makeFakeNative({ warmedUiVersion: 'v1', warmedSchemaVersion: 1, warmedAtMs: clock.now(), isExpensive: tc.expensive === true });
      let persistCalls = 0;
      const warmer = warmMod.createIosShellWarmer({
        platform: native.platform,
        origin: ORIGIN,
        basePath: BASE,
        instanceId: INST,
        liveUiVersion: 'v1',
        getSchemaVersion: () => 1,
        isOnline: () => true,
        now: clock.now,
        setTimer: clock.setTimer,
        clearTimer: clock.clearTimer,
        ...(tc.transfer !== undefined ? { getTransferSize: () => tc.transfer! } : {}),
        fetchManifest: async () => tc.manifest ?? makeManifest('v2', HASH2),
        fetch: async (u) => tc.respond(u),
        persistManifest: async () => { persistCalls += 1; return true; },
      });
      const res = await warmer.runNow({ manifest: tc.manifest ?? makeManifest('v2', HASH2) });
      assert.equal(res.status, 'failed', tc.name);
      assert.equal(res.reason, tc.expectedReason, tc.name);
      assert.equal(res.backoffMs, 30_000, tc.name);
      assert.equal(persistCalls, 0, `${tc.name}: must not persist before shell verifies`);
      assert.equal(native.warmReports.length, 0, `${tc.name}: must not call reportWarm`);
      assert.equal(native.policy.warmedUiVersion, 'v1', tc.name);
      assert.ok(await cache.getPage('snap:mvp_plugins:v1'), tc.name);
      warmer.dispose();
    }

    // Exponential backoff caps at 15 minutes (900_000 ms).
    const clock = makeClock();
    const native = makeFakeNative();
    const warmer = warmMod.createIosShellWarmer({
      platform: native.platform,
      origin: ORIGIN,
      basePath: BASE,
      instanceId: INST,
      liveUiVersion: 'v1',
      getSchemaVersion: () => 1,
      isOnline: () => true,
      now: clock.now,
      setTimer: clock.setTimer,
      clearTimer: clock.clearTimer,
      fetchManifest: async () => makeManifest('v2', HASH2),
      fetch: async () => new Response('down', { status: 500 }),
      persistManifest: async () => true,
    });
    const backoffs: number[] = [];
    for (let i = 0; i < 7; i++) {
      const r = await warmer.runNow({ manifest: makeManifest('v2', HASH2) });
      assert.equal(r.status, 'failed');
      backoffs.push(r.backoffMs);
    }
    assert.deepEqual(backoffs, [30_000, 60_000, 120_000, 240_000, 480_000, 900_000, 900_000]);
    warmer.dispose();
  });

  it('gates on lowStorage, hotReload, isConstrained, isExpensive concurrency, 24h freshness, debounce, cooldown, and pause/dispose abort', async () => {
    const clock = makeClock();
    const native = makeFakeNative({ warmedUiVersion: 'v1', warmedSchemaVersion: 1, warmedAtMs: clock.now() - 1_000 });
    let inFlight = 0;
    let maxInFlight = 0;
    let abortedCount = 0;
    let holdFetches = false;
    const releases: Array<() => void> = [];
    let fetchCount = 0;

    const mkWarmer = (hotReload = false) => warmMod.createIosShellWarmer({
      platform: native.platform,
      origin: ORIGIN,
      basePath: BASE,
      instanceId: INST,
      liveUiVersion: 'v1',
      hotReload,
      getSchemaVersion: () => 1,
      isOnline: () => true,
      now: clock.now,
      setTimer: clock.setTimer,
      clearTimer: clock.clearTimer,
      fetchManifest: async () => makeManifest('v2', HASH2),
      fetch: async (url, init) => {
        fetchCount += 1;
        inFlight += 1;
        maxInFlight = Math.max(maxInFlight, inFlight);
        try {
          if (holdFetches) {
            await new Promise<void>((res, rej) => {
              init.signal?.addEventListener('abort', () => { abortedCount += 1; rej(new Error('aborted')); }, { once: true });
              releases.push(res);
            });
          } else {
            await Promise.resolve();
          }
          if (url.includes('/shell.html')) return okRes(makeShellHtml(INST, 'v2', HASH2), 'text/html');
          if (url.endsWith('huge.png')) return sizedRes(warmMod.MAX_WARM_ASSET_BYTES + 10, 'image/png');
          return okRes('x', 'text/javascript');
        } finally {
          inFlight -= 1;
        }
      },
      persistManifest: async () => true,
    });

    // hotReload skips completely.
    const hr = mkWarmer(true);
    assert.deepEqual(await hr.runNow(), { status: 'skipped', reason: 'hot_reload' });
    hr.dispose();

    const w = mkWarmer(false);
    // Fresh (< 24h) skips without fetching.
    assert.deepEqual(await w.runNow({ hintUiVersion: 'v1' }), { status: 'skipped', reason: 'fresh' });
    assert.equal(fetchCount, 0);

    // lowStorage skips.
    native.setPolicy({ lowStorage: true });
    assert.deepEqual(await w.runNow({ manifest: makeManifest('v2', HASH2) }), { status: 'skipped', reason: 'low_storage' });
    native.setPolicy({ lowStorage: false });

    // isConstrained defers auto warm, allows manual; optional oversize asset is skipped cleanly.
    native.setPolicy({ isConstrained: true, isExpensive: true });
    assert.deepEqual(await w.runNow({ manifest: makeManifest('v2', HASH2) }), { status: 'deferred', reason: 'constrained' });
    assert.equal(fetchCount, 0);

    const mfWithOpt = makeManifest('v2', HASH2, [], [`${BASE}/plugin-assets/swarm/${HASH2}/assets/huge.png`]);
    const manualRes = await w.runNow({ manifest: mfWithOpt, manual: true });
    assert.equal(manualRes.status, 'warmed');
    assert.equal(manualRes.skippedOptional, 1);
    assert.equal(maxInFlight, 2, 'isExpensive must cap concurrency at 2');

    // Cooldown (30s) and debounce (10s).
    native.setPolicy({ isConstrained: false, isExpensive: false, warmedAtMs: clock.now() });
    w.schedule({ reason: 'version_change', hintUiVersion: 'v3' });
    assert.deepEqual(clock.pendingDelays(), [30_000]);
    await clock.advance(30_000);
    await clock.advance(35_000);
    w.schedule({ reason: 'version_change', hintUiVersion: 'v4' });
    assert.deepEqual(clock.pendingDelays(), [10_000]);
    w.cancel();

    // Pause immediately aborts in-flight fetches without calling reportWarm.
    const reportsBefore = native.warmReports.length;
    holdFetches = true;
    native.setPolicy({ needsRewarm: true });
    const running = w.runNow({ manifest: makeManifest('v2', HASH2) });
    await flushMicrotasks();
    assert.ok(inFlight > 0 && inFlight <= 4);
    w.pause();
    const aborted = await running;
    assert.equal(aborted.status, 'aborted');
    assert.ok(abortedCount > 0);
    assert.equal(native.warmReports.length, reportsBefore);

    // Web adapter is a complete no-op.
    const web = platformMod.createPlatformAdapter({ host: null, window: null, document: null, navigator: null });
    const webW = warmMod.createIosShellWarmer({
      platform: web,
      origin: ORIGIN,
      instanceId: INST,
      liveUiVersion: 'v1',
      getSchemaVersion: () => 1,
      fetch: async () => { throw new Error('must not fetch'); },
      fetchManifest: async () => null,
      persistManifest: async () => false,
    });
    assert.equal(webW.enabled, false);
    assert.deepEqual(await webW.runNow(), { status: 'skipped', reason: 'unsupported' });
    webW.dispose();
    w.dispose();
  });

  it('reports shell state transitions (ready/failed/needs_rewarm/invalidate) and debounced queued counts', async () => {
    const clock = makeClock();
    const native = makeFakeNative({ warmedUiVersion: 'v1', warmedSchemaVersion: 1, warmedAtMs: clock.now() });
    const w = warmMod.createIosShellWarmer({
      platform: native.platform,
      origin: ORIGIN,
      basePath: BASE,
      instanceId: INST,
      liveUiVersion: 'v1',
      getSchemaVersion: () => 2,
      isOnline: () => true,
      now: clock.now,
      setTimer: clock.setTimer,
      clearTimer: clock.clearTimer,
      fetch: async () => okRes('x', 'text/javascript'),
      fetchManifest: async () => null,
      persistManifest: async () => true,
    });

    // needs_rewarm is ignored before ready, emitted once after ready.
    await w.reportNeedsRewarm('missing_asset');
    assert.equal(native.shellStates.length, 0);
    await w.reportReady('v1');
    await w.reportReady('v1');
    await w.reportFailed('boot_error', 'v1');
    await w.reportNeedsRewarm('missing_asset');
    await w.reportNeedsRewarm('missing_asset');
    assert.equal(await w.reportSchemaVersion(2), true);
    assert.equal(native.policy.warmedUiVersion, null);
    assert.deepEqual(native.shellStates, [
      { status: 'ready', uiVersion: 'v1' },
      { status: 'needs_rewarm', reason: 'missing_asset' },
      { status: 'invalidate', reason: 'schema_changed' },
    ]);

    // Queued count debounces rapid changes and flushes immediately on pause.
    w.reportQueuedCount(1);
    w.reportQueuedCount(3);
    assert.deepEqual(native.queuedCounts, []);
    await clock.advance(250);
    assert.deepEqual(native.queuedCounts, [3]);
    w.reportQueuedCount(15_000, true);
    assert.deepEqual(native.queuedCounts, [3, 10_000]);
    w.dispose();
  });

  it('preserves offline cache/outbox on refreshSession transport rejection and calls platformSignOut on explicit sign-out', async () => {
    const netErr = Object.assign(new Error('offline'), { code: 'network_error' });
    const ac = new AbortController();
    let expired = 0;
    let reloads = 0;
    let resumes = 0;
    let refreshMode: 'reject' | 'true' | 'false' = 'reject';
    let refreshCalls = 0;
    const refresh = warmMod.createSingleFlightRefresh(async () => {
      refreshCalls += 1;
      if (refreshMode === 'reject') throw netErr;
      return refreshMode === 'true';
    });
    const cl = clientMod.createImpClient({
      auth: { kind: 'cookie', refreshSession: refresh },
      fetch: async (url) => {
        if (String(url).includes('/api/reply')) return new Response('expired', { status: 401 });
        return new Response(JSON.stringify({ auth_required: true, authenticated: false }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    });
    const onAuth = shellMod.createAuthRequiredHandler({
      signal: ac.signal,
      client: cl,
      refreshSession: refresh,
      reload: () => { reloads += 1; },
      resumeAuth: () => { resumes += 1; },
      onAuthExpired: () => { expired += 1; },
    });

    const settle = () => new Promise<void>((r) => setImmediate(r)).then(() => flushMicrotasks(12));

    // Transport rejection keeps session/cache/outbox untouched.
    onAuth();
    await settle();
    assert.equal(refreshCalls, 1);
    assert.equal(expired, 0);
    assert.equal(reloads, 0);
    assert.equal(resumes, 0);

    // shell.ts nativeRefreshSession must not collapse rejections into false (F5) and disables
    // SharedWorker read coalescing on native hosts (F23).
    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    assert.doesNotMatch(shellSrc, /platformAdapter\.auth\.refreshSession\(\)\)\.catch\(/);
    assert.match(shellSrc, /isNativeHost \? \{ useSharedWorker: false \}/);

    // Reply send treats native refreshSession network_error as retryable (keeps outbox entry queued).
    const backend = shellMod.createHttpWorkbenchBackend(cl);
    const sendRes = await backend.commitReply({
      clientOpId: 'op-1',
      body: 'hi',
      target: { kind: 'thread', threadId: 't-1' },
      mentions: [],
      attachments: [],
    });
    assert.equal(sendRes.ok, false);
    if (!sendRes.ok) assert.equal(sendRes.retryable, true);

    // Successful refresh resumes auth with zero wipe/reload.
    refreshMode = 'true';
    onAuth();
    await settle();
    assert.equal(resumes, 1);
    assert.equal(expired, 0);

    // Confirmed auth failure fires onAuthExpired once.
    refreshMode = 'false';
    onAuth();
    await settle();
    assert.equal(expired, 1);
    assert.equal(reloads, 1);
    ac.abort();

    // Explicit sign-out wipes local storage BEFORE invoking platform.auth.signOut().
    const ls = makeMemStorage();
    const ss = makeMemStorage();
    ls.setItem(ocMod.wbStorageKey(INST, 'session'), '{"principalHash":"x"}');
    ls.setItem(ocMod.wbStorageKey('other_inst', 'session'), '{"keep":true}');
    let sessionDuringNativeSignOut: string | null = 'unset';
    await ocMod.performInstanceSignOut({
      instanceId: INST,
      basePath: BASE,
      indexedDB: null,
      localStorage: ls,
      sessionStorage: ss,
      serviceWorker: null,
      caches: null,
      platformSignOut: async () => {
        sessionDuringNativeSignOut = ls.getItem(ocMod.wbStorageKey(INST, 'session'));
      },
    });
    assert.equal(sessionDuringNativeSignOut, null);
    assert.equal(ls.getItem(ocMod.wbStorageKey('other_inst', 'session')), '{"keep":true}');
  });

  it('wires Zone B insets, pause/resume/network SSE reopen, buffered deep links, link gating, and Settings status', async () => {
    const clock = makeClock();
    const native = makeFakeNative();
    const css = new Map<string, string>();
    const rootStyle = {
      getPropertyValue: (k: string) => css.get(k) ?? '',
      setProperty: (k: string, v: string) => { css.set(k, v); },
    };
    const log: string[] = [];
    const routed: DeepLinkPatch[] = [];
    let online = true;
    let queued = 4;
    const bridge = warmMod.attachNativePlatformBridge({
      platform: native.platform,
      warmer: {
        pause: () => log.push('warm:pause'),
        resume: () => log.push('warm:resume'),
        cancel: () => log.push('warm:cancel'),
        reportQueuedCount: (n, imm) => log.push(`queued:${n}:${Boolean(imm)}`),
      },
      rootStyle,
      onInsetsApplied: (i) => log.push(`insets:${i.keyboard}`),
      getQueuedCount: () => queued,
      isOnline: () => online,
      refreshSession: () => native.platform.auth.refreshSession(),
      onFlushState: () => log.push('flush'),
      onPauseSse: () => log.push('sse:pause'),
      onNetworkState: (o) => log.push(`net:${o}`),
      onReopenSse: (ref) => log.push(`sse:reopen:${ref}`),
      onDrainOutbox: () => log.push('drain'),
      onResumeWarm: () => log.push('warm:schedule'),
      onDeepLink: (p) => routed.push(p),
      now: clock.now,
      setTimer: clock.setTimer,
      clearTimer: clock.clearTimer,
    });

    assert.equal(css.get('--imp-inset-top'), '44px');
    assert.equal(css.get('--imp-inset-bottom'), '34px');
    // ios_shell_warm never writes --imp-inset-kb; <imp-shell> (visualViewport) owns keyboard sizing.
    assert.equal(css.get('--imp-inset-kb'), undefined);
    native.emitInsets({ top: 44, right: 0, bottom: 34, left: 0, keyboard: 310 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(log.at(-1), 'insets:310');
    // Existing TestFlight bootstrap scripts may set --imp-inset-kb before firing onChange;
    // leave it untouched and still notify shell layout.
    css.set('--imp-inset-kb', '0px');
    native.emitInsets({ top: 44, right: 0, bottom: 34, left: 0, keyboard: 0 });
    assert.equal(css.get('--imp-inset-kb'), '0px');
    assert.equal(log.at(-1), 'insets:0');

    // Deep links buffer until markReady(), normalize routes domain-freely, and reject malformed tokens
    // (alias/unknown view fallback is resolved by the active Workbench page registry).
    native.emitDeepLink({ view: 'chat', channel: 'main', thread: 't-1' });
    native.emitDeepLink({ view: 'guardrails' });
    native.emitDeepLink({ view: 'Bad/View' });
    assert.deepEqual(routed, []);
    bridge.markReady();
    assert.deepEqual(routed, [
      { view: 'chat', channel: '', thread: 't-1' },
      { view: 'guardrails' },
    ]);

    // Pause cancels warm, flushes queued count immediately, and closes SSE after grace window.
    log.length = 0;
    native.emitPause();
    assert.deepEqual(log, ['warm:pause', 'queued:4:true', 'flush']);
    await clock.advance(warmMod.SSE_PAUSE_GRACE_MS);
    assert.equal(log.at(-1), 'sse:pause');

    // Resume with expiring session + offline refresh rejection does not reopen or wipe.
    log.length = 0;
    native.setSession({ authenticated: true, expiresAtMs: clock.now() + 10_000, deviceId: 'dev_1' });
    native.setRefresh(async () => { throw Object.assign(new Error('offline'), { code: 'network_error' }); });
    native.emitResume(5_000);
    await flushMicrotasks(10);
    assert.deepEqual(log, ['warm:resume']);

    // Reconnect with successful refresh reopens SSE, drains outbox, and schedules warm.
    log.length = 0;
    native.setRefresh(async () => true);
    native.emitNetwork(true);
    await flushMicrotasks(10);
    assert.deepEqual(log, ['net:true', 'sse:reopen:true', 'drain', 'warm:schedule']);

    // Network drop cancels warm.
    log.length = 0;
    online = false;
    native.emitNetwork(false);
    assert.deepEqual(log, ['warm:cancel', 'net:false']);
    bridge.dispose();

    // StoreTransport pause() closes direct SSE and reopen() re-subscribes with cursor.
    let esOpens = 0;
    let esCloses = 0;
    const trAc = new AbortController();
    const tr = storeMod.createStoreTransport({
      useSharedWorker: false,
      createEventSource: () => {
        esOpens += 1;
        return { onopen: null, onerror: null, addEventListener: () => {}, close: () => { esCloses += 1; } };
      },
      fetch: async () => new Response('{}', { status: 200 }),
    });
    tr.connect({ storeId: 'default', storeUid: 'u1', sinceSeq: 7, schemaVersion: 1 }, () => {}, trAc.signal);
    assert.equal(esOpens, 1);
    tr.pause();
    assert.equal(esCloses, 1);
    tr.reopen();
    assert.equal(esOpens, 2);
    trAc.abort();
    tr.close();

    // External link classification & Settings offline shell helpers.
    assert.deepEqual(warmMod.classifyNativeLinkClick('/imp/?view=tasks', '', false, ORIGIN, BASE), { action: 'allow' });
    assert.deepEqual(warmMod.classifyNativeLinkClick('?view=tasks', '', false, ORIGIN, BASE), { action: 'allow' });
    assert.deepEqual(warmMod.classifyNativeLinkClick('/imp/?view=tasks', '_blank', false, ORIGIN, BASE), { action: 'open', url: `${ORIGIN}/imp/?view=tasks` });
    assert.deepEqual(warmMod.classifyNativeLinkClick('/other', '', false, ORIGIN, BASE), { action: 'open', url: `${ORIGIN}/other` });
    assert.deepEqual(warmMod.classifyNativeLinkClick('https://example.org/x', '', false, ORIGIN, BASE), { action: 'open', url: 'https://example.org/x' });
    assert.deepEqual(warmMod.classifyNativeLinkClick('javascript:alert(1)', '', false, ORIGIN, BASE), { action: 'block' });
    assert.deepEqual(warmMod.classifyNativeLinkClick('https://u:p@example.org/', '', false, ORIGIN, BASE), { action: 'block' });

    assert.match(settingsMod.formatOfflineShellStatus({ phase: 'deferred', warmedUiVersion: 'v1', reason: 'constrained' }, false), /Low Data Mode/);
    assert.match(settingsMod.formatOfflineShellStatus({ phase: 'failed', warmedUiVersion: 'v1', reason: 'decoded_budget_exceeded' }, true), /exceeded cache budget/);
    assert.equal(settingsMod.matchesOfflineShellFilter('shell', false, ''), true);
    assert.equal(settingsMod.matchesOfflineShellFilter('', true, ''), false);
    assert.equal(settingsMod.matchesOfflineShellFilter('', false, 'plugins'), false);
    queued = 0;
  });

  it('bridges real BridgeEnvelope.swift ImpHost memoryWarning, BOOT_GENERATION, disarmOfflineGuard & /widget_frame deny-list', async () => {
    // Retired /widget_frame (kept fail-closed for older servers), /api/frame/{cap}, and subframes never receive window.ImpHost.
    for (const badPath of ['/imp/widget_frame', '/imp/widget_frame/x', '/imp/api/frame/cap1']) {
      const blocked = runBootstrapInVm({ pathname: badPath, bootGeneration: 3 });
      assert.equal(blocked.win['ImpHost'], undefined, `must withhold ImpHost on ${badPath}`);
    }
    assert.equal(runBootstrapInVm({ pathname: '/imp/shell.html', isSubframe: true }).win['ImpHost'], undefined);

    const { win, posted, emitNative } = runBootstrapInVm({
      pathname: '/imp/shell.html',
      guard: true,
      bootGeneration: 42,
    });
    const host = win['ImpHost'] as Record<string, unknown>;
    assert.ok(host, 'expected frozen window.ImpHost on paired main frame');
    assert.equal(Object.isFrozen(host), true);

    const platform = platformMod.createPlatformAdapter({
      window: win as unknown as Window,
      document: null,
      navigator: { onLine: true, userActivation: { isActive: true } } as unknown as Navigator,
    });

    // Disarming offlineBootGuard prevents subsequent unhandledrejection/error from reporting failed.
    emitNative('disarmOfflineGuard');
    win.dispatchEvent(new Event('unhandledrejection'));
    await flushMicrotasks(10);
    assert.equal(posted.length, 0);

    // reportShellState stamps the native BOOT_GENERATION even when invoked via PlatformAdapter
    // and ignores caller attempts to spoof a different bootGeneration.
    await platform.offline.reportShellState({ status: 'ready', uiVersion: 'v1_abc' });
    assert.equal(posted.length, 1);
    assert.deepEqual(posted[0]!['args'], { status: 'ready', uiVersion: 'v1_abc', bootGeneration: 42 });
    const rawOffline = host['offline'] as { reportShellState(s: Record<string, unknown>): Promise<void> };
    await rawOffline.reportShellState({ status: 'ready', uiVersion: 'v1_abc', bootGeneration: 999 });
    assert.deepEqual(posted[1]!['args'], { status: 'ready', uiVersion: 'v1_abc', bootGeneration: 42 });

    // Wire attachNativePlatformBridge -> offline_cache without touching shell.ts.
    const blobIdOf = (n: number): string => n.toString(16).padStart(64, '0');
    const ph = ocMod.computePrincipalHash('owner', true);
    const idb = idbMod.createIdbStorage({ instanceId: 'inst-s8-br', principalHash: ph, storeId: 'default', indexedDB: null });
    const revoked: string[] = [];
    let seq = 0;
    const cache = ocMod.createOfflineCache({
      idb,
      isMobile: true,
      document: null,
      createObjectUrl: () => `blob:https://lab.example.com/b${++seq}`,
      revokeObjectUrl: (u) => { revoked.push(u); },
    });
    await cache.putBlob(blobIdOf(10), new Blob(['off'], { type: 'image/png' }), { mime: 'image/png' });
    await cache.putBlob(blobIdOf(11), new Blob(['vis'], { type: 'image/png' }), { mime: 'image/png' });
    const offLease = await cache.acquireBlobUrl(blobIdOf(10));
    const visLease = await cache.acquireBlobUrl(blobIdOf(11), { visible: true });

    const g = globalThis as Record<symbol, unknown>;
    const prevShared = g[ocMod.OFFLINE_CACHE_SYMBOL];
    g[ocMod.OFFLINE_CACHE_SYMBOL] = cache;

    const events: string[] = [];
    const bridge = warmMod.attachNativePlatformBridge({
      platform,
      warmer: {
        pause: () => events.push('pause'),
        resume: () => events.push('resume'),
        cancel: () => events.push('cancel'),
        reportQueuedCount: () => {},
      },
      getQueuedCount: () => 0,
      isOnline: () => true,
      refreshSession: async () => true,
      onNetworkState: (o) => events.push(`net:${o}`),
      onReopenSse: (r) => events.push(`sse:${r}`),
      onDrainOutbox: () => events.push('drain'),
      onResumeWarm: () => events.push('rewarm'),
      onDeepLink: () => {},
    });

    try {
      // Spoofed token is ignored.
      emitNative('memoryWarning', null, 'wrong_token');
      assert.deepEqual(revoked, []);
      assert.deepEqual(events, []);

      // Authentic memoryWarning cancels active warm and revokes only off-screen blob: URL (once, deduplicated).
      emitNative('memoryWarning');
      assert.deepEqual(events, ['cancel']);
      assert.deepEqual(revoked, [offLease.url]);
      assert.equal(visLease.revoked, false);

      // Optimistic-boot promotion emits network(true) -> reopens SSE, drains outbox, and schedules rewarm.
      events.length = 0;
      emitNative('network', { online: true });
      await flushMicrotasks(10);
      assert.deepEqual(events, ['net:true', 'sse:false', 'drain', 'rewarm']);

      // Dispose unsubscribes cleanly from onMemoryWarning.
      bridge.dispose();
      const offLease2 = await cache.acquireBlobUrl(blobIdOf(10));
      emitNative('memoryWarning');
      assert.equal(offLease2.revoked, false);
    } finally {
      bridge.dispose();
      if (prevShared === undefined) delete g[ocMod.OFFLINE_CACHE_SYMBOL];
      else g[ocMod.OFFLINE_CACHE_SYMBOL] = prevShared;
      cache.dispose();
      idb.close();
    }
  });

  it('expands BridgeEnvelope.swift isDemoContext for live and demo contexts and guards against future unexpanded Swift interpolations', async () => {
    const liveCaps = ['auth.session_v1', 'live_activity.v1', 'offline.shell_warm_v1'];

    class FakeEventSource extends EventTarget {
      readonly url: string;
      constructor(url: string) {
        super();
        this.url = url;
      }
    }

    // Default (isDemoContext: false) emits literal `false` and enables Live Activity EventSource auto-sync.
    const live = runBootstrapInVm({
      pathname: '/imp/shell.html',
      capabilities: liveCaps,
      eventSourceCtor: FakeEventSource,
    });
    assert.match(live.source, /\bconst IS_DEMO_CONTEXT = false;/);
    assert.ok(live.win['ImpHost'], 'expected window.ImpHost in live context');
    assert.notEqual(live.win['EventSource'], FakeEventSource, 'live context should wrap EventSource for Live Activity');
    const LiveES = live.win['EventSource'] as typeof FakeEventSource;
    const liveEs = new LiveES('https://lab.example.com/imp/api/events');
    liveEs.dispatchEvent(new MessageEvent('chrome_summary', {
      data: JSON.stringify({ store_id: 'default', waiting_for_me_count: 2, active_tasks: 1 }),
    }));
    await flushMicrotasks(10);
    assert.equal(live.posted.some((env) => env['op'] === 'liveActivity.sync'), true);

    // Embedded demo (isDemoContext: true) emits literal `true` and suppresses Live Activity EventSource auto-sync.
    const demo = runBootstrapInVm({
      pathname: '/imp/shell.html',
      isDemoContext: true,
      capabilities: liveCaps,
      eventSourceCtor: FakeEventSource,
    });
    assert.match(demo.source, /\bconst IS_DEMO_CONTEXT = true;/);
    assert.ok(demo.win['ImpHost'], 'expected window.ImpHost in demo context');
    assert.equal(demo.win['EventSource'], FakeEventSource, 'demo context must not wrap EventSource for Live Activity');
    const DemoES = demo.win['EventSource'] as typeof FakeEventSource;
    const demoEs = new DemoES('https://lab.example.com/imp/api/events');
    demoEs.dispatchEvent(new MessageEvent('chrome_summary', {
      data: JSON.stringify({ store_id: 'default', waiting_for_me_count: 2, active_tasks: 1 }),
    }));
    await flushMicrotasks(10);
    assert.equal(demo.posted.some((env) => env['op'] === 'liveActivity.sync'), false);

    // Interpolation drift guard ignores escaped backslashes in Swift string literals but fails fast on `\(`.
    assert.doesNotThrow(() => {
      assertNoUnexpandedSwiftInterpolations("if (rawPath.indexOf('\\\\\\\\') !== -1 && /\\\\s+/.test('a b') && '\\\\\\\\(') {}");
    });
    assert.throws(
      () => assertNoUnexpandedSwiftInterpolations('const FUTURE_FLAG = \\(futureSwiftVar);'),
      /Unexpanded Swift interpolation\(s\) remaining in BridgeEnvelope\.swift bootstrap script[\s\S]*futureSwiftVar/,
    );
  });

  it('forwards strict route.store through pre- and post-markReady() deep links and drops invalid stores fail-closed', () => {
    const invalidStores: readonly unknown[] = [
      '', '   ', 'all', 'ALL', 'Team-Core', ' team-core ', '../x', '.a', '-a', 'a'.repeat(65), 123, {}, [],
    ];
    const native = makeFakeNative();
    const rawListeners = new Set<(route: unknown) => void>();
    // Bypass PlatformAdapter.lifecycle.onDeepLink normalization to exercise resolveDeepLinkPatch directly.
    const rawPlatform = {
      ...native.platform,
      lifecycle: {
        ...native.platform.lifecycle,
        onDeepLink: (fn: (route: never) => void) => {
          const cb = fn as unknown as (route: unknown) => void;
          rawListeners.add(cb);
          return () => { rawListeners.delete(cb); };
        },
      },
    };
    const emitRaw = (r: unknown): void => { for (const cb of rawListeners) cb(r); };
    const routed: DeepLinkPatch[] = [];
    const bridge = warmMod.attachNativePlatformBridge({
      platform: rawPlatform,
      warmer: { pause: () => {}, resume: () => {}, cancel: () => {}, reportQueuedCount: () => {} },
      rootStyle: null,
      getQueuedCount: () => 0,
      isOnline: () => true,
      onFlushState: () => {},
      onPauseSse: () => {},
      onNetworkState: () => {},
      onReopenSse: () => {},
      onDrainOutbox: () => {},
      onResumeWarm: () => {},
      onDeepLink: (p) => routed.push(p),
    });

    // Pre-markReady() buffering: valid & nullish kept, invalid rejected (never stripped to default).
    emitRaw({ view: 'chat', store: 'team-core', channel: 'main', thread: 't-1' });
    emitRaw({ view: 'tasks', store: 'default' });
    emitRaw({ view: 'chat', store: null });
    emitRaw({ view: 'chat', store: undefined });
    for (const store of invalidStores) {
      emitRaw({ view: 'chat', store, thread: 't-bad-pre' });
    }
    assert.deepEqual(routed, []);

    bridge.markReady();
    assert.deepEqual(routed, [
      { view: 'chat', store: 'team-core', channel: '', thread: 't-1' },
      { view: 'tasks', store: 'default' },
      { view: 'chat' },
      { view: 'chat' },
    ]);
    assert.equal('store' in routed[2]!, false);
    assert.equal('store' in routed[3]!, false);

    // Post-markReady() immediate delivery.
    routed.length = 0;
    emitRaw({ view: 'chat', store: 'a' });
    emitRaw({ view: 'chat', store: 'a.b_c-1', channel: 'ops' });
    for (const store of invalidStores) {
      emitRaw({ view: 'chat', store, thread: 't-bad-post' });
    }
    assert.deepEqual(routed, [
      { view: 'chat', store: 'a' },
      { view: 'chat', store: 'a.b_c-1', channel: 'ops' },
    ]);
    bridge.dispose();

    // End-to-end through PlatformAdapter.lifecycle.onDeepLink too.
    const routedViaAdapter: DeepLinkPatch[] = [];
    const bridge2 = warmMod.attachNativePlatformBridge({
      platform: native.platform,
      warmer: { pause: () => {}, resume: () => {}, cancel: () => {}, reportQueuedCount: () => {} },
      rootStyle: null,
      getQueuedCount: () => 0,
      isOnline: () => true,
      onFlushState: () => {},
      onPauseSse: () => {},
      onNetworkState: () => {},
      onReopenSse: () => {},
      onDrainOutbox: () => {},
      onResumeWarm: () => {},
      onDeepLink: (p) => routedViaAdapter.push(p),
    });
    native.emitDeepLink({ view: 'chat', store: 'team-core', thread: 't-2' });
    native.emitDeepLink({ view: 'chat', store: 'all', thread: 't-drop' });
    bridge2.markReady();
    assert.deepEqual(routedViaAdapter, [{ view: 'chat', store: 'team-core', thread: 't-2' }]);
    bridge2.dispose();
  });

  it('keeps Zone B keyboard insets deduplicated and restores layout across show/resize/hide/re-show and version skew (task-7725)', async () => {
    const noopWarmer = { pause: () => {}, resume: () => {}, cancel: () => {}, reportQueuedCount: () => {} };

    // 1. New iOS (real BridgeEnvelope.swift bootstrap) + new ios_shell_warm.ts (and old-server listener check).
    const css = new Map<string, string>();
    const attrs = new Map<string, string>();
    const scrolls: Array<[number, number]> = [];
    const vp = {
      innerWidth: 390,
      innerHeight: 844,
      scrollX: 0,
      scrollY: 0,
      vvHeight: 844,
      vvOffsetTop: 0,
      vvOffsetLeft: 0,
      scale: 1,
      activeTag: '',
    };
    const pendingRafs = new Map<number, () => void>();
    let rafSeq = 0;
    const flushRafs = (): void => {
      const batch = [...pendingRafs.values()];
      pendingRafs.clear();
      for (const fn of batch) fn();
    };
    const rootEl = {
      get clientHeight() { return vp.innerHeight; },
      getAttribute: (k: string) => attrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
      style: {
        getPropertyValue: (k: string) => css.get(k) ?? '',
        setProperty: (k: string, v: string) => { css.set(k, v); },
      },
    };
    const win = new EventTarget() as EventTarget & Record<string, unknown>;
    const doc = new EventTarget() as EventTarget & Record<string, unknown>;
    doc['documentElement'] = rootEl;
    Object.defineProperty(doc, 'activeElement', {
      get: () => (vp.activeTag ? { tagName: vp.activeTag, isContentEditable: false } : null),
    });
    const vv = new EventTarget();
    Object.defineProperties(vv, {
      width: { get: () => vp.innerWidth },
      height: { get: () => vp.vvHeight },
      offsetTop: { get: () => vp.vvOffsetTop },
      offsetLeft: { get: () => vp.vvOffsetLeft },
      scale: { get: () => vp.scale },
    });
    Object.defineProperties(win, {
      innerWidth: { get: () => vp.innerWidth },
      innerHeight: { get: () => vp.innerHeight },
      scrollX: { get: () => vp.scrollX },
      scrollY: { get: () => vp.scrollY },
      visualViewport: { get: () => vv },
      document: { value: doc },
    });
    win['top'] = win;
    win['location'] = { origin: 'https://lab.example.com', pathname: '/imp/' };
    win['webkit'] = { messageHandlers: { impHost: { postMessage: () => Promise.resolve({ ok: true }) } } };
    win['scrollTo'] = (x: number, y: number) => {
      scrolls.push([x, y]);
      vp.scrollX = x;
      vp.scrollY = y;
    };
    win['requestAnimationFrame'] = (fn: () => void) => {
      const id = ++rafSeq;
      pendingRafs.set(id, fn);
      return id;
    };
    win['cancelAnimationFrame'] = (id: number) => { pendingRafs.delete(id); };

    const channel = '__imp_kb_ch';
    const token = 'tok_kb';
    const source = extractSwiftBootstrapScript({
      origin: 'https://lab.example.com',
      basePath: '/imp',
      channel,
      token,
      guard: false,
      bootGeneration: null,
      capabilities: ['insets.v1', 'lifecycle.v1'],
    });
    vm.compileFunction(source, ['window', 'document'])(win, doc);
    const emitNativeInsets = (payload: Record<string, unknown>): void => {
      win.dispatchEvent(new CustomEvent(channel, { detail: { token, kind: 'insets', payload } }));
    };

    const rawHost = win['ImpHost'] as {
      insets: { get(): SafeInsets; onChange(fn: (i: SafeInsets) => void): () => void };
    };
    const emittedToOldServer: number[] = [];
    rawHost.insets.onChange((ins) => emittedToOldServer.push(ins.keyboard));

    const clock = makeClock();
    const applied: number[] = [];
    const platform = platformMod.createPlatformAdapter({ host: rawHost });
    const bridge = warmMod.attachNativePlatformBridge({
      platform,
      warmer: noopWarmer,
      rootStyle: rootEl.style,
      rootElement: rootEl,
      hostWindow: win,
      onInsetsApplied: (ins) => applied.push(ins.keyboard),
      getQueuedCount: () => 0,
      isOnline: () => true,
      onPauseSse: () => {},
      onNetworkState: () => {},
      onReopenSse: () => {},
      onDrainOutbox: () => {},
      onResumeWarm: () => {},
      onDeepLink: () => {},
      now: clock.now,
      setTimer: clock.setTimer,
      clearTimer: clock.clearTimer,
    });
    const kbSeenOnBubbleResize: number[] = [];
    win.addEventListener('resize', () => kbSeenOnBubbleResize.push(rawHost.insets.get().keyboard));

    // Initial insets with authoritative hostHeight = 844.
    // Neither BridgeEnvelope nor ios_shell_warm writes :root --imp-inset-kb (<imp-shell> owns it
    // via visualViewport + 100dvh); ImpHost.insets still exposes deduplicated values for older servers.
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(rawHost.insets.get().keyboard, 0);
    assert.equal(attrs.get('data-imp-host-kb'), '0');
    assert.equal(attrs.get('data-imp-host-height'), '844');

    // (a) resize BEFORE insets (interactive-widget=resizes-content 844 -> 508): stays unset on :root, effective 0.
    vp.activeTag = 'TEXTAREA';
    vp.innerHeight = 508;
    vp.vvHeight = 508;
    vp.scrollY = 180;
    win.dispatchEvent(new Event('resize'));
    scrolls.length = 0;
    kbSeenOnBubbleResize.length = 0;
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 336, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined, 'neither BridgeEnvelope nor ios_shell_warm writes :root --imp-inset-kb');
    assert.equal(emittedToOldServer.at(-1), 0, 'BridgeEnvelope must emit effective keyboard inset for older servers');
    assert.equal(rawHost.insets.get().keyboard, 0, 'ImpHost.insets.get() returns effective keyboard inset');
    assert.deepEqual(scrolls, [[0, 0]], 'insets update resets drifted outer window scroll while keyboard is open');
    assert.deepEqual(kbSeenOnBubbleResize, [0], 'insets update dispatches resize once without recursion');

    // (b) Partial shrink (844 -> 608, kb=336) -> effective 100 (never double-subtracted to 0).
    vp.innerHeight = 608;
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 336, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(emittedToOldServer.at(-1), 100);
    assert.equal(rawHost.insets.get().keyboard, 100);

    // (c) Emoji/accessory resize (336 -> 380) at 608 -> effective 144, then full shrink to 464 via resize alone -> 0.
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 380, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(emittedToOldServer.at(-1), 144);
    assert.equal(rawHost.insets.get().keyboard, 144);
    kbSeenOnBubbleResize.length = 0;
    vp.innerHeight = 464;
    vp.vvHeight = 464;
    win.dispatchEvent(new Event('resize'));
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(rawHost.insets.get().keyboard, 0);
    assert.deepEqual(kbSeenOnBubbleResize, [0], 'capture-phase resize updates effective inset before bubble listeners');

    // (d) Blur-before-expand dismiss + rapid re-focus must NOT poison baseline to 464.
    vp.activeTag = '';
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(emittedToOldServer.at(-1), 0);
    vp.activeTag = 'INPUT';
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 380, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(emittedToOldServer.at(-1), 0);

    // (e) Unshrunk viewport (844) with visualViewport pan, keyboardWillChangeFrame(0) while vv is still panned,
    // then silent vv restore on next rAF and duplicate keyboardDidHide insets(0) resync.
    vp.innerHeight = 844;
    vp.vvHeight = 508;
    vp.vvOffsetTop = 200;
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 336, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(emittedToOldServer.at(-1), 336);
    assert.equal(rawHost.insets.get().keyboard, 336);
    vp.activeTag = '';
    scrolls.length = 0;
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-kb'), undefined);
    assert.equal(emittedToOldServer.at(-1), 0);
    assert.ok(scrolls.length >= 1, 'vv.offsetTop > 0 triggers window.scrollTo(0, 0) on dismiss');
    // Simulate silent WebKit visualViewport restore before rAF (no vv.resize event).
    vp.vvHeight = 844;
    vp.vvOffsetTop = 0;
    kbSeenOnBubbleResize.length = 0;
    flushRafs();
    assert.equal(kbSeenOnBubbleResize.length, 1, 'next-rAF settle dispatches resize after silent visualViewport restore');
    // Duplicate keyboardDidHide insets(0) with late scrollY drift still resets scroll, notifies bridge & dispatches resize.
    vp.scrollY = 95;
    applied.length = 0;
    kbSeenOnBubbleResize.length = 0;
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0, hostHeight: 844 });
    assert.equal(vp.scrollY, 0);
    assert.equal(applied.length, 1, 'duplicate insets(0) on keyboardDidHide still triggers onInsetsApplied');
    assert.equal(kbSeenOnBubbleResize.length, 1);

    // (f) Outer window.scroll snaps back when unzoomed, preserved when pinch-zoomed (scale = 1.5).
    vp.scrollY = 120;
    win.dispatchEvent(new Event('scroll'));
    assert.equal(vp.scrollY, 0);
    vp.scale = 1.5;
    vp.scrollY = 140;
    scrolls.length = 0;
    win.dispatchEvent(new Event('scroll'));
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 336, hostHeight: 844 });
    assert.equal(vp.scrollY, 140);
    assert.deepEqual(scrolls, []);
    vp.scale = 1;
    vp.scrollY = 0;
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0, hostHeight: 844 });

    // (f2) iOS 27.3+ resizes-content fires visualViewport.resize WITHOUT window.resize after
    // keyboardWillChangeFrame emitted keyboard: 396 at full height -> re-emits effective 0 once.
    vp.activeTag = 'TEXTAREA';
    vp.innerHeight = 874;
    vp.vvHeight = 874;
    emittedToOldServer.length = 0;
    emitNativeInsets({ top: 62, right: 0, bottom: 34, left: 0, keyboard: 396, hostHeight: 874 });
    assert.deepEqual(emittedToOldServer, [396]);
    vp.innerHeight = 478;
    vp.vvHeight = 478;
    vv.dispatchEvent(new Event('resize'));
    vv.dispatchEvent(new Event('resize'));
    assert.deepEqual(emittedToOldServer, [396, 0], 'visualViewport.resize re-emits effective 0 once without window.resize');
    assert.equal(rawHost.insets.get().keyboard, 0);

    // (f3) Natively resized viewport payload (forNativelyResizedViewport: keyboard=0, bottom=0)
    // never emits non-zero keyboard to legacy listeners even before innerHeight shrinks.
    vp.activeTag = '';
    vp.innerHeight = 874;
    vp.vvHeight = 874;
    emitNativeInsets({ top: 62, right: 0, bottom: 34, left: 0, keyboard: 0, hostHeight: 874 });
    emittedToOldServer.length = 0;
    vp.activeTag = 'TEXTAREA';
    emitNativeInsets({ top: 62, right: 0, bottom: 0, left: 0, keyboard: 0, hostHeight: 874 });
    assert.deepEqual(emittedToOldServer, [0]);
    assert.equal(attrs.get('data-imp-host-kb'), '0');
    assert.equal(css.get('--imp-inset-bottom'), '0px');
    vp.activeTag = '';
    vp.innerHeight = 844;
    vp.vvHeight = 844;
    emitNativeInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0, hostHeight: 844 });
    assert.equal(css.get('--imp-inset-bottom'), '34px');

    // (g) Manual --imp-inset-kb is not clobbered by resize while native keyboard === 0.
    css.set('--imp-inset-kb', '220px');
    win.dispatchEvent(new Event('resize'));
    assert.equal(css.get('--imp-inset-kb'), '220px');
    bridge.dispose();

    // 2. Old iOS host (no data-imp-host-kb / hostHeight, emits raw keyboard: 336, no keyboardDidHide resync) + new server.
    const oldClock = makeClock();
    const oldNative = makeFakeNative();
    const oldCss = new Map<string, string>();
    const oldAttrs = new Map<string, string>();
    const oldVp = { w: 390, h: 844, vvH: 844, vvT: 0, sy: 0, scale: 1, activeTag: '' };
    const oldWin = new EventTarget() as EventTarget & Record<string, unknown>;
    const oldDoc = {
      get activeElement() { return oldVp.activeTag ? { tagName: oldVp.activeTag, isContentEditable: false } : null; },
    };
    Object.defineProperties(oldWin, {
      innerWidth: { get: () => oldVp.w },
      innerHeight: { get: () => oldVp.h },
      scrollX: { value: 0 },
      scrollY: { get: () => oldVp.sy },
      visualViewport: {
        value: {
          get height() { return oldVp.vvH; },
          get offsetTop() { return oldVp.vvT; },
          get offsetLeft() { return 0; },
          get scale() { return oldVp.scale; },
        },
      },
      document: { value: oldDoc },
    });
    oldWin['scrollTo'] = (_x: number, y: number) => { oldVp.sy = y; };
    const oldApplied: number[] = [];
    const oldBridge = warmMod.attachNativePlatformBridge({
      platform: oldNative.platform,
      warmer: noopWarmer,
      rootStyle: {
        getPropertyValue: (k: string) => oldCss.get(k) ?? '',
        setProperty: (k: string, v: string) => { oldCss.set(k, v); },
      },
      rootElement: {
        getAttribute: (k: string) => oldAttrs.get(k) ?? null,
        setAttribute: (k: string, v: string) => { oldAttrs.set(k, v); },
        removeAttribute: (k: string) => { oldAttrs.delete(k); },
      },
      hostWindow: oldWin,
      onInsetsApplied: (ins) => oldApplied.push(ins.keyboard),
      getQueuedCount: () => 0,
      isOnline: () => true,
      onPauseSse: () => {},
      onNetworkState: () => {},
      onReopenSse: () => {},
      onDrainOutbox: () => {},
      onResumeWarm: () => {},
      onDeepLink: () => {},
      now: oldClock.now,
      setTimer: oldClock.setTimer,
      clearTimer: oldClock.clearTimer,
    });
    // Raw insets(336) from an older host must never write/clobber --imp-inset-kb (stays host-set 0px or unset).
    oldVp.activeTag = 'INPUT';
    oldVp.h = 508;
    oldVp.vvH = 508;
    oldWin.dispatchEvent(new Event('resize'));
    oldNative.emitInsets({ top: 44, right: 0, bottom: 34, left: 0, keyboard: 336 });
    assert.equal(oldCss.get('--imp-inset-kb'), undefined);
    oldCss.set('--imp-inset-kb', '0px');
    oldVp.activeTag = '';
    oldNative.emitInsets({ top: 44, right: 0, bottom: 34, left: 0, keyboard: 0 });
    oldVp.activeTag = 'INPUT';
    oldNative.emitInsets({ top: 44, right: 0, bottom: 34, left: 0, keyboard: 336 });
    assert.equal(oldCss.get('--imp-inset-kb'), '0px');
    // Unshrunk dismiss while visualViewport is still panned triggers one-shot settle after 350ms.
    oldVp.h = 844;
    oldVp.vvH = 508;
    oldVp.vvT = 200;
    oldVp.activeTag = '';
    oldNative.emitInsets({ top: 44, right: 0, bottom: 34, left: 0, keyboard: 0 });
    oldApplied.length = 0;
    oldVp.vvH = 844;
    oldVp.vvT = 0;
    oldVp.sy = 60;
    await oldClock.advance(400);
    assert.equal(oldVp.sy, 0);
    assert.deepEqual(oldApplied, [0], 'one-shot settle re-measures after silent visualViewport restore on older hosts');
    oldBridge.dispose();
  });
});
