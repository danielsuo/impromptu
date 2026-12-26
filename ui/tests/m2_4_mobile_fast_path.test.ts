// Deterministic unit, integration & live Chromium CDP tests for M2.4
// (specs/instant-local-ui.md, INV-PERF-MEM-01):
// - ui/core/dist/prefetch.js <= 3,072 B stripped-gz + Swift syntax/contract parity
// - Passive touchstart intent promotion & < 1 ms cancel on touchmove > 8 px Euclidean / touchcancel
// - Extracted BridgeEnvelope.swift Zone B bootstrap + attachNativePlatformBridge -> @imp/core/prefetch
//   (initial seed, spoof-token rejection, early-hint Symbol.for('imp.prefetch.hint.v1') handoff,
//   configurable setter hook across destroy/remount, live mid-session toggles, hot-reload re-push)
// - Frozen capability-gated platform.constraints adapter in ui/core/host/platform.ts
// - Adaptive backdrop-filter fallback (low-power, reduced-transparency, software-composited,
//   update: slow, forced-colors, wide bottombar, untouched desktop)
// - <= 32 MiB thumbnail-only blob ceiling (strict LRU, no passive multi-MB originals) & <= 35 MiB heap
// - Single-RTT GET /api/boot (200 + warm 304 + single-flight reconnect) under 40 ms / 120 ms
//   tailnet RTT + 4x CPU throttling (Node + live Chromium CDP)

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdtempSync, readFileSync, rmSync} from 'node:fs';
import {createServer, type IncomingMessage, type ServerResponse} from 'node:http';
import {registerHooks} from 'node:module';
import type {AddressInfo} from 'node:net';
import {dirname, extname, resolve} from 'node:path';
import {performance} from 'node:perf_hooks';
import {after, describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';
import vm from 'node:vm';
import {gzipSync} from 'node:zlib';

import type {
  BootResponsePayload,
} from '../../plugins/workbench/ui/offline_cache.ts';
import type {
  MediaQueryListLike,
  RootAttributeTarget,
  TouchEventLike,
  TouchEventName,
  TouchEventTargetLike,
  TouchPointLike,
} from '../../plugins/workbench/ui/ios_shell_warm.ts';
import type {PrefetchContext} from '../core/prefetch.ts';
import {
  type CdpClient,
  connectCdp,
  findChromeBin,
  resolveTmpParent,
} from './craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..');
const MIB = 1024 * 1024;
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_BIN =
  !REQUIRE_CDP && process.env['IMP_SKIP_CDP'] === '1' ? null : findChromeBin();

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(
        pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href,
        context,
      );
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(
        pathToFileURL(resolve(REPO_ROOT, 'ui/theme', `${sub}.ts`)).href,
        context,
      );
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(
        pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href,
        context,
      );
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier
        .slice('@imp/components/'.length)
        .replace(/\.js$/, '');
      return nextResolve(
        pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href,
        context,
      );
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js')
        ? specifier.slice(0, -3)
        : !extname(specifier)
          ? specifier
          : '';
      if (base) {
        const cand = resolve(
          dirname(fileURLToPath(context.parentURL)),
          `${base}.ts`,
        );
        if (existsSync(cand)) {
          return nextResolve(pathToFileURL(cand).href, context);
        }
      }
    }
    return nextResolve(specifier, context);
  },
});

const [
  prefetchMod,
  platformMod,
  idbMod,
  ocMod,
  warmMod,
] = await Promise.all([
  import('../core/prefetch.ts'),
  import('../core/host/platform.ts'),
  import('../core/idb.ts'),
  import('../../plugins/workbench/ui/offline_cache.ts'),
  import('../../plugins/workbench/ui/ios_shell_warm.ts'),
]);

const unhandled: unknown[] = [];
function onUnhandled(err: unknown): void {
  unhandled.push(err);
}
process.on('unhandledRejection', onUnhandled);
after(() => {
  process.off('unhandledRejection', onUnhandled);
  assert.deepEqual(unhandled, [], 'expected 0 unhandled promise rejections');
});

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

function shaId(n: number): string {
  return n.toString(16).padStart(64, '0');
}

function createFakeRoot(
  initial: Record<string, string> = {},
): RootAttributeTarget & {
  readonly attrs: Map<string, string>;
  readonly style: {
    getPropertyValue(k: string): string;
    setProperty(k: string, v: string): void;
  };
  hasAttribute(name: string): boolean;
} {
  const attrs = new Map<string, string>(Object.entries(initial));
  const styles = new Map<string, string>();
  return {
    attrs,
    style: {
      getPropertyValue: (k) => styles.get(k) ?? '',
      setProperty: (k, v) => {
        styles.set(k, v);
      },
    },
    getAttribute: (name) => attrs.get(name) ?? null,
    hasAttribute: (name) => attrs.has(name),
    setAttribute: (name, value) => {
      attrs.set(name, value);
    },
    removeAttribute: (name) => {
      attrs.delete(name);
    },
  };
}

function createFakeTouchTarget(): TouchEventTargetLike & {
  readonly registered: Array<{
    type: TouchEventName;
    passive: boolean | undefined;
  }>;
  readonly count: () => number;
  dispatch(type: TouchEventName, ev: TouchEventLike): void;
} {
  const listeners = new Map<TouchEventName, Set<(ev: TouchEventLike) => void>>();
  const registered: Array<{
    type: TouchEventName;
    passive: boolean | undefined;
  }> = [];
  return {
    registered,
    count: () => {
      let total = 0;
      for (const set of listeners.values()) total += set.size;
      return total;
    },
    addEventListener(type, listener, options) {
      registered.push({type, passive: options?.passive});
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(listener);
    },
    removeEventListener(type, listener) {
      listeners.get(type)?.delete(listener);
    },
    dispatch(type, ev) {
      for (const fn of [...(listeners.get(type) ?? [])]) fn(ev);
    },
  };
}

function pt(
  clientX: number,
  clientY: number,
  identifier = 1,
): TouchPointLike {
  return {identifier, clientX, clientY};
}

function assertBalancedSwiftDelimiters(relPath: string): string {
  const src = readFileSync(resolve(REPO_ROOT, relPath), 'utf8');
  const stack: Array<{ch: string; line: number}> = [];
  const pairs: Record<string, string> = {'}': '{', ')': '(', ']': '['};
  let i = 0;
  let line = 1;
  while (i < src.length) {
    const ch = src[i]!;
    const next = src[i + 1];
    if (ch === '\n') {
      line += 1;
      i += 1;
      continue;
    }
    if (ch === '/' && next === '/') {
      while (i < src.length && src[i] !== '\n') i += 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      let depth = 1;
      i += 2;
      while (i < src.length && depth > 0) {
        if (src[i] === '\n') line += 1;
        if (src[i] === '/' && src[i + 1] === '*') {
          depth += 1;
          i += 2;
        } else if (src[i] === '*' && src[i + 1] === '/') {
          depth -= 1;
          i += 2;
        } else {
          i += 1;
        }
      }
      assert.equal(depth, 0, `${relPath}: unterminated block comment`);
      continue;
    }
    if (src.startsWith('"""', i)) {
      i += 3;
      while (i < src.length && !src.startsWith('"""', i)) {
        if (src[i] === '\\') {
          i += 2;
          continue;
        }
        if (src[i] === '\n') line += 1;
        i += 1;
      }
      assert.ok(src.startsWith('"""', i), `${relPath}: unterminated """ string`);
      i += 3;
      continue;
    }
    if (ch === '"') {
      i += 1;
      while (i < src.length && src[i] !== '"') {
        if (src[i] === '\\') {
          i += 2;
          continue;
        }
        i += 1;
      }
      assert.equal(src[i], '"', `${relPath}:${line}: unterminated string`);
      i += 1;
      continue;
    }
    if (ch === '{' || ch === '(' || ch === '[') {
      stack.push({ch, line});
    } else if (ch === '}' || ch === ')' || ch === ']') {
      const top = stack.pop();
      assert.ok(
        top && top.ch === pairs[ch],
        `${relPath}:${line}: unmatched '${ch}' (top=${top?.ch ?? 'none'}@${top?.line ?? 0})`,
      );
    }
    i += 1;
  }
  assert.equal(
    stack.length,
    0,
    `${relPath}: unclosed delimiters ${JSON.stringify(stack)}`,
  );
  return src;
}

const DEFAULT_IOS_CAPS = [
  'auth.session_v1',
  'share.out_v1',
  'haptics.v1',
  'lifecycle.v1',
  'insets.v1',
  'constraints.v1',
  'status_bar.v1',
  'offline.shell_warm_v1',
  'switcher.v1',
];

