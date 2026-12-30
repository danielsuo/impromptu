/**
 * WRITE-PROTECTED UI INVARIANT SUITE (deterministic headless-Chrome CDP, zero LLM).
 *
 * Policy: Modify `clients/web/tests/invariants*.test.ts` ONLY when explicitly changing the
 * underlying user-facing feature or appending a new invariant without weakening
 * existing assertions. Unapproved edits fail closed in `verifiers/pre_push_audit.sh`,
 * `verifiers/doctor.sh`, and the stage gate unless BOTH are set:
 *   IMPROMPTU_UI_INVARIANT_CHANGE=1
 *   IMPROMPTU_UI_INVARIANT_REASON="<concise feature-change or additive justification>"
 * Any change touching `clients/web/tests/invariants*.test.ts` is ineligible for review
 * auto-fast-track and always requires 1/1 reviewer verification.
 *
 * Runs directly against workspace `dist/` assets + in-memory transport in a single
 * headless Chrome instance (`--enable-features=ElasticOverscroll`). Subtests carry
 * stable `[INV-*]` tags for targeted `--test-name-pattern` execution.
 *
 * Skips cleanly ONLY when no Chrome binary exists AND `IMP_REQUIRE_CDP !== '1'`.
 * When Chrome is present (or `IMP_REQUIRE_CDP=1`), every failure fails closed.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import {
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
} from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, afterEach, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { inflateSync } from 'node:zlib';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');
const WB_UI_DIR = join(REPO_DIR, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const SWARM_DIST_DIR = join(REPO_DIR, 'packages', 'swarm', 'ui', 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

function findChrome(): string | null {
  const explicit = process.env['IMP_CHROME_BIN']?.trim() || process.env['CHROME_BIN']?.trim();
  if (explicit) return existsSync(explicit) ? explicit : null;
  for (const p of [
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (existsSync(p)) return p;
  }
  return null;
}

const CHROME_BIN = findChrome();
const SKIP_CDP =
  !CHROME_BIN && !REQUIRE_CDP
    ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const MANIFEST = JSON.parse(
  readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function resolveUiAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(`${UI_DIR}/`) && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const parts = rel.split('/');
    if (parts.length < 2) return null;
    const p = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
  };
  for (const key of Object.keys(MANIFEST.assets)) {
    if (key.startsWith('ui/core/') && key.endsWith('.js')) {
      const rel = key.slice('ui/core/'.length);
      imports[`@imp/core/${rel}`] = `${base}/core/${rel}`;
      imports[`@imp/core/${rel.slice(0, -3)}`] = `${base}/core/${rel}`;
    } else if (key.startsWith('ui/components/') && key.endsWith('.js')) {
      const rel = key.slice('ui/components/'.length);
      imports[`@imp/components/${rel}`] = `${base}/components/${rel}`;
      imports[`@imp/components/${rel.slice(0, -3)}`] = `${base}/components/${rel}`;
    }
  }
  imports['@imp/core/transports/memory.js'] = `${base}/core/transports/memory.js`;
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

function buildStylesheets(origin: string, includePlugins: boolean): string {
  const uiBase = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`);
  const pluginCss: string[] = [];
  if (includePlugins) {
    for (const c of ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']) {
      pluginCss.push(`  <link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`);
    }
    for (const c of readdirSync(SWARM_DIST_DIR).filter((f) => f.endsWith('.css')).sort()) {
      pluginCss.push(`  <link rel="stylesheet" href="${origin}/plugin-assets/swarm/${c}">`);
    }
  }
  return [
    `  <link rel="stylesheet" href="${uiBase}/theme.css">`,
    `  <link rel="stylesheet" href="${uiBase}/theme/themes/warm-paper.css">`,
    `  <link rel="stylesheet" href="${uiBase}/theme/themes/terminal-one-dark.css">`,
    `  <link rel="stylesheet" href="${uiBase}/boot.css">`,
    ...compCss,
    ...pluginCss,
  ].join('\n');
}

function buildWorkbenchHtml(origin: string): string {
  // Deliberately omit data-motion="reduce" and inline overflow/overscroll overrides so
  // shipped CSS rules on html/body, <imp-shell>, and <imp-scroll> are tested verbatim.
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Impromptu UI Invariants</title>
${buildStylesheets(origin, true)}
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module">
    import { signal, effect } from '@imp/core/reactive.js';
    import { createState } from '@imp/core/state.js';
    import { createMemoryTransport } from '@imp/core/transports/memory.js';
    import { createWidgetRegistry } from '@imp/core/widgets.js';
    import { getResolvedTheme } from '@imp/theme';
    import { mountWorkbench, createMemoryUrlDriver } from '@plugin/workbench/index.js';
    import * as swarm from '@plugin/swarm/index.js';

    const transport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-inv' });
    const memState = createState({ storeId: 'default', transport, storage: null, channelFactory: null, url: null });
    await memState.ready;

    const baseTs = Date.UTC(2026, 11, 20, 12, 0, 0);
    let seq = 0;
    const ops = [];
    const addMsg = (id, author, text, extra = {}) => {
      seq += 1;
      const tags = ['message', ...(extra.channel ? ['channel:' + extra.channel] : [])];
      ops.push({
        PutNode: {
          id,
          tags,
          body: {
            author,
            text,
            seq,
            created_at: baseTs + seq * 60_000,
            ...(extra.channel ? { channel: extra.channel } : {}),
            ...(extra.replyTo ? { reply_to: extra.replyTo } : {}),
          },
        },
      });
      if (extra.replyTo) ops.push({ PutEdge: { src: id, kind: 'reply_to', dst: extra.replyTo } });
      for (const target of extra.about ?? []) {
        ops.push({ PutEdge: { src: id, kind: 'about', dst: target } });
      }
    };

    for (let i = 1; i <= 28; i++) {
      addMsg(
        'msg-row-' + i,
        i % 2 === 0 ? 'alex' : 'mira',
        'Invariant message #' + i + ' with enough readable body copy to verify scrolling, clipping, and pinned chrome.',
        i === 28
          ? { about: ['msg-01a299f8-dead-beef', 'node-1797880000000-1', 'post-42', 'thread-9', 'task-99'] }
          : {},
      );
    }
    addMsg('msg-reply-1', 'lead', 'First reply inside thread msg-row-28.', { replyTo: 'msg-row-28' });
    ops.push({
      PutNode: {
        id: 'channel:short',
        tags: ['channel', 'user_channel'],
        body: { source: 'user', name: 'short', label: 'short', created_at: baseTs },
      },
    });
    addMsg('msg-short-1', 'alex', 'Short channel line one.', { channel: 'short' });
    addMsg('msg-short-2', 'mira', 'Short channel line two.', { channel: 'short' });

    const pageAc = new AbortController();
    const seedRes = await transport.commit({ storeId: 'default', clientOpId: 'seed-inv', preconditions: [], ops }, pageAc.signal);
    if (!seedRes.ok) throw new Error('seed failed: ' + JSON.stringify(seedRes));

    const widgetErrors = [];
    const root = document.getElementById('imp-root');
    const wb = mountWorkbench(root, {
      connectEvents: false,
      loadPlugins: false,
      url: createMemoryUrlDriver('/'),
      draftPersistence: { loadSync: () => ({}), save: () => {} },
      outboxPersistence: { loadSync: () => [], save: () => {} },
      backend: {
        async commitReply() { return { ok: true, messageId: 'msg-noop' }; },
        async fetchBootstrap() { return { mentions: [], messages: [] }; },
        async fetchPluginManifest() { return { plugins: [] }; },
      },
    });

    const reg = createWidgetRegistry({
      state: memState,
      theme: signal(getResolvedTheme()),
      dispatcher: wb.dispatcher,
      allowFirstParty: true,
      onError: (err, paneId, kind) => widgetErrors.push(kind + ':' + paneId + ':' + String(err)),
    });
    swarm.registerWidgets(reg, {
      getViewerUserName: () => 'alex',
      registerChromeWidget: () => () => {},
      registerCommand: (spec, sig) => wb.dispatcher.registerCommand(null, spec, sig ?? new AbortController().signal),
      registerOmniboxProvider: () => () => {},
      omniboxConfig: { enabled: false },
    });

    const paramsObj = () => ({ ...wb.params.peek() });
    const handles = new Map();
    for (const kind of ['swarm.feed', 'swarm.thread']) {
      wb.registerWidget(kind, (slotHost, ctx) => {
        let mounted = null;
        const paneId = 'slot:' + kind;
        void reg.mount({ kind, paneId, root: slotHost, signal: ctx.signal, params: paramsObj() })
          .then((mw) => {
            if (ctx.signal.aborted) { mw.unmount(); return; }
            mounted = mw;
            handles.set(paneId, mw);
            mw.setParams(paramsObj());
          })
          .catch((err) => widgetErrors.push(kind + ':' + String(err)));
        return () => {
          handles.delete(paneId);
          mounted?.unmount();
          mounted = null;
        };
      });
    }
    effect(() => {
      const p = { ...wb.params.value };
      for (const mw of handles.values()) mw.setParams(p);
    });

    window.__inv = { wb, widgetErrors };
  </script>
</body>
</html>`;
}

function buildStageHtml(origin: string): string {
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Impromptu Component Invariants</title>
${buildStylesheets(origin, false)}
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body style="margin:0;padding:12px;">
  <div id="stage"></div>
  <script type="module">
    import * as omnibox from '@imp/components/omnibox.js';
    import * as composer from '@imp/components/composer.js';
    import * as feed from '@imp/components/feed.js';
    import * as scroll from '@imp/components/scroll.js';
    omnibox.defineOmnibox();
    composer.defineComposer();
    feed.defineFeed();
    scroll.defineScroll();
    window.__stage = { omnibox, composer, feed, scroll };
  </script>
</body>
</html>`;
}

class CdpSession {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  private readonly listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: unknown;
        error?: { message?: string };
      };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
        else p.res(msg.result);
      } else if (msg.method) {
        for (const fn of this.listeners.get(msg.method) ?? []) fn(msg.params ?? {});
      }
    });
    ws.addEventListener('close', () => {
      for (const p of this.pending.values()) p.rej(new Error('CDP WebSocket closed'));
      this.pending.clear();
    });
  }

  static async connect(url: string): Promise<CdpSession> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', () => rej(new Error(`WebSocket error: ${url}`)), { once: true });
    });
    return new CdpSession(ws);
  }

  on(method: string, fn: (p: Record<string, unknown>) => void): void {
    const arr = this.listeners.get(method) ?? [];
    arr.push(fn);
    this.listeners.set(method, arr);
  }

  send<T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((res, rej) => {
      this.pending.set(id, { res: res as (v: unknown) => void, rej });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T = unknown>(expression: string): Promise<T> {
    const out = await this.send<{
      result?: { value?: T };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    }>('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (out.exceptionDetails) {
      throw new Error(out.exceptionDetails.exception?.description ?? out.exceptionDetails.text ?? 'eval failed');
    }
    return out.result?.value as T;
  }

  close(): void {
    try {
      this.ws.close();
    } catch {
      /* ignore */
    }
  }
}

interface Rect {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function waitFrames(cdp: CdpSession, count = 3): Promise<void> {
  await cdp.eval(
    `new Promise((r) => { let k = ${count}; const s = () => (--k <= 0 ? r() : requestAnimationFrame(s)); requestAnimationFrame(s); })`,
  );
}

async function waitFor(cdp: CdpSession, predicateExpr: string, label: string, timeoutMs = 8_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await cdp.eval<boolean>(`Boolean(${predicateExpr})`)) return;
    await sleep(30);
  }
  throw new Error(`timed out waiting for ${label}`);
}

async function setViewport(
  cdp: CdpSession,
  width: number,
  height: number,
  coarse: boolean,
  reducedMotion = false,
): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: coarse,
  });
  await cdp.send(
    'Emulation.setTouchEmulationEnabled',
    coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false },
  );
  await cdp.send('Emulation.setEmulatedMedia', {
    features: [
      { name: 'pointer', value: coarse ? 'coarse' : 'fine' },
      { name: 'any-pointer', value: coarse ? 'coarse' : 'fine' },
      { name: 'hover', value: coarse ? 'none' : 'hover' },
      { name: 'prefers-reduced-motion', value: reducedMotion ? 'reduce' : 'no-preference' },
    ],
  });
  await cdp.eval('window.dispatchEvent(new Event("resize"))');
  await waitFrames(cdp, 4);
}