function extractSwiftBootstrapScript(vars: {
  origin: string;
  basePath: string;
  channel: string;
  token: string;
  capabilities?: string[];
  isDemoContext?: boolean;
  initialConstraints?: {lowData: boolean; lowPower: boolean};
}): string {
  const swift = readFileSync(
    resolve(
      REPO_ROOT,
      'mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift',
    ),
    'utf8',
  );
  const startMarker = '        return """\n';
  const endMarker = '\n        """\n    }\n\n    private static func jsonLiteral';
  const start = swift.indexOf(startMarker);
  const end = swift.indexOf(endMarker, start);
  assert.ok(start >= 0 && end > start, 'missing bootstrap literal');
  const raw = swift
    .slice(start + startMarker.length, end)
    .split('\n')
    .map((line) => (line.startsWith('        ') ? line.slice(8) : line))
    .join('\n');
  const slot = '/* __IMP_HOST_INITIAL_CONSTRAINTS__ */ null';
  assert.ok(raw.includes(slot), 'missing initialConstraintsSlot in bootstrap');
  const substituted = raw
    .replaceAll('\\(originJSON)', JSON.stringify(vars.origin))
    .replaceAll('\\(basePathJSON)', JSON.stringify(vars.basePath))
    .replaceAll('\\(channelJSON)', JSON.stringify(vars.channel))
    .replaceAll('\\(tokenJSON)', JSON.stringify(vars.token))
    .replaceAll('\\(guardFlag)', 'false')
    .replaceAll('\\(bootGenJSON)', 'null')
    .replaceAll(
      '\\(capsJSON)',
      JSON.stringify(vars.capabilities ?? DEFAULT_IOS_CAPS),
    )
    .replaceAll(
      '\\(isDemoContext ? "true" : "false")',
      vars.isDemoContext ? 'true' : 'false',
    )
    .replaceAll(
      '\\(insetsJSON)',
      JSON.stringify({top: 59, right: 0, bottom: 34, left: 0, keyboard: 0}),
    )
    .replaceAll(
      slot,
      JSON.stringify(
        vars.initialConstraints ?? {lowData: false, lowPower: false},
      ),
    );
  const unexpanded = substituted
    .split('\n')
    .filter((line) => /(?:^|[^\\])(?:\\\\)*\\\(/.test(line));
  assert.deepEqual(unexpanded, [], 'unexpanded Swift interpolations');
  assert.ok(!substituted.includes('__IMP_HOST_INITIAL_CONSTRAINTS__'));
  return substituted.replace(/\\\\/g, '\\');
}

function runBootstrapInVm(opts: {
  isSubframe?: boolean;
  capabilities?: string[];
  initialConstraints?: {lowData: boolean; lowPower: boolean};
  channel?: string;
  token?: string;
} = {}) {
  const win = new EventTarget() as EventTarget &
    Record<string, unknown> &
    Record<symbol, unknown>;
  const doc = new EventTarget() as EventTarget & Record<string, unknown>;
  const root = createFakeRoot();
  doc['documentElement'] = root;
  win['top'] = opts.isSubframe ? {} : win;
  win['location'] = {origin: 'https://lab.example.com', pathname: '/imp/'};
  win['webkit'] = {
    messageHandlers: {
      impHost: {
        postMessage: (env: Record<string, unknown>) => {
          if (env['op'] === 'auth.getSessionState') {
            return Promise.resolve({
              authenticated: true,
              expiresAtMs: Date.now() + 600_000,
              deviceId: 'dev_1',
            });
          }
          return Promise.resolve({ok: true});
        },
      },
    },
  };
  const channel = opts.channel ?? '__imp_m24_ch';
  const token = opts.token ?? 'tok_m24_secret';
  const source = extractSwiftBootstrapScript({
    origin: 'https://lab.example.com',
    basePath: '/imp',
    channel,
    token,
    ...(opts.capabilities !== undefined
      ? {capabilities: opts.capabilities}
      : {}),
    ...(opts.initialConstraints !== undefined
      ? {initialConstraints: opts.initialConstraints}
      : {}),
  });
  const fn = vm.compileFunction(source, ['window', 'document']);
  fn(win, doc);
  const emitNative = (
    kind: string,
    payload: unknown = null,
    overrideToken = token,
  ): void => {
    win.dispatchEvent(
      new CustomEvent(channel, {detail: {token: overrideToken, kind, payload}}),
    );
  };
  return {win, doc, root, emitNative, source};
}

function makePendingLoader(
  started: Array<{
    key: string;
    signal: AbortSignal;
    resolve: (v: string) => void;
  }>,
) {
  return (ctx: PrefetchContext): Promise<string> =>
    new Promise<string>((res, rej) => {
      started.push({key: ctx.key, signal: ctx.signal, resolve: res});
      if (ctx.signal.aborted) {
        rej(new DOMException('Aborted', 'AbortError'));
        return;
      }
      ctx.signal.addEventListener(
        'abort',
        () => rej(new DOMException('Aborted', 'AbortError')),
        {once: true},
      );
    });
}

function makeNoopWarmer(events: string[]) {
  return {
    pause: () => events.push('pause'),
    resume: () => events.push('resume'),
    cancel: () => events.push('cancel'),
    reportQueuedCount: () => {},
  };
}

function sanitizeUidTok(uid: string): string {
  return uid.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0';
}
function qhashOf(...parts: string[]): string {
  return createHash('sha256').update(parts.join('\0')).digest('hex').slice(0, 16);
}
function makeWeakEtag(
  domain: string,
  storeUid: string,
  viewerScope: string,
  drev: number,
  vrev: number,
  ...qparts: string[]
): string {
  return `W/"${domain}:${sanitizeUidTok(storeUid)}:${viewerScope}:${drev}:${vrev}:${qhashOf(domain, storeUid, ...qparts)}"`;
}
function weakMatch(inm: string | null | undefined, etag: string): boolean {
  if (!inm) return false;
  const strip = (s: string): string => s.trim().replace(/^W\//i, '');
  const target = strip(etag);
  return inm.split(',').some((c) => strip(c) === target);
}

function makeBootFixture(): {
  uid: string;
  etag: string;
  payload: BootResponsePayload;
} {
  const uid = '01945f2c-8a1b-7000-8000-112233445566';
  const revs: Record<string, number> = {
    channels: 3,
    'feed:main': 5,
    tasks: 4,
    inbox: 2,
    waiting: 1,
    shell: 1,
  };
  const viewerRevs: Record<string, number> = {channels: 1, 'feed:main': 0};
  const etag = makeWeakEtag(
    'boot',
    uid,
    '1122334455667788',
    9,
    1,
    JSON.stringify(revs),
    JSON.stringify(viewerRevs),
  );
  const payload: BootResponsePayload = {
    as_of_seq: 99,
    store_uid: uid,
    schema_version: 7,
    domain_revs: revs,
    viewer_revs: viewerRevs,
    chrome_summary: {
      seq: 99,
      store_id: 'default',
      waiting_count: 1,
      waiting_for_me_count: 1,
      open_approvals: 0,
      active_tasks: 2,
      tasks: null,
    },
    active_seed: {
      view: 'chat',
      channel: 'main',
      channels: [{id: 'main', unread: 0}],
      feed: {
        channel: 'main',
        limit: 50,
        has_more: false,
        messages: [{id: 'm1', body: 'hello tailnet'}],
      },
    },
  };
  return {uid, etag, payload};
}

async function allocPort(): Promise<number> {
  const s = createServer();
  await new Promise<void>((r) => s.listen(0, '127.0.0.1', r));
  const port = (s.address() as AddressInfo).port;
  await new Promise<void>((r) => s.close(() => r()));
  return port;
}

async function waitForPageWs(cdpPort: number): Promise<string> {
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`http://127.0.0.1:${cdpPort}/json/list`);
      if (res.ok) {
        const list = (await res.json()) as Array<{
          type?: string;
          webSocketDebuggerUrl?: string;
        }>;
        const page = list.find(
          (t) => t.type === 'page' && t.webSocketDebuggerUrl,
        );
        if (page?.webSocketDebuggerUrl) return page.webSocketDebuggerUrl;
      }
    } catch {
      // Chrome still starting.
    }
    await sleep(50);
  }
  throw new Error(`Timed out waiting for Chrome CDP on port ${cdpPort}`);
}