interface DecodedPng {
  readonly width: number;
  readonly height: number;
  readonly bpp: number;
  readonly data: Buffer;
}

/** Decodes an 8-bit RGB/RGBA PNG frame from `Page.captureScreenshot` without external deps. */
function decodePng(base64: string): DecodedPng {
  const buf = Buffer.from(base64, 'base64');
  let off = 8;
  let width = 0;
  let height = 0;
  let colorType = 0;
  const idats: Buffer[] = [];
  while (off + 8 <= buf.length) {
    const len = buf.readUInt32BE(off);
    const type = buf.subarray(off + 4, off + 8).toString('ascii');
    const chunk = buf.subarray(off + 8, off + 8 + len);
    off += 12 + len;
    if (type === 'IHDR') {
      width = chunk.readUInt32BE(0);
      height = chunk.readUInt32BE(4);
      colorType = chunk[9]!;
      assert.equal(chunk[8], 8, 'expected 8-bit PNG from CDP');
      assert.ok(colorType === 2 || colorType === 6, `unsupported PNG colorType=${colorType}`);
    } else if (type === 'IDAT') {
      idats.push(chunk);
    } else if (type === 'IEND') {
      break;
    }
  }
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  const raw = inflateSync(Buffer.concat(idats));
  const data = Buffer.allocUnsafe(height * stride);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)]!;
    const src = y * (stride + 1) + 1;
    const dst = y * stride;
    for (let x = 0; x < stride; x++) {
      const v = raw[src + x]!;
      const a = x >= bpp ? data[dst + x - bpp]! : 0;
      const b = y > 0 ? data[dst - stride + x]! : 0;
      const c = x >= bpp && y > 0 ? data[dst - stride + x - bpp]! : 0;
      let pred = 0;
      if (filter === 1) pred = a;
      else if (filter === 2) pred = b;
      else if (filter === 3) pred = (a + b) >> 1;
      else if (filter === 4) {
        const p = a + b - c;
        const pa = Math.abs(p - a);
        const pb = Math.abs(p - b);
        const pc = Math.abs(p - c);
        pred = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      }
      data[dst + x] = (v + pred) & 0xff;
    }
  }
  return { width, height, bpp, data };
}

function countChangedPixels(a: DecodedPng, b: DecodedPng, rect: Rect): number {
  assert.equal(a.width, b.width);
  assert.equal(a.height, b.height);
  const x0 = Math.max(0, Math.floor(rect.x));
  const y0 = Math.max(0, Math.floor(rect.y));
  const x1 = Math.min(a.width, Math.ceil(rect.x + rect.width));
  const y1 = Math.min(a.height, Math.ceil(rect.y + rect.height));
  const stride = a.width * a.bpp;
  let changed = 0;
  for (let y = y0; y < y1; y++) {
    for (let x = x0; x < x1; x++) {
      const i = y * stride + x * a.bpp;
      const delta =
        Math.abs(a.data[i]! - b.data[i]!) +
        Math.abs(a.data[i + 1]! - b.data[i + 1]!) +
        Math.abs(a.data[i + 2]! - b.data[i + 2]!);
      if (delta > 6) changed += 1;
    }
  }
  return changed;
}

/**
 * Captures a single unclipped compositor frame. Passing `clip` to `Page.captureScreenshot`
 * drops Chromium's active `ElasticOverscroll` compositor displacement, so regions are diffed
 * atomically from one full-viewport PNG.
 */
async function captureViewport(cdp: CdpSession): Promise<DecodedPng> {
  const { data } = await cdp.send<{ data: string }>('Page.captureScreenshot', {
    format: 'png',
    fromSurface: true,
    captureBeyondViewport: false,
  });
  return decodePng(data);
}

async function probeTouchPull(
  cdp: CdpSession,
  opts: { x: number; startY: number; deltaY: number; contentClip: Rect; chromeClips: readonly Rect[] },
): Promise<{ moved: boolean; settled: boolean; chromeMoved: boolean; feedPx: number; chromePx: number }> {
  await waitFrames(cdp, 3);
  await sleep(150);
  const base = await captureViewport(cdp);

  await cdp.send('Input.dispatchTouchEvent', {
    type: 'touchStart',
    touchPoints: [{ x: opts.x, y: opts.startY, id: 1 }],
  });
  const steps = 10;
  for (let i = 1; i <= steps; i++) {
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{ x: opts.x, y: Math.round(opts.startY + (opts.deltaY * i) / steps), id: 1 }],
    });
    await sleep(16);
  }
  const held = await captureViewport(cdp);
  const feedPx = countChangedPixels(base, held, opts.contentClip);
  const chromePx = opts.chromeClips.reduce((sum, r) => sum + countChangedPixels(base, held, r), 0);
  const moved = feedPx > 0;
  const chromeMoved = chromePx > 0;

  await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  let settled = !moved;
  const deadline = Date.now() + 2_500;
  while (!settled && Date.now() < deadline) {
    await sleep(100);
    const cur = await captureViewport(cdp);
    if (countChangedPixels(base, cur, opts.contentClip) === 0) settled = true;
  }
  return { moved, settled, chromeMoved, feedPx, chromePx };
}

describe('UI headless-Chrome CDP invariants (write-protected)', { skip: SKIP_CDP }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let profileDir = '';
  let origin = '';
  let currentRoute = '';
  const errors: string[] = [];

  async function gotoWorkbench(): Promise<void> {
    if (currentRoute === '/') {
      await cdp!.eval(`(() => {
        document.documentElement.removeAttribute('data-motion');
        document.documentElement.setAttribute('data-theme', 'warm-paper');
        document.documentElement.setAttribute('data-scheme', 'light');
        window.__inv.wb.setParams({ view: 'chat', channel: '', thread: '' });
        const sc = document.querySelector('imp-feed')?.scrollerElement;
        if (sc) sc.removeAttribute('bounce');
      })()`);
      await waitFor(cdp!, `document.querySelectorAll('imp-feed imp-message').length >= 4`, 'workbench feed messages');
      await waitFrames(cdp!, 3);
      return;
    }
    await cdp!.send('Page.navigate', { url: `${origin}/` });
    await waitFor(
      cdp!,
      `window.__inv && document.querySelector('imp-feed')?.scrollerElement && document.querySelectorAll('imp-feed imp-message').length >= 4`,
      'workbench mount',
    );
    await waitFrames(cdp!, 4);
    currentRoute = '/';
  }

  async function gotoStage(): Promise<void> {
    if (currentRoute === '/stage') {
      await cdp!.eval(`document.getElementById('stage').replaceChildren()`);
      return;
    }
    await cdp!.send('Page.navigate', { url: `${origin}/stage` });
    await waitFor(cdp!, `window.__stage`, 'component stage mount');
    await waitFrames(cdp!, 2);
    currentRoute = '/stage';
  }

  before(async () => {
    if (!CHROME_BIN) {
      throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary was found');
    }
    server = createServer((req, res) => {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      if (url.pathname === '/') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(buildWorkbenchHtml(origin));
        return;
      }
      if (url.pathname === '/stage') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(buildStageHtml(origin));
        return;
      }
      if (url.pathname === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      if (url.pathname === '/api/settings') {
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' });
        res.end('{}');
        return;
      }
      const assetPrefix = `/assets/${MANIFEST_HASH}/`;
      if (url.pathname.startsWith(assetPrefix)) {
        const fp = resolveUiAsset(url.pathname.slice(assetPrefix.length));
        if (fp) {
          res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
          res.end(readFileSync(fp));
          return;
        }
      }
      if (url.pathname.startsWith('/plugin-assets/swarm/')) {
        const fp = resolve(SWARM_DIST_DIR, url.pathname.slice('/plugin-assets/swarm/'.length));
        if (fp.startsWith(`${SWARM_DIST_DIR}/`) && existsSync(fp)) {
          res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
          res.end(readFileSync(fp));
          return;
        }
      }
      if (url.pathname.startsWith('/plugin-assets/workbench/')) {
        const rel = url.pathname.slice('/plugin-assets/workbench/'.length);
        const base = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
        const fp = resolve(base, rel);
        if (fp.startsWith(`${base}/`) && existsSync(fp)) {
          res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
          res.end(readFileSync(fp));
          return;
        }
      }
      errors.push(`HTTP 404: ${url.pathname}`);
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    const tmpRoot = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
    profileDir = mkdtempSync(join(existsSync(tmpRoot) ? tmpRoot : tmpdir(), 'imp-inv-cdp-'));
    chrome = spawn(
      CHROME_BIN,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--disable-background-networking',
        '--enable-features=ElasticOverscroll',
        '--remote-debugging-port=0',
        `--user-data-dir=${profileDir}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 20_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) {
          clearTimeout(timer);
          res(m[1]);
        }
      });
      chrome!.once('exit', (code) => {
        clearTimeout(timer);
        rej(new Error(`Chrome exited before DevTools ready (code=${code}): ${buf}`));
      });
    });

    const browser = await CdpSession.connect(browserWs);
    const { targetId } = await browser.send<{ targetId: string }>('Target.createTarget', { url: 'about:blank' });
    browser.close();
    const port = new URL(browserWs).port;
    cdp = await CdpSession.connect(`ws://127.0.0.1:${port}/devtools/page/${targetId}`);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') {
        const args = (p['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        errors.push(`console.error: ${args.map((a) => a.description ?? String(a.value ?? '')).join(' ')}`);
      }
    });
    cdp.on('Runtime.exceptionThrown', (p) => {
      const d = p['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      errors.push(`exception: ${d?.exception?.description ?? d?.text ?? 'unknown'}`);
    });
  });

  afterEach(async () => {
    if (cdp && currentRoute === '/') {
      const wErrs = await cdp.eval<string[]>('window.__inv?.widgetErrors?.splice(0) ?? []');
      for (const e of wErrs) errors.push(`widgetError: ${e}`);
    }
    const batch = errors.splice(0);
    assert.deepEqual(batch, [], 'unexpected console/page/HTTP/widget errors during invariant test');
  });

  after(async () => {
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((r) => chrome!.once('exit', () => r()));
      chrome.kill('SIGTERM');
      const killTimer = setTimeout(() => chrome?.kill('SIGKILL'), 3_000);
      await exited;
      clearTimeout(killTimer);
    }
    if (server) await new Promise<void>((r) => server!.close(() => r()));
    if (profileDir) rmSync(profileDir, { recursive: true, force: true });
  });

  // INV-SCROLL-01: Real Chromium ElasticOverscroll bounces overflowing (top & bottom) and
  // short-content <imp-scroll> surfaces while keeping topbar/bottombar pinned, and suppresses
  // bounce under bounce="false", prefers-reduced-motion: reduce, and data-motion="reduce(d)".
  it('[INV-SCROLL-01] elastic overscroll bounces top/bottom/short content with pinned chrome and honors opt-outs', async () => {
    await setViewport(cdp!, 443, 862, true, false);
    await gotoWorkbench();

    try {
      const info = await cdp!.eval<{
        ob: { html: string; body: string; shell: string; scroll: string };
        scrollHeight: number;
        clientHeight: number;
        scRect: Rect;
        topRect: Rect | null;
        botRect: Rect | null;
      }>(`(() => {
        const shell = document.querySelector('imp-shell');
        const sc = document.querySelector('imp-feed').scrollerElement;
        const top = document.querySelector('[slot="topbar"], .imp-wb-topbar');
        const bot = document.querySelector('[slot="bottombar"], .imp-wb-bottombar');
        const toR = (el) => {
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return r.width > 4 && r.height > 4 ? { x: Math.ceil(r.x), y: Math.ceil(r.y), width: Math.floor(r.width), height: Math.floor(r.height) } : null;
        };
        sc.scrollTop = sc.scrollHeight;
        return {
          ob: {
            html: getComputedStyle(document.documentElement).overscrollBehaviorY,
            body: getComputedStyle(document.body).overscrollBehaviorY,
            shell: getComputedStyle(shell).overscrollBehaviorY,
            scroll: getComputedStyle(sc).overscrollBehaviorY,
          },
          scrollHeight: sc.scrollHeight,
          clientHeight: sc.clientHeight,
          scRect: toR(sc),
          topRect: toR(top),
          botRect: toR(bot),
        };
      })()`);

      assert.deepEqual(info.ob, { html: 'contain', body: 'contain', shell: 'contain', scroll: 'contain' });
      assert.ok(info.scrollHeight > info.clientHeight + 200, `expected overflowing feed (${info.scrollHeight}/${info.clientHeight})`);
      const contentClip: Rect = {
        x: info.scRect.x + 4,
        y: info.scRect.y + 6,
        width: Math.max(80, info.scRect.width - 8),
        height: Math.max(80, info.scRect.height - 12),
      };
      const chromeClips: Rect[] = [];
      if (info.topRect) chromeClips.push({ ...info.topRect, height: Math.max(4, info.topRect.height - 3) });
      if (info.botRect) chromeClips.push({ ...info.botRect, y: info.botRect.y + 3, height: Math.max(4, info.botRect.height - 3) });
      assert.ok(chromeClips.length >= 1, 'expected visible pinned chrome bar');
      const midX = Math.round(info.scRect.x + info.scRect.width / 2);
      const midY = Math.round(info.scRect.y + info.scRect.height / 2);

      // Bottom pull (drag finger upward while at bottom).
      const botPull = await probeTouchPull(cdp!, { x: midX, startY: midY + 100, deltaY: -240, contentClip, chromeClips });
      assert.equal(botPull.moved, true, 'bottom overscroll must elastically displace feed content');
      assert.equal(botPull.chromeMoved, false, 'pinned chrome must not move during bottom overscroll');
      assert.equal(botPull.settled, true, 'bottom overscroll must settle back to rest');

      // Top pull (drag finger downward while at scrollTop = 0).
      await cdp!.eval(`(() => { const sc = document.querySelector('imp-feed').scrollerElement; sc.scrollTop = 0; })()`);
      const topPull = await probeTouchPull(cdp!, { x: midX, startY: midY - 120, deltaY: 240, contentClip, chromeClips });
      assert.equal(topPull.moved, true, 'top overscroll must elastically displace feed content');
      assert.equal(topPull.chromeMoved, false, 'pinned chrome must not move during top overscroll');
      assert.equal(topPull.settled, true, 'top overscroll must settle back to rest');

      // bounce="false" suppresses elastic overscroll.
      const bounceOffOb = await cdp!.eval<string>(`(() => {
        const sc = document.querySelector('imp-feed').scrollerElement;
        sc.setAttribute('bounce', 'false');
        sc.scrollTop = 0;
        return getComputedStyle(sc).overscrollBehaviorY;
      })()`);
      assert.equal(bounceOffOb, 'none');
      const bounceOffPull = await probeTouchPull(cdp!, { x: midX, startY: midY - 120, deltaY: 240, contentClip, chromeClips });
      assert.equal(bounceOffPull.moved, false, 'bounce="false" must suppress elastic overscroll');
      await cdp!.eval(`document.querySelector('imp-feed').scrollerElement.removeAttribute('bounce')`);

      // prefers-reduced-motion: reduce suppresses bounce; data-motion="full" overrides; reduce/reduced force none.
      await setViewport(cdp!, 443, 862, true, true);
      const prmOb = await cdp!.eval<string>(`getComputedStyle(document.querySelector('imp-feed').scrollerElement).overscrollBehaviorY`);
      assert.equal(prmOb, 'none');
      const prmPull = await probeTouchPull(cdp!, { x: midX, startY: midY - 120, deltaY: 240, contentClip, chromeClips });
      assert.equal(prmPull.moved, false, 'prefers-reduced-motion: reduce must suppress elastic overscroll');

      const fullOverrideOb = await cdp!.eval<string>(`(() => {
        document.documentElement.setAttribute('data-motion', 'full');
        return getComputedStyle(document.querySelector('imp-feed').scrollerElement).overscrollBehaviorY;
      })()`);
      assert.equal(fullOverrideOb, 'contain');

      await setViewport(cdp!, 443, 862, true, false);
      for (const val of ['reduce', 'reduced']) {
        const attrOb = await cdp!.eval<string>(`(() => {
          document.documentElement.setAttribute('data-motion', ${JSON.stringify(val)});
          return getComputedStyle(document.querySelector('imp-feed').scrollerElement).overscrollBehaviorY;
        })()`);
        assert.equal(attrOb, 'none', `data-motion="${val}" must compute overscroll-behavior-y: none`);
      }
      await cdp!.eval(`document.documentElement.removeAttribute('data-motion')`);

      // Short (non-overflowing) channel still retains contain and elastic bounce with pinned chrome.
      await cdp!.eval(`window.__inv.wb.setParams({ view: 'chat', channel: 'short', thread: '' })`);
      await waitFor(cdp!, `document.querySelectorAll('imp-feed imp-message').length === 2`, 'short channel messages');
      const shortInfo = await cdp!.eval<{ sh: number; ch: number; ob: string }>(`(() => {
        const sc = document.querySelector('imp-feed').scrollerElement;
        return { sh: sc.scrollHeight, ch: sc.clientHeight, ob: getComputedStyle(sc).overscrollBehaviorY };
      })()`);
      assert.equal(shortInfo.ob, 'contain');
      assert.ok(shortInfo.sh <= shortInfo.ch, `expected non-overflowing short feed (${shortInfo.sh}/${shortInfo.ch})`);
      const shortPull = await probeTouchPull(cdp!, { x: midX, startY: midY - 120, deltaY: 240, contentClip, chromeClips });
      assert.equal(shortPull.moved, true, 'short non-overflowing <imp-scroll> must still bounce elastically');
      assert.equal(shortPull.chromeMoved, false, 'pinned chrome must stay fixed on short-content bounce');
      assert.equal(shortPull.settled, true, 'short-content bounce must settle back to rest');
    } finally {
      await setViewport(cdp!, 443, 862, true, false);
      await cdp!.eval(`(() => {
        document.documentElement.removeAttribute('data-motion');
        document.querySelector('imp-feed')?.scrollerElement?.removeAttribute('bounce');
        window.__inv.wb.setParams({ view: 'chat', channel: '', thread: '' });
      })()`);
    }
  });

  // INV-FOCUS-02: On mobile 443x862, entering/switching channel or thread views and closing
  // overlays never auto-focus the composer/omnibox; an explicit user tap focuses and accepts input.
  it('[INV-FOCUS-02] mobile 443x862 channel/thread entry leaves composer unfocused while explicit tap focuses', async () => {
    await setViewport(cdp!, 443, 862, true, false);
    await gotoWorkbench();

    const nav = await cdp!.eval<{
      initial: boolean;
      afterOpenThread: boolean;
      afterCloseThread: boolean;
      afterGoBack: boolean;
      afterChannelSwitch: boolean;
      afterTabReturn: boolean;
      afterDialogClose: boolean;
      tapPoint: { x: number; y: number };
    }>(`(async () => {
      const wb = window.__inv.wb;
      const inp = wb.omnibox.element.inputElement;
      const settle = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(r, 25))));
      const inComposer = () => Boolean(
        document.activeElement &&
        (document.activeElement === inp || document.activeElement.closest('imp-omnibox, imp-composer')),
      );

      await settle();
      const initial = inComposer();

      inp.focus();
      wb.openThread('msg-row-28', { focusOmnibox: true });
      await settle();
      const afterOpenThread = inComposer();

      inp.focus();
      wb.closeThread();
      await settle();
      const afterCloseThread = inComposer();

      inp.focus();
      wb.openThread('msg-row-28', { focusOmnibox: true });
      await settle();
      wb.goBack();
      await settle();
      const afterGoBack = inComposer();

      inp.focus();
      wb.setParams({ view: 'chat', channel: 'short', thread: '' });
      await settle();
      const afterChannelSwitch = inComposer();
      wb.setParams({ view: 'chat', channel: '', thread: '' });
      await settle();

      wb.navigateView('agents');
      await settle();
      inp.focus();
      wb.navigateView('chat');
      await settle();
      const afterTabReturn = inComposer();

      inp.focus();
      const dlg = document.createElement('imp-dialog');
      dlg.title = 'Invariant check';
      const ok = document.createElement('button');
      ok.type = 'button';
      ok.textContent = 'OK';
      dlg.appendChild(ok);
      document.body.appendChild(dlg);
      dlg.show();
      await settle();
      dlg.close('programmatic');
      await new Promise((r) => setTimeout(r, 300));
      const afterDialogClose = inComposer();
      dlg.remove();

      const r = inp.getBoundingClientRect();
      return {
        initial,
        afterOpenThread,
        afterCloseThread,
        afterGoBack,
        afterChannelSwitch,
        afterTabReturn,
        afterDialogClose,
        tapPoint: { x: Math.round(r.left + Math.min(40, r.width / 2)), y: Math.round(r.top + r.height / 2) },
      };
    })()`);

    assert.deepEqual(
      {
        initial: nav.initial,
        afterOpenThread: nav.afterOpenThread,
        afterCloseThread: nav.afterCloseThread,
        afterGoBack: nav.afterGoBack,
        afterChannelSwitch: nav.afterChannelSwitch,
        afterTabReturn: nav.afterTabReturn,
        afterDialogClose: nav.afterDialogClose,
      },
      {
        initial: false,
        afterOpenThread: false,
        afterCloseThread: false,
        afterGoBack: false,
        afterChannelSwitch: false,
        afterTabReturn: false,
        afterDialogClose: false,
      },
    );

    // Explicit touch tap on the omnibox input focuses it and accepts typing.
    await cdp!.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x: nav.tapPoint.x, y: nav.tapPoint.y, id: 1 }],
    });
    await cdp!.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await waitFor(
      cdp!,
      `document.activeElement === window.__inv.wb.omnibox.element.inputElement`,
      'omnibox focus after explicit tap',
      3_000,
    );
    await cdp!.send('Input.insertText', { text: 'hi' });
    const typed = await cdp!.eval<string>(`(() => {
      const el = window.__inv.wb.omnibox.element;
      const v = el.inputElement.value;
      el.value = '';
      el.inputElement.blur();
      return v;
    })()`);
    assert.equal(typed, 'hi');
  });

  // INV-COMPOSER-03: Multi-line <imp-omnibox> and <imp-composer> hide scrollbars when overflowing,
  // and typing `1. ` / `10. ` + Backspace restores the exact literal prefix without clipping markers.
  it('[INV-COMPOSER-03] hides multi-line composer scrollbars and preserves 1. + Backspace integrity', async () => {
    await setViewport(cdp!, 1024, 768, false, false);
    await gotoStage();

    const typeChars = async (txt: string): Promise<void> => {
      for (const ch of txt) await cdp!.send('Input.insertText', { text: ch });
    };
    const pressBackspace = async (): Promise<void> => {
      await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8 });
      await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8 });
    };

    const scrollbars = await cdp!.eval<Array<{ tag: string; sw: string; wkDisplay: string; overflowing: boolean; gutterPx: number }>>(`(async () => {
      const stage = document.getElementById('stage');
      window.__stage.omnibox.clearOmniboxPersistence();
      const omni = document.createElement('imp-omnibox');
      const comp = document.createElement('imp-composer');
      omni.style.inlineSize = '420px';
      comp.style.inlineSize = '420px';
      stage.append(omni, comp);
      const many = Array.from({ length: 16 }, (_, i) => 'Line ' + (i + 1)).join('\\n');
      omni.value = many;
      comp.value = many;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      window.__compInv = { omni, comp };
      return [
        ['imp-omnibox', omni.inputElement],
        ['imp-composer', comp.querySelector('.imp-composer-input')],
      ].map(([tag, el]) => {
        const cs = getComputedStyle(el);
        const wk = getComputedStyle(el, '::-webkit-scrollbar');
        const borders = parseFloat(cs.borderLeftWidth) + parseFloat(cs.borderRightWidth);
        return {
          tag,
          sw: cs.scrollbarWidth,
          wkDisplay: wk.display,
          overflowing: el.scrollHeight > el.clientHeight,
          gutterPx: Math.round(el.offsetWidth - el.clientWidth - borders),
        };
      });
    })()`);

    for (const row of scrollbars) {
      assert.equal(row.sw, 'none', `${row.tag} must compute scrollbar-width: none`);
      assert.equal(row.wkDisplay, 'none', `${row.tag} ::-webkit-scrollbar must compute display: none`);
      assert.equal(row.overflowing, true, `${row.tag} should overflow at 16 lines to test hidden scrollbar`);
      assert.equal(row.gutterPx, 0, `${row.tag} must not reserve a visible scrollbar gutter`);
    }

    const readOmni = () =>
      cdp!.eval<{ val: string; sel: number; olStart: string | null; blocks: string[]; listPos: string | null; pad: string | null }>(`(() => {
        const inp = window.__compInv.omni.inputElement;
        const list = inp.querySelector('ol, ul');
        const cs = list ? getComputedStyle(list) : null;
        return {
          val: inp.value,
          sel: inp.selectionStart,
          olStart: inp.querySelector('ol')?.getAttribute('start') ?? null,
          blocks: [...inp.children].map((e) => e.tagName),
          listPos: cs?.listStylePosition ?? null,
          pad: cs?.paddingInlineStart ?? null,
        };
      })()`);

    for (const [typed, expected] of [['1. ', '1.'], ['2. ', '2.'], ['10. ', '10.'], ['- ', '-']] as const) {
      await cdp!.eval(`(() => { const { omni } = window.__compInv; omni.value = ''; omni.inputElement.focus(); })()`);
      await typeChars(typed);
      const afterType = await readOmni();
      assert.equal(afterType.listPos, 'inside', `${typed} marker must stay inside scrollbox`);
      assert.equal(afterType.pad, '0px', `${typed} list must stay flush with input edge`);
      if (typed === '10. ') assert.equal(afterType.olStart, '10');
      await pressBackspace();
      const afterBs = await readOmni();
      assert.equal(afterBs.val, expected, `Backspace after ${JSON.stringify(typed)} must restore ${JSON.stringify(expected)}`);
      assert.equal(afterBs.sel, expected.length);
      assert.deepEqual(afterBs.blocks, ['P']);
    }

    // Soft-keyboard deleteContentBackward without Backspace keydown also restores '1.'.
    await cdp!.eval(`(() => { const { omni } = window.__compInv; omni.value = ''; omni.inputElement.focus(); })()`);
    await typeChars('1. ');
    const prevented = await cdp!.eval<boolean>(`(() => {
      const ev = new InputEvent('beforeinput', { inputType: 'deleteContentBackward', bubbles: true, cancelable: true });
      window.__compInv.omni.inputElement.dispatchEvent(ev);
      return ev.defaultPrevented;
    })()`);
    assert.equal(prevented, true);
    assert.equal((await readOmni()).val, '1.');

    // <imp-composer> also preserves '1. ' + Backspace -> '1.'.
    await cdp!.eval(`(() => { const { comp } = window.__compInv; comp.value = ''; comp.querySelector('.imp-composer-input').focus(); })()`);
    await typeChars('1. ');
    await pressBackspace();
    const compVal = await cdp!.eval<string>(`window.__compInv.comp.value`);
    assert.equal(compVal, '1.');
  });

  // INV-FEED-04: Bottom-pinned <imp-feed> suppresses the unread badge across appends, near-bottom
  // offsets, and height growth (while scrolled-up feeds do count unread), and omits msg-* chips.
  it('[INV-FEED-04] bottom-pinned feed keeps zero unread badge and omits spurious msg-* footer chips', async () => {
    await setViewport(cdp!, 1024, 768, false, false);
    await gotoStage();

    const pin = await cdp!.eval<Record<string, { pinned: boolean; unread: number; hidden: boolean; display: string }>>(`(async () => {
      const stage = document.getElementById('stage');
      const frames = (n = 2) => new Promise((r) => { const s = (k) => (k <= 0 ? r() : requestAnimationFrame(() => s(k - 1))); s(n); });
      const mk = (id, h = 64) => ({ id, h });
      const feed = document.createElement('imp-feed');
      feed.style.cssText = 'inline-size:420px;block-size:260px;';
      feed.renderItem = (it) => {
        const el = document.createElement('div');
        el.dataset.row = it.id;
        el.style.cssText = 'box-sizing:border-box;block-size:' + it.h + 'px;';
        el.textContent = 'Row ' + it.id;
        return el;
      };
      stage.appendChild(feed);
      const sc = feed.scrollerElement;
      const jump = feed.querySelector('.imp-feed-jump');
      const snap = () => ({
        pinned: feed.pinned.value,
        unread: feed.unreadCount.value,
        hidden: jump.hidden,
        display: getComputedStyle(jump).display,
      });

      feed.items = [mk('s1', 40), mk('s2', 40)];
      await frames();
      feed.items = [...feed.items, mk('s3', 40)];
      await frames();
      const shortFeed = snap();

      feed.items = Array.from({ length: 20 }, (_, i) => mk('m' + i, 63.4));
      await frames();
      sc.dispatchEvent(new WheelEvent('wheel', { deltaY: -4, bubbles: true, cancelable: true }));
      sc.scrollTop = Math.max(0, sc.scrollHeight - sc.clientHeight - 16);
      sc.dispatchEvent(new Event('scroll'));
      feed.items = [...feed.items, mk('m20', 80)];
      await frames();
      const nearBottom = snap();

      feed.querySelector('[data-row="m20"]').style.blockSize = '180px';
      feed.style.blockSize = '180px';
      await frames(3);
      feed.items = [...feed.items, mk('m21', 64)];
      await frames();
      const afterGrowth = snap();

      // Negative control: genuinely scrolling to top unpins and increments unread count.
      sc.dispatchEvent(new WheelEvent('wheel', { deltaY: -200, bubbles: true, cancelable: true }));
      sc.scrollTop = 0;
      sc.dispatchEvent(new Event('scroll'));
      await frames();
      feed.items = [...feed.items, mk('m22', 64)];
      await frames();
      const scrolledUp = snap();

      return { shortFeed, nearBottom, afterGrowth, scrolledUp };
    })()`);

    for (const key of ['shortFeed', 'nearBottom', 'afterGrowth'] as const) {
      assert.deepEqual(pin[key], { pinned: true, unread: 0, hidden: true, display: 'none' }, `${key} must stay pinned with 0 unread`);
    }
    assert.equal(pin['scrolledUp']!.pinned, false, 'scrolled-up feed must unpin');
    assert.equal(pin['scrolledUp']!.unread, 1, 'scrolled-up feed must count newly appended unread item');

    // Mounted swarm feed omits raw msg-*/node-*/post-*/thread-* footer chips while keeping task-99.
    await gotoWorkbench();
    const chipTexts = await cdp!.eval<string[]>(`(async () => {
      const sc = document.querySelector('imp-feed').scrollerElement;
      sc.scrollTop = sc.scrollHeight;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return [...document.querySelectorAll('imp-feed imp-message .swarm-msg-refs > *, imp-feed imp-message imp-chip')]
        .map((el) => (el.textContent ?? '').trim())
        .filter(Boolean);
    })()`);
    assert.equal(chipTexts.some((t) => t.includes('task-99')), true, `expected task-99 ref chip to render, got ${JSON.stringify(chipTexts)}`);
    for (const forbidden of ['msg-01a299f8-dead-beef', 'node-1797880000000-1', 'post-42', 'thread-9']) {
      assert.equal(chipTexts.some((t) => t.includes(forbidden)), false, `spurious footer chip leaked: ${forbidden} in ${JSON.stringify(chipTexts)}`);
    }
  });

  // INV-LAYOUT-05: Zero horizontal overflow across mobile (443x862) and desktop (1440x900),
  // feed and open-thread views, and light/dark themes (runtime errors checked in afterEach).
  it('[INV-LAYOUT-05] renders zero horizontal overflow across 443x862 and 1440x900 in light and dark themes', async () => {
    await gotoWorkbench();
    for (const [w, h, coarse] of [[443, 862, true], [1440, 900, false]] as const) {
      await setViewport(cdp!, w, h, coarse, false);
      for (const [theme, scheme] of [['warm-paper', 'light'], ['terminal-one-dark', 'dark']] as const) {
        for (const openThread of [false, true]) {
          const m = await cdp!.eval<{ docSw: number; docCw: number; bodySw: number; bodyCw: number }>(`(async () => {
            document.documentElement.setAttribute('data-theme', ${JSON.stringify(theme)});
            document.documentElement.setAttribute('data-scheme', ${JSON.stringify(scheme)});
            if (${openThread}) window.__inv.wb.openThread('msg-row-28');
            else window.__inv.wb.closeThread();
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return {
              docSw: document.documentElement.scrollWidth,
              docCw: document.documentElement.clientWidth,
              bodySw: document.body.scrollWidth,
              bodyCw: document.body.clientWidth,
            };
          })()`);
          assert.ok(m.docSw <= m.docCw, `html overflow at ${w}x${h} ${theme} thread=${openThread}: ${m.docSw} > ${m.docCw}`);
          assert.ok(m.bodySw <= m.bodyCw, `body overflow at ${w}x${h} ${theme} thread=${openThread}: ${m.bodySw} > ${m.bodyCw}`);
        }
      }
    }
  });
});