describe('M2.4 mobile / WKWebView & remote-tailnet fast path', () => {
  it('1. keeps prefetch.js <= 3,072 B stripped-gz and satisfies iOS Swift bridge/syntax parity', () => {
    const rawPrefetch = readFileSync(
      resolve(REPO_ROOT, 'ui/core/dist/prefetch.js'),
      'utf8',
    );
    const stripped = rawPrefetch.replace(/^\s*\/\/[^\n]*\n/gm, '').trim();
    const gz = gzipSync(Buffer.from(stripped, 'utf8'), {level: 9});
    gz.writeUInt32LE(0, 4);
    assert.ok(
      gz.byteLength <= 3072,
      `prefetch.js stripped-gz ${gz.byteLength} B exceeds 3,072 B`,
    );

    const constants = assertBalancedSwiftDelimiters(
      'mobile/ios/Sources/ImpromptuIOSCore/Constants.swift',
    );
    const offlineBoot = assertBalancedSwiftDelimiters(
      'mobile/ios/Sources/ImpromptuIOSCore/OfflineBoot.swift',
    );
    const bridge = assertBalancedSwiftDelimiters(
      'mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift',
    );
    const zoneA = assertBalancedSwiftDelimiters(
      'mobile/ios/App/ZoneAWebView.swift',
    );
    const ivm = assertBalancedSwiftDelimiters(
      'mobile/ios/App/InstanceViewManager.swift',
    );
    const demo = assertBalancedSwiftDelimiters(
      'mobile/ios/App/EmbeddedDemoServer.swift',
    );
    const rootVc = assertBalancedSwiftDelimiters(
      'mobile/ios/App/RootViewController.swift',
    );
    assertBalancedSwiftDelimiters(
      'mobile/ios/Tests/ImpromptuIOSCoreTests/HostConstraintsBridgeTests.swift',
    );

    // Capability & budget constant parity with TS.
    assert.equal(warmMod.MAX_MOBILE_JS_HEAP_BYTES, 35 * MIB);
    assert.equal(warmMod.MAX_MOBILE_THUMB_BLOB_CACHE_BYTES, 32 * MIB);
    assert.equal(warmMod.MAX_MOBILE_THUMB_BLOB_ENTRY_BYTES, 1 * MIB);
    assert.equal(warmMod.TOUCH_PREFETCH_SLOP_PX, 8);
    assert.equal(
      constants.match(/"constraints\.v1"/g)?.length,
      2,
      'constraints.v1 must appear in both impHostCapabilities and impHostDemoCapabilities',
    );
    assert.match(constants, /maxMobileJSHeapBytes:\s*Int64\s*=\s*35 \* 1024 \* 1024/);
    assert.match(constants, /maxMobileThumbBlobCacheBytes:\s*Int64\s*=\s*32 \* 1024 \* 1024/);
    assert.match(constants, /maxMobileThumbBlobEntryBytes:\s*Int64\s*=\s*1 \* 1024 \* 1024/);

    // Swift reactivity & attribute-before-modifier grammar checks.
    assert.match(offlineBoot, /public struct HostConstraints:\s*Equatable,\s*Sendable/);
    assert.match(offlineBoot, /public var hostConstraints:\s*HostConstraints/);
    assert.match(zoneA, /final class NetworkEnvironmentMonitor:\s*NSObject/);
    assert.match(zoneA, /path\.isConstrained/);
    assert.match(zoneA, /ProcessInfo\.processInfo\.isLowPowerModeEnabled/);
    assert.match(zoneA, /\.NSProcessInfoPowerStateDidChange/);
    assert.match(zoneA, /@objc nonisolated private func handlePowerStateDidChange/);
    assert.doesNotMatch(zoneA, /nonisolated\s+@objc/);
    assert.match(bridge, /case hostConstraints\(HostConstraints\)/);
    assert.match(bridge, /initialConstraints:\s*HostConstraints\s*=\s*\.none/);

    // Re-push on initial load, didCommit, didFinish, hot-reload, resume, and sceneDidBecomeActive.
    assert.match(ivm, /func webView\([^)]*didCommit[^)]*\)\s*\{[\s\S]*?updateConstraints\(constraints\)/);
    assert.match(ivm, /func webView\([^)]*didFinish[^)]*\)\s*\{[\s\S]*?updateConstraints\(constraints\)/);
    assert.match(ivm, /slot\.updateConstraints\(env\.hostConstraints\)/);
    assert.match(demo, /func webView\([^)]*didCommit[^)]*\)\s*\{\s*applyConstraintsIfLoaded\(\)/);
    assert.match(demo, /func webView\([^)]*didFinish[^)]*\)\s*\{\s*applyConstraintsIfLoaded\(\)/);
    assert.match(demo, /initialConstraints:\s*latestConstraints/);
    assert.match(rootVc, /networkMonitor\.onConstraintsChanged/);
    assert.match(rootVc, /func handleSceneDidBecomeActive\(\)\s*\{[\s\S]*?syncHostConstraints\(networkMonitor\.currentConstraints\(\)\)/);
    assert.match(rootVc, /emitZoneAEvent\(\.hostConstraints\(constraints\)\)/);
  });

  it('2. promotes intent on passive touchstart and cancels in < 1 ms on touchmove > 8 px / touchcancel / multitouch', async () => {
    const target = createFakeTouchTarget();
    const started: Array<{
      key: string;
      signal: AbortSignal;
      resolve: (v: string) => void;
    }> = [];
    const cancels: Array<{
      key: string | null;
      reason: string;
      distancePx: number;
    }> = [];
    let currentKey = '/api/feed?channel=alpha';
    let currentDwell: number | undefined;
    const pf = prefetchMod.createPrefetchScheduler({
      authState: 'authenticated',
      bootQuiescent: true,
      minFreshMs: 0,
    });
    const handle = warmMod.attachTouchPrefetchIntent({
      target,
      scheduler: pf,
      resolve: () => ({
        key: currentKey,
        loader: makePendingLoader(started),
        ...(currentDwell !== undefined ? {opts: {dwellMs: currentDwell}} : {}),
      }),
      onCancel: (info) => cancels.push(info),
    });

    // All 4 touch listeners MUST be passive.
    assert.deepEqual(
      target.registered.map((r) => [r.type, r.passive]),
      [
        ['touchstart', true],
        ['touchmove', true],
        ['touchcancel', true],
        ['touchend', true],
      ],
    );

    // Exact <= 8 px Euclidean boundaries stay alive and survive touchend for consume().
    target.dispatch('touchstart', {touches: [pt(0, 0)], changedTouches: [pt(0, 0)]});
    assert.equal(handle.activeKey, '/api/feed?channel=alpha');
    assert.equal(pf.stats().inFlight, 1);
    for (const [dx, dy] of [[8, 0], [0, -8], [4.8, 6.4], [-5, 6]] as const) {
      assert.ok(Math.hypot(dx, dy) <= 8);
      target.dispatch('touchmove', {
        touches: [pt(dx, dy)],
        changedTouches: [pt(dx, dy)],
      });
      assert.equal(started[0]!.signal.aborted, false, `(${dx},${dy}) must not cancel`);
    }
    // Unrelated finger identifier and non-finite coords are ignored.
    target.dispatch('touchmove', {touches: [pt(0, 0)], changedTouches: [pt(500, 500, 99)]});
    target.dispatch('touchmove', {touches: [pt(Number.NaN, 0)], changedTouches: [pt(Number.NaN, 0)]});
    assert.equal(started[0]!.signal.aborted, false);
    // touchend within 8 px disarms without cancelling -> click consumes cleanly.
    target.dispatch('touchend', {touches: [], changedTouches: [pt(4, 4)]});
    assert.equal(handle.activeKey, null);
    assert.equal(started[0]!.signal.aborted, false);
    const consumed = pf.consume('/api/feed?channel=alpha');
    assert.ok(consumed);
    started[0]!.resolve('ok-alpha');
    assert.equal(await consumed, 'ok-alpha');
    assert.equal(pf.stats().hits, 1);

    // Strictly > 8 px (diagonal 6,6 = 8.485, 8.01, -8.01) cancels synchronously and stays disarmed.
    for (const [idx, [dx, dy]] of ([[6, 6], [8.01, 0], [0, -8.01]] as const).entries()) {
      currentKey = `/api/feed?channel=slop-${idx}`;
      const before = started.length;
      target.dispatch('touchstart', {touches: [pt(50, 50)], changedTouches: [pt(50, 50)]});
      assert.equal(started.length, before + 1);
      target.dispatch('touchmove', {
        touches: [pt(50 + dx, 50 + dy)],
        changedTouches: [pt(50 + dx, 50 + dy)],
      });
      assert.equal(started[before]!.signal.aborted, true, `(${dx},${dy}) must abort synchronously`);
      assert.equal(pf.stats().inFlight, 0);
      assert.equal(handle.activeKey, null);
      // Moving back to origin stays cancelled with 0 re-fetches.
      target.dispatch('touchmove', {touches: [pt(50, 50)], changedTouches: [pt(50, 50)]});
      assert.equal(started.length, before + 1);
    }

    // < 1 ms cancellation latency across 20 flick-scroll rows (0 completed).
    const latencies: number[] = [];
    const completedBefore = pf.stats().completed;
    for (let i = 0; i < 20; i += 1) {
      currentKey = `/api/feed?channel=flick-${i}`;
      const before = started.length;
      target.dispatch('touchstart', {touches: [pt(20, 200)], changedTouches: [pt(20, 200)]});
      const t0 = performance.now();
      target.dispatch('touchmove', {touches: [pt(20, 175)], changedTouches: [pt(20, 175)]});
      const dt = performance.now() - t0;
      assert.equal(started[before]!.signal.aborted, true);
      latencies.push(dt);
    }
    latencies.sort((a, b) => a - b);
    const medianMs = latencies[Math.floor(latencies.length / 2)]!;
    assert.ok(medianMs < 1, `expected median slop cancel < 1 ms, got ${medianMs.toFixed(3)} ms`);
    assert.equal(pf.stats().completed, completedBefore);

    // touchcancel ignores unrelated identifier, cancels tracked identifier.
    currentKey = '/api/feed?channel=tc';
    let idx = started.length;
    target.dispatch('touchstart', {touches: [pt(10, 10, 7)], changedTouches: [pt(10, 10, 7)]});
    target.dispatch('touchcancel', {touches: [pt(10, 10, 7)], changedTouches: [pt(10, 10, 8)]});
    assert.equal(started[idx]!.signal.aborted, false);
    target.dispatch('touchcancel', {touches: [], changedTouches: [pt(10, 10, 7)]});
    assert.equal(started[idx]!.signal.aborted, true);

    // Multi-touch (pinch) cancels active intent and refuses to start a new one.
    currentKey = '/api/feed?channel=pinch';
    idx = started.length;
    target.dispatch('touchstart', {touches: [pt(10, 10, 1)], changedTouches: [pt(10, 10, 1)]});
    target.dispatch('touchstart', {
      touches: [pt(10, 10, 1), pt(80, 80, 2)],
      changedTouches: [pt(80, 80, 2)],
    });
    assert.equal(started[idx]!.signal.aborted, true);
    assert.equal(started.length, idx + 1);

    // Coalesced touchend > 8 px cancels immediately.
    currentKey = '/api/feed?channel=coalesced';
    idx = started.length;
    target.dispatch('touchstart', {touches: [pt(0, 0)], changedTouches: [pt(0, 0)]});
    target.dispatch('touchend', {touches: [], changedTouches: [pt(0, 12)]});
    assert.equal(started[idx]!.signal.aborted, true);

    // Second single-touch on a different row supersedes and cancels the first.
    currentKey = '/api/feed?channel=row-a';
    idx = started.length;
    target.dispatch('touchstart', {touches: [pt(0, 0)], changedTouches: [pt(0, 0)]});
    currentKey = '/api/feed?channel=row-b';
    target.dispatch('touchstart', {touches: [pt(0, 40)], changedTouches: [pt(0, 40)]});
    assert.equal(started[idx]!.signal.aborted, true);
    assert.equal(started[idx + 1]!.signal.aborted, false);
    // Already-consumed navigation is NOT aborted by touchmove > 8 px.
    const rowBConsumed = pf.consume('/api/feed?channel=row-b');
    assert.ok(rowBConsumed);
    target.dispatch('touchmove', {touches: [pt(0, 100)], changedTouches: [pt(0, 100)]});
    assert.equal(started[idx + 1]!.signal.aborted, false);
    started[idx + 1]!.resolve('ok-b');
    assert.equal(await rowBConsumed, 'ok-b');

    // Optional dwellMs > 0: flick-scroll fires 0 requests; quick tap promotes on touchend.
    currentDwell = 50;
    const beforeDwell = started.length;
    for (let i = 0; i < 10; i += 1) {
      currentKey = `/api/feed?channel=dwell-flick-${i}`;
      target.dispatch('touchstart', {touches: [pt(0, 0)], changedTouches: [pt(0, 0)]});
      target.dispatch('touchmove', {touches: [pt(0, 15)], changedTouches: [pt(0, 15)]});
    }
    assert.equal(started.length, beforeDwell, 'dwell flick-scroll must fire 0 requests');
    currentKey = '/api/feed?channel=dwell-tap';
    target.dispatch('touchstart', {touches: [pt(0, 0)], changedTouches: [pt(0, 0)]});
    assert.equal(started.length, beforeDwell);
    target.dispatch('touchend', {touches: [], changedTouches: [pt(2, 2)]});
    assert.equal(started.length, beforeDwell + 1);
    pf.cancel();

    // Rejected intent under lowData does not arm cancellation.
    currentDwell = undefined;
    pf.setHostConstraintHint({lowData: true});
    currentKey = '/api/feed?channel=blocked';
    target.dispatch('touchstart', {touches: [pt(0, 0)], changedTouches: [pt(0, 0)]});
    assert.equal(handle.activeKey, null);
    pf.setHostConstraintHint({lowData: false});

    handle.dispose();
    assert.equal(target.count(), 0);
    assert.ok(cancels.some((c) => c.reason === 'slop'));
    assert.ok(cancels.some((c) => c.reason === 'touchcancel'));
    assert.ok(cancels.some((c) => c.reason === 'multitouch'));
    assert.ok(cancels.some((c) => c.reason === 'superseded'));

    // Document-level cancelAllOnSlop cancels pointerdown-promoted intent once, then lets lookahead run.
    const docTarget = createFakeTouchTarget();
    const docGuard = warmMod.attachTouchPrefetchIntent({
      target: docTarget,
      scheduler: pf,
      cancelAllOnSlop: true,
    });
    idx = started.length;
    assert.equal(
      pf.intent('/api/feed?channel=pd', makePendingLoader(started), {source: 'pointerdown'}),
      true,
    );
    docTarget.dispatch('touchstart', {touches: [pt(10, 10)], changedTouches: [pt(10, 10)]});
    docTarget.dispatch('touchmove', {touches: [pt(10, 30)], changedTouches: [pt(10, 30)]});
    assert.equal(started[idx]!.signal.aborted, true);
    const laIdx = started.length;
    assert.equal(
      pf.lookahead('/api/feed?channel=main&cursor=2', makePendingLoader(started), {
        remaining: 100,
        viewport: 800,
      }),
      true,
    );
    docTarget.dispatch('touchmove', {touches: [pt(10, 120)], changedTouches: [pt(10, 120)]});
    assert.equal(started[laIdx]!.signal.aborted, false, 'lookahead after slop disarm must continue');
    docGuard.dispose();
    pf.dispose();
    await sleep(0);
  });

  it('3. bridges extracted BridgeEnvelope.swift Zone B constraints (initial, spoof, early-hint, live toggle, hot-reload)', async () => {
    // 3a. Initial .atDocumentStart seed + spoof rejection + early-hint setter hook across destroy/remount.
    const vm1 = runBootstrapInVm({
      initialConstraints: {lowData: true, lowPower: true},
    });
    assert.equal(vm1.root.getAttribute('data-low-data'), 'true');
    assert.equal(vm1.root.getAttribute('data-low-power'), 'true');
    const cachedHint = vm1.win[warmMod.PREFETCH_HINT_SYMBOL];
    assert.deepEqual(cachedHint, {lowData: true, lowPower: true});
    assert.equal(Object.isFrozen(cachedHint), true);
    assert.deepEqual(warmMod.getHostConstraintHint(vm1.win), {
      lowData: true,
      lowPower: true,
    });

    // Spoofed event with wrong token MUST be ignored.
    vm1.emitNative('constraints', {lowData: false, lowPower: false}, 'wrong_token');
    assert.equal(vm1.root.getAttribute('data-low-data'), 'true');
    assert.equal(vm1.root.getAttribute('data-low-power'), 'true');

    const platform = platformMod.createPlatformAdapter({
      host: vm1.win['ImpHost'],
      window: vm1.win as unknown as Window,
      document: vm1.doc as unknown as Document,
    });
    assert.equal(platform.kind, 'ios');
    assert.equal(platform.capabilities.has('constraints.v1'), true);

    const events: string[] = [];
    const seenHints: Array<{lowData: boolean; lowPower: boolean}> = [];
    const thumbCache = warmMod.createMobileThumbBlobCache({getHeapUsedBytes: () => null});
    assert.equal(
      thumbCache.put({key: `thumb:320:${shaId(1)}`, mime: 'image/webp', size: 1024}).ok,
      true,
    );
    const bridge = warmMod.attachNativePlatformBridge({
      platform,
      warmer: makeNoopWarmer(events),
      rootStyle: vm1.root.style,
      rootElement: vm1.root,
      hostWindow: vm1.win,
      globalScope: vm1.win,
      touchTarget: null,
      matchMedia: null,
      thumbCache,
      getHeapUsedBytes: () => null,
      getQueuedCount: () => 0,
      isOnline: () => true,
      onNetworkState: () => {},
      onReopenSse: () => {},
      onDrainOutbox: () => {},
      onResumeWarm: () => {},
      onDeepLink: () => {},
      onMemoryWarning: () => events.push('memwarn'),
      onConstraintsChange: (h) => seenHints.push(h),
    });
    assert.deepEqual(bridge.getHostConstraints(), {lowData: true, lowPower: true});
    assert.deepEqual(seenHints, [{lowData: true, lowPower: true}]);

    // Scheduler registered AFTER early native push is suppressed synchronously via setter hook.
    const started: Array<{
      key: string;
      signal: AbortSignal;
      resolve: (v: string) => void;
    }> = [];
    const pf1 = prefetchMod.createPrefetchScheduler({
      authState: 'authenticated',
      bootQuiescent: true,
    });
    vm1.win[warmMod.PREFETCH_SCHEDULER_SYMBOL] = pf1;
    assert.equal(
      pf1.intent('/api/tasks', makePendingLoader(started), {source: 'pointerdown'}),
      false,
    );
    assert.equal(started.length, 0);

    // M2.2 destroy() clears to undefined, then remount registers pf2 -> still suppressed immediately.
    vm1.win[warmMod.PREFETCH_SCHEDULER_SYMBOL] = undefined;
    pf1.dispose();
    const pf2 = prefetchMod.createPrefetchScheduler({
      authState: 'authenticated',
      bootQuiescent: true,
    });
    vm1.win[warmMod.PREFETCH_SCHEDULER_SYMBOL] = pf2;
    assert.equal(
      pf2.intent('/api/tasks', makePendingLoader(started), {source: 'pointerdown'}),
      false,
    );

    // Non-boolean truthy payload normalizes strictly to false/false (unblocks prefetch).
    vm1.emitNative('constraints', {lowData: 'true', lowPower: 1});
    assert.deepEqual(bridge.getHostConstraints(), {lowData: false, lowPower: false});
    assert.equal(vm1.root.getAttribute('data-low-data'), null);
    assert.equal(vm1.root.getAttribute('data-low-power'), null);

    // Launch in-flight prefetch, then toggle Wi-Fi -> Low Data Cellular mid-session.
    assert.equal(
      pf2.intent('/api/tasks', makePendingLoader(started), {source: 'pointerdown'}),
      true,
    );
    assert.equal(started.length, 1);
    vm1.emitNative('constraints', {lowData: true, lowPower: false});
    assert.equal(started[0]!.signal.aborted, true);
    assert.equal(vm1.root.getAttribute('data-low-data'), 'true');
    assert.equal(vm1.root.getAttribute('data-low-power'), null);
    assert.equal(
      pf2.lookahead('/api/feed?c=2', makePendingLoader(started), {remaining: 10, viewport: 800}),
      false,
    );
    assert.equal(pf2.idleWarm(['/api/inbox'], makePendingLoader(started)), 0);

    // Switch to Low Power Mode only -> still suppressed, [data-low-power] active.
    vm1.emitNative('constraints', {lowData: false, lowPower: true});
    assert.equal(vm1.root.getAttribute('data-low-data'), null);
    assert.equal(vm1.root.getAttribute('data-low-power'), 'true');
    assert.equal(
      pf2.intent('/api/inbox', makePendingLoader(started), {source: 'pointerdown'}),
      false,
    );

    // Delete + syncHostConstraints() re-installs hook and pageshow/DOMContentLoaded re-applies attrs.
    delete vm1.win[warmMod.PREFETCH_SCHEDULER_SYMBOL];
    vm1.root.removeAttribute('data-low-power');
    vm1.win.dispatchEvent(new Event('pageshow'));
    assert.equal(vm1.root.getAttribute('data-low-power'), 'true');
    const pf3 = prefetchMod.createPrefetchScheduler({
      authState: 'authenticated',
      bootQuiescent: true,
    });
    vm1.win[warmMod.PREFETCH_SCHEDULER_SYMBOL] = pf3;
    assert.equal(
      pf3.intent('/api/inbox', makePendingLoader(started), {source: 'pointerdown'}),
      false,
    );

    // Restore normal -> prefetch resumes; memoryWarning cancels warmer + prefetch + clears thumbCache.
    vm1.emitNative('constraints', {lowData: false, lowPower: false});
    assert.equal(
      pf3.intent('/api/inbox', makePendingLoader(started), {source: 'pointerdown'}),
      true,
    );
    vm1.emitNative('memoryWarning');
    assert.equal(started[1]!.signal.aborted, true);
    assert.equal(thumbCache.stats().entries, 0);
    assert.deepEqual(events, ['cancel', 'memwarn']);

    // Offline network event cancels warmer + prefetch.
    assert.equal(
      pf3.intent('/api/models', makePendingLoader(started), {source: 'pointerdown'}),
      true,
    );
    vm1.emitNative('network', {online: false});
    assert.equal(started[2]!.signal.aborted, true);

    // Dispose restores plain writable data property (and deletes when undefined).
    bridge.dispose();
    const descAfter = Object.getOwnPropertyDescriptor(
      vm1.win,
      warmMod.PREFETCH_SCHEDULER_SYMBOL,
    );
    assert.equal(descAfter?.get, undefined);
    assert.equal(descAfter?.value, pf3);
    pf2.dispose();
    pf3.dispose();

    // 3b. Simulated hot-reload / navigation with updated initialConstraints + 0-ms hint seeding.
    const vmReload = runBootstrapInVm({
      initialConstraints: {lowData: false, lowPower: true},
    });
    const pfSeeded = prefetchMod.createPrefetchScheduler({
      authState: 'authenticated',
      bootQuiescent: true,
      hostConstraints: vmReload.win[warmMod.PREFETCH_HINT_SYMBOL] as {
        lowData?: boolean;
        lowPower?: boolean;
      },
    });
    assert.equal(
      pfSeeded.intent('/api/tasks', makePendingLoader(started), {source: 'pointerdown'}),
      false,
    );
    vmReload.root.removeAttribute('data-low-power');
    vmReload.doc.dispatchEvent(new Event('DOMContentLoaded'));
    assert.equal(vmReload.root.getAttribute('data-low-power'), 'true');
    pfSeeded.dispose();

    // 3c. Subframe and missing constraints.v1 capability stay inert.
    const vmSub = runBootstrapInVm({
      isSubframe: true,
      initialConstraints: {lowData: true, lowPower: true},
    });
    assert.equal(vmSub.win['ImpHost'], undefined);
    assert.equal(vmSub.root.getAttribute('data-low-power'), null);

    const vmNoCap = runBootstrapInVm({
      capabilities: DEFAULT_IOS_CAPS.filter((c) => c !== 'constraints.v1'),
      initialConstraints: {lowData: true, lowPower: true},
    });
    assert.equal(vmNoCap.root.getAttribute('data-low-power'), null);
    assert.equal(vmNoCap.win[warmMod.PREFETCH_HINT_SYMBOL], undefined);
    vmNoCap.emitNative('constraints', {lowData: true, lowPower: true});
    assert.equal(vmNoCap.root.getAttribute('data-low-power'), null);
    await sleep(0);
  });

  it('4. exposes frozen capability-gated platform.constraints in ui/core/host/platform.ts', () => {
    const web = platformMod.createPlatformAdapter({
      host: null,
      window: null,
      document: null,
      navigator: null,
    });
    assert.equal(Object.isFrozen(web.constraints), true);
    assert.deepEqual(web.constraints.get(), {lowData: false, lowPower: false});
    assert.equal(Object.isFrozen(web.constraints.get()), true);
    const webUnsub = web.constraints.onChange(() => {
      assert.fail('web fallback must never emit native constraints');
    });
    webUnsub();

    let raw: unknown = {lowData: 'true', lowPower: 1};
    const listeners = new Set<(x: unknown) => void>();
    const makeHost = (caps: string[]) => ({
      kind: 'ios',
      bridgeVersion: 1,
      capabilities: caps,
      constraints: {
        get: () => raw,
        onChange: (cb: (x: unknown) => void) => {
          listeners.add(cb);
          return () => {
            listeners.delete(cb);
          };
        },
      },
    });

    // Missing constraints.v1 capability stays inert even when host exposes constraints.
    raw = {lowData: true, lowPower: true};
    const noCap = platformMod.createPlatformAdapter({
      host: makeHost(['lifecycle.v1']),
      window: null,
      document: null,
      navigator: null,
    });
    assert.deepEqual(noCap.constraints.get(), {lowData: false, lowPower: false});
    const noCapUnsub = noCap.constraints.onChange(() => {
      assert.fail('missing constraints.v1 must not subscribe');
    });
    assert.equal(listeners.size, 0);
    noCapUnsub();

    // With constraints.v1, only strict boolean `true` enables either flag.
    raw = {lowData: 'true', lowPower: 1};
    const ios = platformMod.createPlatformAdapter({
      host: makeHost(['lifecycle.v1', 'constraints.v1']),
      window: null,
      document: null,
      navigator: null,
    });
    assert.equal(Object.isFrozen(ios.constraints), true);
    assert.deepEqual(ios.constraints.get(), {lowData: false, lowPower: false});

    const seen: Array<{lowData: boolean; lowPower: boolean}> = [];
    const unsub = ios.constraints.onChange((c) => {
      assert.equal(Object.isFrozen(c), true);
      seen.push(c);
    });
    assert.equal(listeners.size, 1);
    for (const payload of [
      {lowData: true, lowPower: 'yes'},
      {lowData: false, lowPower: true},
      null,
      ['true'],
      {lowData: true, lowPower: true},
    ]) {
      raw = payload;
      for (const fn of listeners) fn(payload);
    }
    assert.deepEqual(seen, [
      {lowData: true, lowPower: false},
      {lowData: false, lowPower: true},
      {lowData: false, lowPower: false},
      {lowData: false, lowPower: false},
      {lowData: true, lowPower: true},
    ]);
    assert.deepEqual(ios.constraints.get(), {lowData: true, lowPower: true});
    unsub();
    assert.equal(listeners.size, 0);
  });

  it('5. detects software compositors without WebGL boot and enforces clean adaptive backdrop-filter CSS', () => {
    for (const sw of [
      'ANGLE (Vulkan 1.3.0 (SwiftShader Device))',
      'llvmpipe (LLVM 17.0.6, 256 bits)',
      'softpipe',
      'Microsoft Basic Render Driver',
      'Mesa Offscreen',
      'Apple Software Renderer',
      'Software WebGL',
    ]) {
      assert.equal(warmMod.isSoftwareCompositorRenderer(sw), true, sw);
    }
    for (const hw of [
      'Apple GPU',
      'Apple M3 Pro',
      'NVIDIA GeForce RTX 4090',
      'Intel Iris Xe Graphics',
      '',
      null,
      undefined,
    ]) {
      assert.equal(warmMod.isSoftwareCompositorRenderer(hw), false, String(hw));
    }

    let probeCalls = 0;
    assert.equal(
      warmMod.detectSoftwareCompositor({
        softwareCompositor: false,
        matchMedia: () => ({matches: true}),
        probeRenderer: () => {
          probeCalls += 1;
          return 'llvmpipe';
        },
      }),
      false,
    );
    assert.equal(probeCalls, 0);
    assert.equal(
      warmMod.detectSoftwareCompositor({
        matchMedia: (q) => ({matches: q === '(update: slow)'}),
      }),
      true,
    );
    assert.equal(
      warmMod.detectSoftwareCompositor({
        matchMedia: () => ({matches: false}),
        probeRenderer: () => 'SwiftShader',
      }),
      true,
    );

    const root = createFakeRoot();
    warmMod.applyAdaptiveBlurAttrs(root, {
      lowPower: true,
      softwareCompositor: true,
      reducedTransparency: true,
    });
    assert.equal(root.getAttribute('data-low-power'), 'true');
    assert.equal(root.getAttribute('data-compositor'), 'software');
    assert.equal(root.getAttribute('data-reduced-transparency'), 'true');
    warmMod.applyAdaptiveBlurAttrs(root, {softwareCompositor: false});
    assert.equal(root.getAttribute('data-compositor'), null);
    assert.equal(root.getAttribute('data-low-power'), 'true');

    // Dynamic (update: slow) listener in attachNativePlatformBridge.
    const vmEnv = runBootstrapInVm();
    const platform = platformMod.createPlatformAdapter({
      host: vmEnv.win['ImpHost'],
      window: vmEnv.win as unknown as Window,
      document: vmEnv.doc as unknown as Document,
    });
    let slowMatches = false;
    const mqListeners = new Set<() => void>();
    const mq: MediaQueryListLike = {
      get matches() {
        return slowMatches;
      },
      addEventListener: (_t, fn) => mqListeners.add(fn),
      removeEventListener: (_t, fn) => mqListeners.delete(fn),
    };
    const bridge = warmMod.attachNativePlatformBridge({
      platform,
      warmer: makeNoopWarmer([]),
      rootElement: vmEnv.root,
      hostWindow: vmEnv.win,
      globalScope: vmEnv.win,
      touchTarget: null,
      matchMedia: () => mq,
      getHeapUsedBytes: () => null,
      getQueuedCount: () => 0,
      isOnline: () => true,
      onNetworkState: () => {},
      onReopenSse: () => {},
      onDrainOutbox: () => {},
      onResumeWarm: () => {},
      onDeepLink: () => {},
    });
    assert.equal(vmEnv.root.getAttribute('data-compositor'), null);
    slowMatches = true;
    for (const fn of mqListeners) fn();
    assert.equal(vmEnv.root.getAttribute('data-compositor'), 'software');
    slowMatches = false;
    for (const fn of mqListeners) fn();
    assert.equal(vmEnv.root.getAttribute('data-compositor'), null);
    bridge.dispose();
    assert.equal(mqListeners.size, 0);

    // Static CSS gate on ui/theme/base.css and packed ui/dist/boot.css.
    const baseCss = readFileSync(resolve(REPO_ROOT, 'ui/theme/base.css'), 'utf8');
    const widgetsIdx = baseCss.indexOf('@layer widgets {');
    assert.ok(widgetsIdx >= 0, 'base.css must contain @layer widgets fallback');
    const block = baseCss.slice(widgetsIdx);
    assert.doesNotMatch(block, /!important/);
    assert.doesNotMatch(baseCss, /(?<![-\w])(?:-webkit-)?backdrop-filter\s*:(?!\s*none\b)/);
    const bootCss = readFileSync(resolve(REPO_ROOT, 'ui/dist/boot.css'), 'utf8');
    for (const needle of [
      'data-low-power',
      'data-compositor',
      'data-reduced-transparency',
      'prefers-reduced-transparency',
      'update:slow',
    ]) {
      const normalized = bootCss.replace(/\s+/g, '');
      assert.ok(normalized.includes(needle), `boot.css missing ${needle}`);
    }
  });

  it('6. enforces <= 32 MiB thumbnail-only blob LRU ceiling and <= 35 MiB JS heap budget', async () => {
    const id1 = shaId(1);
    assert.deepEqual(
      warmMod.classifyMobileBlobUrl(`/imp/api/blobs/${id1}?w=320`, 'https://lab.example.com', '/imp'),
      {kind: 'thumbnail', blobId: id1, width: 320, key: `thumb:320:${id1}`},
    );
    assert.deepEqual(
      warmMod.classifyMobileBlobUrl(`/api/blobs/${id1}?w=640&store_id=s1`),
      {kind: 'thumbnail', blobId: id1, width: 640, key: `thumb:640:${id1}`},
    );
    assert.deepEqual(warmMod.classifyMobileBlobUrl(`/api/blobs/${id1}`), {
      kind: 'original',
      blobId: id1,
    });
    assert.deepEqual(warmMod.classifyMobileBlobUrl(`/api/blobs/${id1}?w=4096`), {
      kind: 'original',
      blobId: id1,
    });
    assert.deepEqual(
      warmMod.classifyMobileBlobUrl(`https://evil.example/api/blobs/${id1}?w=320`, 'https://lab.example.com'),
      {kind: 'other'},
    );
    assert.deepEqual(
      warmMod.classifyMobileBlobUrl(`/api/blobs/..%2f${id1}?w=320`),
      {kind: 'other'},
    );

    // Clamps above-ceiling requests and rejects originals, unsafe MIMEs, and oversize/under-reported blobs.
    const revoked: string[] = [];
    const cache = warmMod.createMobileThumbBlobCache({
      maxBytes: 128 * MIB,
      maxEntryBytes: 16 * MIB,
      maxHeapBytes: 128 * MIB,
      getHeapUsedBytes: () => null,
      revokeObjectUrl: (u) => revoked.push(u),
    });
    assert.equal(cache.stats().maxBytes, 32 * MIB);
    assert.equal(cache.stats().maxEntryBytes, 1 * MIB);
    assert.equal(cache.stats().maxHeapBytes, 35 * MIB);
    assert.deepEqual(cache.put({key: id1, mime: 'image/png', size: 1024}), {
      ok: false,
      reason: 'not_thumbnail',
    });
    assert.deepEqual(
      cache.put({key: `thumb:1280:${id1}`, mime: 'image/png', size: 1024}),
      {ok: false, reason: 'not_thumbnail'},
    );
    for (const mime of ['image/svg+xml', 'video/mp4', 'application/octet-stream']) {
      assert.deepEqual(
        cache.put({key: `thumb:320:${id1}`, mime, size: 1024}),
        {ok: false, reason: 'unsafe_mime'},
      );
    }
    assert.deepEqual(
      cache.put({key: `thumb:320:${id1}`, mime: 'image/webp', size: 5 * MIB}),
      {ok: false, reason: 'oversize'},
    );
    assert.deepEqual(
      cache.put({
        key: `thumb:320:${id1}`,
        mime: 'image/webp',
        size: 100,
        data: new Uint8Array(MIB + 1),
      }),
      {ok: false, reason: 'oversize'},
    );
    assert.deepEqual(
      cache.put({key: `thumb:320:${id1}`, mime: 'image/webp', size: Number.NaN}),
      {ok: false, reason: 'oversize'},
    );

    // Fill 32 x 1 MiB = 32 MiB, touch #0, insert #32 -> strictly evicts #1 (not #0).
    for (let i = 0; i < 32; i += 1) {
      const r = cache.put({
        key: `thumb:640:${shaId(i)}`,
        mime: 'image/webp; charset=binary',
        size: MIB,
        objectUrl: `blob:https://lab.example.com/${i}`,
      });
      assert.deepEqual(r, {ok: true, evicted: 0});
    }
    assert.equal(cache.stats().bytes, 32 * MIB);
    assert.ok(cache.get(`thumb:640:${shaId(0)}`));
    assert.deepEqual(
      cache.put({
        key: `thumb:640:${shaId(32)}`,
        mime: 'image/jpeg',
        size: MIB,
        objectUrl: 'blob:https://lab.example.com/32',
      }),
      {ok: true, evicted: 1},
    );
    assert.equal(cache.stats().bytes, 32 * MIB);
    assert.equal(cache.has(`thumb:640:${shaId(0)}`), true);
    assert.equal(cache.has(`thumb:640:${shaId(1)}`), false);
    assert.deepEqual(revoked, ['blob:https://lab.example.com/1']);
    // Replacing #0 with same objectUrl preserves it and updates bytes.
    assert.deepEqual(
      cache.put({
        key: `thumb:640:${shaId(0)}`,
        mime: 'image/webp',
        size: 512 * 1024,
        objectUrl: 'blob:https://lab.example.com/0',
      }),
      {ok: true, evicted: 0},
    );
    assert.equal(cache.stats().bytes, 31 * MIB + 512 * 1024);
    assert.deepEqual(revoked, ['blob:https://lab.example.com/1']);

    // Heap-gated eviction & rejection at <= 35 MiB.
    let baseHeap = 34 * MIB;
    let heapCache!: ReturnType<typeof warmMod.createMobileThumbBlobCache>;
    heapCache = warmMod.createMobileThumbBlobCache({
      getHeapUsedBytes: () => baseHeap + (heapCache ? heapCache.stats().bytes : 0),
    });
    assert.deepEqual(
      heapCache.put({key: `thumb:320:${shaId(1)}`, mime: 'image/png', size: 700 * 1024}),
      {ok: true, evicted: 0},
    );
    assert.deepEqual(
      heapCache.put({key: `thumb:320:${shaId(2)}`, mime: 'image/png', size: 700 * 1024}),
      {ok: true, evicted: 1},
    );
    baseHeap = 36 * MIB;
    assert.deepEqual(
      heapCache.put({key: `thumb:320:${shaId(3)}`, mime: 'image/png', size: 100}),
      {ok: false, reason: 'heap_pressure'},
    );
    assert.equal(heapCache.stats().entries, 0);

    // Async-GC guard: when usedJSHeapSize does not drop synchronously, evict only up to deficit.
    let flatHeap = 10 * MIB;
    const flatCache = warmMod.createMobileThumbBlobCache({
      getHeapUsedBytes: () => flatHeap,
    });
    for (const n of [10, 11, 12]) {
      assert.equal(
        flatCache.put({key: `thumb:320:${shaId(n)}`, mime: 'image/png', size: 512 * 1024}).ok,
        true,
      );
    }
    flatHeap = 35 * MIB + 100 * 1024;
    assert.deepEqual(
      flatCache.put({key: `thumb:320:${shaId(13)}`, mime: 'image/png', size: 100}),
      {ok: false, reason: 'heap_pressure'},
    );
    assert.equal(flatCache.stats().entries, 2);

    // resolveMobileOfflineCacheOptions + real createOfflineCache:
    // - never caches 5 MiB original via putBlob or acquireBlobUrl
    // - preserves stageBlob for a 2 MiB user upload
    // - caches & LRU-evicts w=320 thumbnails under ceiling
    const idb = idbMod.createIdbStorage({
      instanceId: 'local',
      principalHash: 'b'.repeat(32),
      storeId: 'default',
      indexedDB: null,
    });
    const clampedOpts = warmMod.resolveMobileOfflineCacheOptions({
      idb,
      maxBlobsBytes: 96 * MIB,
      maxThumbBlobsBytes: 96 * MIB,
    });
    assert.equal(clampedOpts.isMobile, true);
    assert.equal(clampedOpts.thumbOnlyBlobs, true);
    assert.equal(clampedOpts.maxBlobsBytes, 32 * MIB);
    assert.equal(clampedOpts.maxThumbBlobsBytes, 32 * MIB);

    const oc = ocMod.createOfflineCache(
      warmMod.resolveMobileOfflineCacheOptions({
        idb,
        maxBlobsBytes: 2 * MIB,
        isOnline: () => true,
        createObjectUrl: () => `blob:test/${Math.random()}`,
        revokeObjectUrl: () => {},
        client: {
          fetch: async (url: string) => {
            const isThumb = url.includes('w=320');
            const size = isThumb ? 1 * MIB : 5 * MIB;
            return new Response(new Uint8Array(size), {
              status: 200,
              headers: {'content-type': 'image/png'},
            });
          },
        } as unknown as Parameters<typeof ocMod.createOfflineCache>[0]['client'],
      }),
    );
    assert.equal(
      await oc.putBlob(shaId(10), new Blob([new Uint8Array(5 * MIB)], {type: 'image/png'})),
      false,
    );
    const origLease = await oc.acquireBlobUrl(shaId(11));
    assert.equal(origLease.size, 5 * MIB);
    origLease.release();
    await sleep(0);
    assert.equal((await oc.stats()).cachedBlobs.bytes, 0, '5 MiB original must not be cached');

    for (let i = 20; i < 23; i += 1) {
      const l = await oc.acquireBlobUrl(shaId(i), {thumbWidth: 320});
      l.release();
      await sleep(0);
    }
    const ocStats = await oc.stats();
    assert.equal(ocStats.cachedBlobs.count, 2);
    assert.equal(ocStats.cachedBlobs.bytes, 2 * MIB);

    const staged = await oc.stageBlob(
      new Blob([new Uint8Array(2 * MIB)], {type: 'image/jpeg'}),
      {pinRef: 'draft-1', filename: 'photo.jpg'},
    );
    assert.equal(staged.size, 2 * MIB);
    oc.dispose();

    // enforceMobileOfflineCacheBlobPolicy guards live OfflineCache.putBlob (without thumbOnlyBlobs).
    const liveOc = ocMod.createOfflineCache({
      idb: idbMod.createIdbStorage({
        instanceId: 'local',
        principalHash: 'c'.repeat(32),
        storeId: 'default',
        indexedDB: null,
      }),
      isMobile: true,
    });
    const guard = warmMod.enforceMobileOfflineCacheBlobPolicy(liveOc);
    assert.equal(
      await liveOc.putBlob(shaId(30), new Blob([new Uint8Array(4 * MIB)], {type: 'video/mp4'})),
      false,
    );
    assert.equal(guard.rejectedOriginals(), 1);
    assert.equal(
      await liveOc.putBlob(
        shaId(31),
        new Blob([new Uint8Array(1024)], {type: 'image/png'}),
        {pinned: 1, state: 'staged'},
      ),
      true,
    );
    guard.dispose();
    assert.equal(
      await liveOc.putBlob(shaId(32), new Blob([new Uint8Array(1024)], {type: 'image/png'})),
      true,
    );
    liveOc.dispose();

    // enforceMobileHeapBudget + createIosShellWarmer heap-pressure deferral.
    assert.equal(warmMod.readJsHeapUsedBytes({memory: {usedJSHeapSize: 1234}}), 1234);
    assert.equal(warmMod.readJsHeapUsedBytes({}), null);
    assert.equal(warmMod.readJsHeapUsedBytes({memory: {usedJSHeapSize: -1}}), null);
    const heapEvents: string[] = [];
    assert.equal(
      warmMod.enforceMobileHeapBudget({
        getHeapUsedBytes: () => 35 * MIB,
        warmer: {cancel: () => heapEvents.push('cancel')},
        onMemoryWarning: () => heapEvents.push('warn'),
      }).overBudget,
      false,
    );
    assert.deepEqual(heapEvents, []);
    const over = warmMod.enforceMobileHeapBudget({
      getHeapUsedBytes: () => 37 * MIB,
      warmer: {cancel: () => heapEvents.push('cancel')},
      prefetch: {cancel: () => { heapEvents.push('pf-cancel'); return true; }},
      thumbCache: cache,
      onMemoryWarning: () => heapEvents.push('warn'),
    });
    assert.equal(over.overBudget, true);
    assert.equal(over.trimmedBlobs, 2);
    assert.deepEqual(heapEvents, ['cancel', 'pf-cancel', 'warn']);

    const vmEnv = runBootstrapInVm();
    const platform = platformMod.createPlatformAdapter({
      host: vmEnv.win['ImpHost'],
      window: vmEnv.win as unknown as Window,
      document: vmEnv.doc as unknown as Document,
    });
    let manifestFetches = 0;
    const warmer = warmMod.createIosShellWarmer({
      platform,
      origin: 'https://lab.example.com',
      basePath: '/imp',
      instanceId: 'inst-1',
      liveUiVersion: 'v1',
      getSchemaVersion: () => 1,
      isOnline: () => true,
      getHeapUsedBytes: () => 36 * MIB,
      fetch: async () => new Response(''),
      fetchManifest: async () => {
        manifestFetches += 1;
        return null;
      },
      persistManifest: async () => true,
    });
    const outcome = await warmer.runNow();
    assert.deepEqual(outcome, {status: 'deferred', reason: 'heap_pressure'});
    assert.equal(manifestFetches, 0);
    warmer.dispose();
  });

  it('7. validates single-RTT GET /api/boot (200, warm 304, single-flight reconnect) at 40 ms & 120 ms tailnet RTT', async () => {
    const {etag, payload} = makeBootFixture();
    for (const rttMs of [40, 120] as const) {
      const calls: Array<{url: string; inm: string | null; status: number}> = [];
      const idb = idbMod.createIdbStorage({
        instanceId: `tailnet-${rttMs}`,
        principalHash: 'd'.repeat(32),
        storeId: 'default',
        indexedDB: null,
      });
      const l2 = ocMod.createOfflineCache(
        warmMod.resolveMobileOfflineCacheOptions({idb}),
      );
      const transport = async (
        url: string,
        init?: RequestInit,
      ): Promise<Response> => {
        await sleep(rttMs);
        const u = new URL(url, 'https://tailnet.example.ts.net');
        const inm = new Headers(init?.headers).get('if-none-match');
        assert.equal(u.pathname, '/api/boot', `unexpected waterfall GET ${u.pathname}`);
        if (weakMatch(inm, etag)) {
          calls.push({url: `${u.pathname}${u.search}`, inm, status: 304});
          return new Response(null, {
            status: 304,
            headers: {etag, 'cache-control': 'private, no-cache'},
          });
        }
        calls.push({url: `${u.pathname}${u.search}`, inm, status: 200});
        return new Response(JSON.stringify(payload), {
          status: 200,
          headers: {
            'content-type': 'application/json; charset=utf-8',
            etag,
            'cache-control': 'private, no-cache',
          },
        });
      };

      const rcCold = ocMod.createReadCache({
        baseOrigin: 'https://tailnet.example.ts.net',
        l2,
        scheduleIdle: (cb) => {
          const id = setTimeout(cb, 0);
          return () => clearTimeout(id);
        },
        transport,
      });
      const t0 = performance.now();
      const cold = await rcCold.fetchBoot({view: 'chat', channel: 'main'});
      rcCold.noteSseConnected();
      const ch = (await (await rcCold.request('/api/channels')).json()) as {
        channels: Array<{id: string}>;
      };
      const fd = (await (
        await rcCold.request('/api/feed?channel=main&limit=50')
      ).json()) as {messages: Array<{id: string}>};
      const coldMs = performance.now() - t0;
      assert.equal(cold.ok, true);
      assert.equal(cold.notModified, false);
      assert.equal(ch.channels[0]?.id, 'main');
      assert.equal(fd.messages[0]?.id, 'm1');
      assert.equal(calls.length, 1, `${rttMs}ms cold boot must be strictly 1 RTT`);
      assert.equal(calls[0]!.status, 200);
      assert.ok(coldMs >= rttMs - 5, `${rttMs}ms cold elapsed=${coldMs}`);
      assert.ok(
        coldMs < rttMs * 2 + 80,
        `${rttMs}ms cold boot exceeded 1-RTT envelope: ${coldMs.toFixed(1)} ms`,
      );
      await rcCold.flushIdle();
      rcCold.dispose();

      // Warm reload: 1-RTT conditional 304 + 0 follow-up route GETs.
      calls.length = 0;
      const rcWarm = ocMod.createReadCache({
        baseOrigin: 'https://tailnet.example.ts.net',
        l2,
        scheduleIdle: (cb) => {
          const id = setTimeout(cb, 0);
          return () => clearTimeout(id);
        },
        transport,
      });
      const t1 = performance.now();
      const warm = await rcWarm.fetchBoot({view: 'chat', channel: 'main'});
      rcWarm.noteSseConnected();
      await rcWarm.request('/api/channels');
      await rcWarm.request('/api/feed?channel=main&limit=50');
      const warmMs = performance.now() - t1;
      assert.equal(warm.ok, true);
      assert.equal(warm.notModified, true);
      assert.equal(calls.length, 1, `${rttMs}ms warm boot must be strictly 1 RTT`);
      assert.equal(calls[0]!.status, 304);
      assert.ok(weakMatch(calls[0]!.inm, etag));
      assert.ok(rcWarm.stats().l2Hits >= 2);
      assert.ok(
        warmMs < rttMs * 2 + 80,
        `${rttMs}ms warm boot exceeded 1-RTT envelope: ${warmMs.toFixed(1)} ms`,
      );

      // 3 concurrent reconnect catch-ups coalesce into 1 single-flight GET /api/boot.
      calls.length = 0;
      rcWarm.noteSseDisconnect();
      const t2 = performance.now();
      const recs = await Promise.all([
        rcWarm.handleSseReconnect({view: 'chat', channel: 'main'}),
        rcWarm.handleSseReconnect({view: 'chat', channel: 'main'}),
        rcWarm.handleSseReconnect({view: 'chat', channel: 'main'}),
      ]);
      const recMs = performance.now() - t2;
      assert.ok(recs.every((r) => r.ok && r.notModified));
      assert.equal(calls.length, 1);
      assert.ok(recMs < rttMs * 2 + 80);
      rcWarm.dispose();
      l2.dispose();
    }
  });

  it(
    '8. live Chromium CDP: adaptive backdrop-filter, real TouchEvent slop, hot-reload, 1-RTT /api/boot @ 40/120 ms + 4x CPU, <= 35 MiB heap',
    {skip: !CHROME_BIN && !REQUIRE_CDP},
    async (t) => {
      assert.ok(CHROME_BIN, 'IMP_REQUIRE_CDP=1 requires a Chromium binary');
      const {etag, payload} = makeBootFixture();
      const apiHits: Array<{path: string; status: number}> = [];
      let serverRttMs = 0;

      const mimeOf = (p: string): string =>
        p.endsWith('.js')
          ? 'text/javascript; charset=utf-8'
          : p.endsWith('.css')
            ? 'text/css; charset=utf-8'
            : 'text/html; charset=utf-8';

      const html = `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="stylesheet" href="/ui/dist/boot.css">
  <link rel="stylesheet" href="/ui/theme/themes/terminal-one-dark.css">
  <link rel="stylesheet" href="/plugins/workbench/ui/topbar.css">
  <link rel="stylesheet" href="/plugins/workbench/ui/bottombar.css">
  <style>
    @layer widgets {
      .glass-probe {
        background: color-mix(in oklab, var(--imp-surface-1) 50%, transparent);
        -webkit-backdrop-filter: blur(8px);
        backdrop-filter: blur(8px);
      }
      #surface-ref { background: var(--imp-surface-1); }
    }
  </style>
  <script type="importmap">{"imports":{"@imp/core/":"/ui/core/dist/"}}</script>
</head>
<body>
  <div id="surface-ref"></div>
  <div id="shell" data-widget="workbench.shell" data-has-rail-start="true">
    <header id="pane-topbar">Top</header>
    <main><button id="row-btn" type="button">Row</button><div id="glass" class="glass-probe" data-imp-glass>Glass</div></main>
    <footer id="pane-bottombar">Bottom</footer>
  </div>
</body>
</html>`;

      const server = createServer(
        (req: IncomingMessage, res: ServerResponse) => {
          const u = new URL(req.url ?? '/', 'http://127.0.0.1');
          const p = u.pathname;
          if (p === '/') {
            res.writeHead(200, {'content-type': 'text/html; charset=utf-8'});
            res.end(html);
            return;
          }
          if (p === '/api/boot') {
            const delay = serverRttMs;
            const inm = req.headers['if-none-match'];
            setTimeout(() => {
              if (weakMatch(inm, etag)) {
                apiHits.push({path: p, status: 304});
                res.writeHead(304, {etag, 'cache-control': 'private, no-cache'});
                res.end();
                return;
              }
              apiHits.push({path: p, status: 200});
              res.writeHead(200, {
                'content-type': 'application/json; charset=utf-8',
                etag,
                'cache-control': 'private, no-cache',
              });
              res.end(JSON.stringify(payload));
            }, delay);
            return;
          }
          if (p.startsWith('/api/')) {
            apiHits.push({path: p, status: 404});
            res.writeHead(404);
            res.end();
            return;
          }
          const allowed =
            p === '/ui/dist/boot.css' ||
            p === '/ui/theme/themes/terminal-one-dark.css' ||
            p === '/plugins/workbench/ui/topbar.css' ||
            p === '/plugins/workbench/ui/bottombar.css' ||
            p.startsWith('/ui/core/dist/') ||
            p.startsWith('/plugins/workbench/ui/dist/');
          const mapped = p.startsWith('/ui/core/dist/host/')
            ? `ui/core/host/dist/${p.slice('/ui/core/dist/host/'.length)}`
            : p.slice(1);
          const full = resolve(REPO_ROOT, mapped);
          if (allowed && full.startsWith(`${REPO_ROOT}/`) && existsSync(full)) {
            res.writeHead(200, {'content-type': mimeOf(full)});
            res.end(readFileSync(full));
            return;
          }
          res.writeHead(404);
          res.end();
        },
      );

      const srvPort = await allocPort();
      await new Promise<void>((r) => server.listen(srvPort, '127.0.0.1', r));
      const baseUrl = `http://127.0.0.1:${srvPort}`;
      const cdpPort = await allocPort();
      const profileDir = mkdtempSync(resolve(resolveTmpParent(), 'imp-m24-cdp-'));
      let chrome: ChildProcess | null = null;
      let cdp: CdpClient | null = null;
      const pageErrors: string[] = [];
      try {
        chrome = spawn(
          CHROME_BIN,
          [
            '--headless=new',
            '--no-sandbox',
            '--disable-gpu',
            '--disable-dev-shm-usage',
            '--no-first-run',
            `--remote-debugging-port=${cdpPort}`,
            `--user-data-dir=${profileDir}`,
            'about:blank',
          ],
          {
            stdio: 'ignore',
            env: {
              ...process.env,
              DBUS_SESSION_BUS_ADDRESS: 'disabled:',
              XDG_RUNTIME_DIR: profileDir,
            },
          },
        );
        const wsUrl = await waitForPageWs(cdpPort);
        cdp = await connectCdp(wsUrl);
        await cdp.send('Page.enable');
        await cdp.send('Runtime.enable');
        await cdp.send('Network.enable');
        await cdp.send('Performance.enable');
        await cdp.send('HeapProfiler.enable');

        const evalAsync = async <T>(body: string): Promise<T> => {
          const r = (await cdp!.send('Runtime.evaluate', {
            expression: `(async () => { ${body} })()`,
            awaitPromise: true,
            returnByValue: true,
          })) as {
            result?: {value: T};
            exceptionDetails?: {
              text?: string;
              exception?: {description?: string};
            };
          };
          if (r.exceptionDetails) {
            throw new Error(
              r.exceptionDetails.exception?.description ??
                r.exceptionDetails.text ??
                'CDP eval failed',
            );
          }
          return r.result!.value;
        };

        const waitReady = async (gen: number): Promise<void> => {
          const deadline = Date.now() + 10_000;
          while (Date.now() < deadline) {
            try {
              const ok = await evalAsync<boolean>(
                `return window.__m24Gen === ${gen} && document.readyState === 'complete' && Boolean(document.getElementById('pane-topbar'));`,
              );
              if (ok) return;
            } catch {
              // Execution context transitioning during navigation.
            }
            await sleep(25);
          }
          throw new Error(`Timed out waiting for CDP page gen=${gen}`);
        };

        const ch = '__imp_cdp_ch';
        const tok = 'tok_cdp_secret';
        const makeInject = (
          gen: number,
          initialConstraints: {
            lowData: boolean;
            lowPower: boolean;
          },
        ): string => `
          window.__m24Gen = ${gen};
          window.__m24Errors = [];
          window.addEventListener('error', (e) => window.__m24Errors.push(String(e.message || e)));
          window.addEventListener('unhandledrejection', (e) => window.__m24Errors.push(String(e.reason)));
          window.webkit = { messageHandlers: { impHost: { postMessage: () => Promise.resolve({ ok: true }) } } };
          ${extractSwiftBootstrapScript({
            origin: baseUrl,
            basePath: '',
            channel: ch,
            token: tok,
            initialConstraints,
          })}
        `;

        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 443,
          height: 862,
          deviceScaleFactor: 2,
          mobile: true,
        });
        const injected = (await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
          source: makeInject(1, {lowData: false, lowPower: false}),
        })) as {identifier: string};

        await cdp.send('Page.navigate', {url: `${baseUrl}/`});
        await waitReady(1);

        const readChrome = () =>
          evalAsync<{
            refBg: string;
            tbBf: string;
            tbBg: string;
            bbBf: string;
            bbBg: string;
            glBf: string;
            glBg: string;
            lowPowerAttr: string | null;
          }>(`
            const cs = (id) => getComputedStyle(document.getElementById(id));
            return {
              refBg: cs('surface-ref').backgroundColor,
              tbBf: cs('pane-topbar').backdropFilter,
              tbBg: cs('pane-topbar').backgroundColor,
              bbBf: cs('pane-bottombar').backdropFilter,
              bbBg: cs('pane-bottombar').backgroundColor,
              glBf: cs('glass').backdropFilter,
              glBg: cs('glass').backgroundColor,
              lowPowerAttr: document.documentElement.getAttribute('data-low-power'),
            };
          `);

        // Normal iOS 443x862: frosted blur active.
        const normal = await readChrome();
        assert.match(normal.tbBf, /blur\(/);
        assert.match(normal.bbBf, /blur\(/);
        assert.match(normal.glBf, /blur\(/);
        assert.notEqual(normal.refBg, 'rgba(0, 0, 0, 0)');
        assert.notEqual(normal.tbBg, normal.refBg);

        // Live native Low Power Mode toggle -> blur stripped + opaque --imp-surface-1.
        await evalAsync(`
          window.dispatchEvent(new CustomEvent(${JSON.stringify(ch)}, {
            detail: { token: ${JSON.stringify(tok)}, kind: 'constraints', payload: { lowData: false, lowPower: true } },
          }));
        `);
        const lowPower = await readChrome();
        assert.equal(lowPower.lowPowerAttr, 'true');
        assert.equal(lowPower.tbBf, 'none');
        assert.equal(lowPower.bbBf, 'none');
        assert.equal(lowPower.glBf, 'none');
        assert.equal(lowPower.tbBg, lowPower.refBg);
        assert.equal(lowPower.bbBg, lowPower.refBg);
        assert.equal(lowPower.glBg, lowPower.refBg);

        // Restore via native event -> blur returns; explicit data-low-power="false" keeps blur.
        await evalAsync(`
          window.dispatchEvent(new CustomEvent(${JSON.stringify(ch)}, {
            detail: { token: ${JSON.stringify(tok)}, kind: 'constraints', payload: { lowData: false, lowPower: false } },
          }));
        `);
        assert.match((await readChrome()).tbBf, /blur\(/);
        await evalAsync(`document.documentElement.setAttribute('data-low-power', 'false');`);
        assert.match((await readChrome()).tbBf, /blur\(/);
        await evalAsync(`document.documentElement.removeAttribute('data-low-power');`);

        // Software compositor & reduced-transparency attributes.
        for (const [attr, val] of [
          ['data-compositor', 'software'],
          ['data-reduced-transparency', 'true'],
        ] as const) {
          await evalAsync(`document.documentElement.setAttribute(${JSON.stringify(attr)}, ${JSON.stringify(val)});`);
          const s = await readChrome();
          assert.equal(s.tbBf, 'none', attr);
          assert.equal(s.bbBf, 'none', attr);
          assert.equal(s.tbBg, s.refBg, attr);
          assert.equal(s.bbBg, s.refBg, attr);
          await evalAsync(`document.documentElement.removeAttribute(${JSON.stringify(attr)});`);
        }

        // prefers-reduced-transparency: reduce media feature.
        await cdp.send('Emulation.setEmulatedMedia', {
          features: [{name: 'prefers-reduced-transparency', value: 'reduce'}],
        });
        const prt = await readChrome();
        assert.equal(prt.tbBf, 'none');
        assert.equal(prt.bbBf, 'none');
        assert.equal(prt.tbBg, prt.refBg);

        // forced-colors: active preserves system Canvas/CanvasText (not clobbered by low-power rule).
        await cdp.send('Emulation.setEmulatedMedia', {
          features: [{name: 'forced-colors', value: 'active'}],
        });
        const fcBase = await evalAsync<{bg: string; bd: string; bf: string}>(`
          const s = getComputedStyle(document.getElementById('pane-topbar'));
          return { bg: s.backgroundColor, bd: s.borderBottomColor, bf: s.backdropFilter };
        `);
        await evalAsync(`document.documentElement.setAttribute('data-low-power', 'true');`);
        const fcLp = await evalAsync<{bg: string; bd: string; bf: string}>(`
          const s = getComputedStyle(document.getElementById('pane-topbar'));
          return { bg: s.backgroundColor, bd: s.borderBottomColor, bf: s.backdropFilter };
        `);
        assert.equal(fcLp.bf, 'none');
        assert.deepEqual(fcLp, fcBase);
        await cdp.send('Emulation.setEmulatedMedia', {features: []});

        // Wide iOS 1024x768 keeps floating #pane-bottombar transparent under data-low-power.
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 1024,
          height: 768,
          deviceScaleFactor: 2,
          mobile: true,
        });
        const wideIos = await readChrome();
        assert.equal(wideIos.bbBg, 'rgba(0, 0, 0, 0)');

        // Desktop 1280x800 (no data-imp-host): appearance completely unchanged.
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 1280,
          height: 800,
          deviceScaleFactor: 1,
          mobile: false,
        });
        await evalAsync(`
          document.documentElement.removeAttribute('data-imp-host');
          document.documentElement.removeAttribute('data-low-power');
        `);
        const deskBase = await readChrome();
        await evalAsync(`document.documentElement.setAttribute('data-low-power', 'true');`);
        const deskLp = await readChrome();
        assert.equal(deskLp.tbBg, deskBase.tbBg);
        assert.equal(deskLp.tbBf, deskBase.tbBf);
        assert.equal(deskLp.bbBg, deskBase.bbBg);
        assert.equal(deskLp.bbBf, deskBase.bbBf);

        // Back to mobile iOS 443x862 + 4x CPU throttling: real TouchEvent + 1-RTT /api/boot @ 40/120 ms.
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 443,
          height: 862,
          deviceScaleFactor: 2,
          mobile: true,
        });
        await evalAsync(`
          document.documentElement.setAttribute('data-imp-host', 'ios');
          document.documentElement.removeAttribute('data-low-power');
        `);

        const touchRes = await evalAsync<{
          slopAborted: boolean;
          tapHit: boolean;
          suppressedByBridge: boolean;
        }>(`
          const { createPrefetchScheduler } = await import('/ui/core/dist/prefetch.js');
          const { attachTouchPrefetchIntent, attachHostConstraintBridge, PREFETCH_SCHEDULER_SYMBOL } =
            await import('/plugins/workbench/ui/dist/ios_shell_warm.js');
          const btn = document.getElementById('row-btn');
          const pf = createPrefetchScheduler({ authState: 'authenticated', bootQuiescent: true });
          const cb = attachHostConstraintBridge({ source: window.ImpHost.constraints });
          window[PREFETCH_SCHEDULER_SYMBOL] = pf;
          const sigs = [];
          let key = '/api/feed?channel=cdp-1';
          const th = attachTouchPrefetchIntent({
            target: btn,
            scheduler: pf,
            resolve: () => ({
              key,
              loader: (ctx) => new Promise((res, rej) => {
                sigs.push({ signal: ctx.signal, res });
                ctx.signal.addEventListener('abort', () => rej(new DOMException('Aborted', 'AbortError')), { once: true });
              }),
            }),
          });
          const mk = (type, x, y, end = false) => {
            const t = new Touch({ identifier: 1, target: btn, clientX: x, clientY: y });
            return new TouchEvent(type, { bubbles: true, touches: end ? [] : [t], changedTouches: [t] });
          };
          btn.dispatchEvent(mk('touchstart', 50, 50));
          btn.dispatchEvent(mk('touchmove', 56, 56));
          const slopAborted = sigs[0].signal.aborted;

          key = '/api/feed?channel=cdp-2';
          btn.dispatchEvent(mk('touchstart', 50, 50));
          btn.dispatchEvent(mk('touchmove', 54, 54));
          btn.dispatchEvent(mk('touchend', 54, 54, true));
          const p = pf.consume(key);
          sigs[1].res('ok');
          const tapHit = (await p) === 'ok';

          window.dispatchEvent(new CustomEvent(${JSON.stringify(ch)}, {
            detail: { token: ${JSON.stringify(tok)}, kind: 'constraints', payload: { lowData: true, lowPower: false } },
          }));
          const suppressedByBridge = !pf.intent('/api/tasks', () => 'x', { source: 'pointerdown' });
          th.dispose();
          cb.dispose();
          pf.dispose();
          delete window[PREFETCH_SCHEDULER_SYMBOL];
          return { slopAborted, tapHit, suppressedByBridge };
        `);
        assert.deepEqual(touchRes, {
          slopAborted: true,
          tapHit: true,
          suppressedByBridge: true,
        });

        await cdp.send('Emulation.setCPUThrottlingRate', {rate: 4});
        for (const rttMs of [40, 120] as const) {
          serverRttMs = rttMs;
          apiHits.length = 0;
          await cdp.send('Network.clearBrowserCache');
          await cdp.send('Network.emulateNetworkConditions', {
            offline: false,
            latency: 0,
            downloadThroughput: 2.5 * MIB,
            uploadThroughput: 1.25 * MIB,
          });
          const bootRes = await evalAsync<{
            coldOk: boolean;
            coldMs: number;
            warmNotMod: boolean;
            warmMs: number;
            l2Hits: number;
          }>(`
            const { createIdbStorage } = await import('/ui/core/dist/idb.js');
            const { createOfflineCache, createReadCache } = await import('/plugins/workbench/ui/dist/offline_cache.js');
            const { resolveMobileOfflineCacheOptions } = await import('/plugins/workbench/ui/dist/ios_shell_warm.js');
            const idb = createIdbStorage({
              instanceId: 'cdp-tailnet-${rttMs}',
              principalHash: 'e'.repeat(32),
              storeId: 'default',
              indexedDB: null,
            });
            const l2 = createOfflineCache(resolveMobileOfflineCacheOptions({ idb }));
            const rc1 = createReadCache({
              baseOrigin: location.origin,
              l2,
              scheduleIdle: (cb) => { const id = setTimeout(cb, 0); return () => clearTimeout(id); },
              transport: (u, init) => fetch(u, init),
            });
            const t0 = performance.now();
            const c = await rc1.fetchBoot({ view: 'chat', channel: 'main' });
            rc1.noteSseConnected();
            await (await rc1.request('/api/channels')).json();
            await (await rc1.request('/api/feed?channel=main&limit=50')).json();
            const coldMs = performance.now() - t0;
            await rc1.flushIdle();
            rc1.dispose();

            const rc2 = createReadCache({
              baseOrigin: location.origin,
              l2,
              scheduleIdle: (cb) => { const id = setTimeout(cb, 0); return () => clearTimeout(id); },
              transport: (u, init) => fetch(u, init),
            });
            const t1 = performance.now();
            const w = await rc2.fetchBoot({ view: 'chat', channel: 'main' });
            rc2.noteSseConnected();
            await (await rc2.request('/api/channels')).json();
            await (await rc2.request('/api/feed?channel=main&limit=50')).json();
            const warmMs = performance.now() - t1;
            const l2Hits = rc2.stats().l2Hits;
            rc2.dispose();
            l2.dispose();
            return { coldOk: c.ok && !c.notModified, coldMs, warmNotMod: w.ok && w.notModified, warmMs, l2Hits };
          `);
          assert.equal(bootRes.coldOk, true);
          assert.equal(bootRes.warmNotMod, true);
          assert.ok(bootRes.l2Hits >= 2);
          assert.ok(bootRes.coldMs >= rttMs - 5, `${rttMs}ms CDP coldMs=${bootRes.coldMs}`);
          assert.ok(bootRes.warmMs >= rttMs - 5, `${rttMs}ms CDP warmMs=${bootRes.warmMs}`);
          assert.deepEqual(
            apiHits,
            [
              {path: '/api/boot', status: 200},
              {path: '/api/boot', status: 304},
            ],
            `${rttMs}ms + 4x CPU must issue strictly 1 cold 200 + 1 warm 304 GET /api/boot`,
          );
          t.diagnostic(
            `CDP 4x-CPU rtt=${rttMs}ms: cold=${bootRes.coldMs.toFixed(1)}ms (1x200), warm=${bootRes.warmMs.toFixed(1)}ms (1x304), l2Hits=${bootRes.l2Hits}`,
          );
        }
        serverRttMs = 0;

        // Post-GC JS heap <= 35 MiB.
        await cdp.send('HeapProfiler.collectGarbage');
        const perfMetrics = (await cdp.send('Performance.getMetrics')) as {
          metrics: Array<{name: string; value: number}>;
        };
        const heapUsed = perfMetrics.metrics.find(
          (m) => m.name === 'JSHeapUsedSize',
        )?.value;
        assert.ok(typeof heapUsed === 'number' && heapUsed > 0);
        assert.ok(
          heapUsed <= 35 * MIB,
          `JSHeapUsedSize ${heapUsed} exceeds 35 MiB`,
        );
        t.diagnostic(
          `CDP post-GC JSHeapUsedSize=${(heapUsed / MIB).toFixed(2)} MiB (${heapUsed} B <= ${35 * MIB} B)`,
        );

        pageErrors.push(...(await evalAsync<string[]>('return window.__m24Errors;')));

        // Simulated hot-reload / navigation with updated initialConstraints = { true, true }.
        await cdp.send('Emulation.setCPUThrottlingRate', {rate: 1});
        await cdp.send('Page.removeScriptToEvaluateOnNewDocument', {
          identifier: injected.identifier,
        });
        await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
          source: makeInject(2, {lowData: true, lowPower: true}),
        });
        await cdp.send('Page.reload', {ignoreCache: false});
        await waitReady(2);
        const reloaded = await readChrome();
        assert.equal(reloaded.lowPowerAttr, 'true');
        assert.equal(reloaded.tbBf, 'none');
        assert.equal(reloaded.bbBf, 'none');
        const reloadSuppressed = await evalAsync<boolean>(`
          const { createPrefetchScheduler } = await import('/ui/core/dist/prefetch.js');
          const pf = createPrefetchScheduler({
            authState: 'authenticated',
            bootQuiescent: true,
            hostConstraints: globalThis[Symbol.for('imp.prefetch.hint.v1')],
          });
          const blocked = !pf.intent('/api/tasks', () => 'x', { source: 'pointerdown' });
          pf.dispose();
          return blocked;
        `);
        assert.equal(reloadSuppressed, true);
        pageErrors.push(...(await evalAsync<string[]>('return window.__m24Errors;')));
        assert.deepEqual(pageErrors, []);
      } finally {
        try {
          cdp?.close();
        } catch {
          // ignore
        }
        if (chrome) {
          const proc = chrome;
          proc.kill('SIGKILL');
          await new Promise<void>((r) => {
            if (proc.exitCode !== null || proc.signalCode !== null) r();
            else proc.once('exit', () => r());
          });
        }
        server.closeAllConnections?.();
        await new Promise<void>((r) => server.close(() => r()));
        rmSync(profileDir, {recursive: true, force: true});
      }
    },
  );
});
