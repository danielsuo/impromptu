// Real headless Chromium CDP tests for Slice 3 Native Intake (Workbench + Zone A):
// cold-start & warm-resume dedup, Live Audio Recording (mic permission check/request,
// timer, AnalyserNode bars, Pause/Resume, Cancel/Escape track.stop(), failed-send retry,
// Stop & Send Direct-Store upload+commit, denied/unsupported recovery, in-app toggle),
// Share-Sheet Intake (multi-chunk base64 readShareItem, raster preview + blob revocation,
// oversized warning, Chat/Task/Omnibox routing, clearShare on send & cancel), PWA query
// params, Zone A offline staging & search guidance, strict CSP, and >=44px touch targets.

import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type IncomingMessage, type Server, type ServerResponse, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { deflateSync } from 'node:zlib';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');
const SHA = '2222222222222222';
const NONCE = 'intake-cdp-nonce-01';
const CAPTURE_DIR = process.env['IMP_CAPTURE_DIR']?.trim() || '';

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.webmanifest': 'application/manifest+json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
};

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(event: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.on('error', rej);
    s.listen(0, '127.0.0.1', () => {
      const p = (s.address() as AddressInfo).port;
      s.close((e) => (e ? rej(e) : res(p)));
    });
  });
}

async function waitUntil(fn: () => Promise<boolean> | boolean, label: string, timeoutMs = 12_000): Promise<void> {
  const end = Date.now() + timeoutMs;
  while (Date.now() < end) {
    if (await fn()) return;
    await sleep(30);
  }
  throw new Error(`timed out waiting for ${label}`);
}

function readBody(req: IncomingMessage): Promise<Buffer> {
  return new Promise((res, rej) => {
    const parts: Buffer[] = [];
    req.on('data', (c: Buffer) => parts.push(c));
    req.on('end', () => res(Buffer.concat(parts)));
    req.on('error', rej);
  });
}

/** Generates a crisp valid 48x48 RGB gradient PNG for multi-chunk preview testing. */
function makeSamplePng(w = 48, h = 48): Buffer {
  const crcTable = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    crcTable[n] = c >>> 0;
  }
  const crc32 = (buf: Buffer): number => {
    let c = 0xffffffff;
    for (let i = 0; i < buf.length; i += 1) c = crcTable[(c ^ buf[i]!) & 0xff]! ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type: string, data: Buffer): Buffer => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length, 0);
    const td = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(td), 0);
    return Buffer.concat([len, td, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  const raw = Buffer.alloc(h * (1 + w * 3));
  for (let y = 0; y < h; y += 1) {
    const row = y * (1 + w * 3);
    raw[row] = 0;
    for (let x = 0; x < w; x += 1) {
      const p = row + 1 + x * 3;
      raw[p] = Math.round(48 + (x / w) * 140);
      raw[p + 1] = Math.round(110 + (y / h) * 100);
      raw[p + 2] = Math.round(210 - (x / w) * 60);
    }
  }
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

async function openCdp(wsUrl: string): Promise<CdpClient> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(e), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const slot = pending.get(msg.id);
      if (!slot) return;
      pending.delete(msg.id);
      if (msg.error) slot.rej(new Error(msg.error.message ?? 'CDP error'));
      else slot.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  return {
    send: (method, params) => new Promise((res, rej) => {
      const id = ++seq;
      const timer = setTimeout(() => {
        if (pending.delete(id)) rej(new Error(`CDP timeout: ${method}`));
      }, 20_000);
      pending.set(id, {
        res: (v) => { clearTimeout(timer); res(v); },
        rej: (e) => { clearTimeout(timer); rej(e); },
      });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (event, fn) => {
      const arr = listeners.get(event) ?? [];
      arr.push(fn);
      listeners.set(event, arr);
    },
    close: () => { try { ws.close(); } catch { /* ignore */ } },
  };
}

async function evalJs<T>(cdp: CdpClient, expression: string): Promise<T> {
  const out = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (out['exceptionDetails']) {
    throw new Error(`eval failed: ${JSON.stringify(out['exceptionDetails'])}`);
  }
  return (out['result'] as { value: T } | undefined)?.value as T;
}

async function setVp(c: CdpClient, width: number, height: number, mobile: boolean): Promise<void> {
  await c.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
  await c.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
  await evalJs(c, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
}

async function setThemeScheme(c: CdpClient, theme: string, scheme: 'dark' | 'light'): Promise<void> {
  await evalJs(c, `(() => {
    const r = document.documentElement;
    r.setAttribute('data-theme', ${JSON.stringify(theme)});
    r.setAttribute('data-scheme', ${JSON.stringify(scheme)});
    return new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
  })()`);
}

async function capture(c: CdpClient, name: string): Promise<void> {
  if (!CAPTURE_DIR) return;
  mkdirSync(CAPTURE_DIR, { recursive: true });
  await sleep(220);
  const shot = await c.send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(join(CAPTURE_DIR, `${name}.png`), Buffer.from(String(shot['data']), 'base64'));
}

async function clickTestId(c: CdpClient, testId: string): Promise<void> {
  const pt = await evalJs<{ x: number; y: number } | null>(c, `(() => {
    const el = document.querySelector('[data-testid="${testId}"]');
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  })()`);
  assert.ok(pt, `missing [data-testid="${testId}"]`);
  await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
  await c.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  await c.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
}

function buildHarnessInitScript(opts: {
  readonly files: Record<string, { readonly b64: string; readonly mime: string; readonly name: string }>;
  readonly chunkCap: number;
  readonly coldPending?: readonly unknown[];
  readonly drainActions?: readonly unknown[];
  readonly micCheck?: string;
  readonly micRequest?: string | null;
  readonly directStoreOrigin?: string;
  readonly disableMediaRecorder?: boolean;
}): string {
  return `(() => {
    window.__niLog = {
      ready: 0, drain: 0, reads: [], cleared: [], micChecks: 0, micRequests: 0,
      tracks: [], activeUrls: new Set(), createdUrls: 0, revokedUrls: 0,
      cspViolations: [], rejections: [], dialogOpens: 0,
      micCheck: ${JSON.stringify(opts.micCheck ?? 'prompt')},
      micRequest: ${JSON.stringify(opts.micRequest === undefined ? 'granted' : opts.micRequest)},
      drainQueue: ${JSON.stringify(opts.drainActions ?? [])},
    };
    const log = window.__niLog;
    document.addEventListener('securitypolicyviolation', (e) => {
      log.cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
    });
    window.addEventListener('unhandledrejection', (e) => {
      log.rejections.push(String(e.reason));
    });
    const origCreate = URL.createObjectURL.bind(URL);
    const origRevoke = URL.revokeObjectURL.bind(URL);
    URL.createObjectURL = (b) => { const u = origCreate(b); log.activeUrls.add(u); log.createdUrls += 1; return u; };
    URL.revokeObjectURL = (u) => { log.activeUrls.delete(u); log.revokedUrls += 1; return origRevoke(u); };

    const files = ${JSON.stringify(opts.files)};
    const chunkCap = ${opts.chunkCap};
    const decode = (b64) => {
      const s = atob(b64);
      const a = new Uint8Array(s.length);
      for (let i = 0; i < s.length; i += 1) a[i] = s.charCodeAt(i);
      return a;
    };
    const encode = (u8) => {
      let s = '';
      for (let i = 0; i < u8.length; i += 1) s += String.fromCharCode(u8[i]);
      return btoa(s);
    };

    window.__impPendingNativeActions = ${JSON.stringify(opts.coldPending ?? [])};
    ${opts.directStoreOrigin ? `window.__impDirectStoreConfig = { stores: [{ id: 'default', url: ${JSON.stringify(opts.directStoreOrigin)}, label: 'Main' }], activeStoreId: 'default' };` : ''}

    const api = {
      ready: async () => { log.ready += 1; return { ok: true }; },
      drainPending: async () => {
        log.drain += 1;
        const local = Array.isArray(window.__impPendingNativeActions) ? window.__impPendingNativeActions.splice(0) : [];
        const remote = log.drainQueue.splice(0);
        return { actions: local.concat(remote) };
      },
      readShareItem: async (args) => {
        const f = files[args.path];
        if (!f) throw new Error('not found: ' + args.path);
        const bytes = decode(f.b64);
        const off = args.offset || 0;
        const len = Math.min(args.length || chunkCap, chunkCap);
        const slice = bytes.subarray(off, Math.min(bytes.length, off + len));
        const eof = off + slice.length >= bytes.length;
        log.reads.push({ id: args.id, path: args.path, offset: off, bytesRead: slice.length, eof });
        return { base64: encode(slice), offset: off, bytesRead: slice.length, size: bytes.length, eof, mime: f.mime, name: f.name };
      },
      clearShare: async (args) => { log.cleared.push(args.id); return { ok: true, deleted: true }; },
      checkMicrophonePermission: async () => { log.micChecks += 1; return { status: log.micCheck }; },
    };
    if (log.micRequest !== null) {
      api.requestMicrophonePermission = async () => { log.micRequests += 1; return { status: log.micRequest }; };
    }
    Object.defineProperty(window, 'ImpNativeIntake', { value: Object.freeze(api), configurable: true });

    const fakeMedia = {
      getUserMedia: async () => {
        const t1 = { kind: 'audio', stopped: false, stop() { this.stopped = true; } };
        const t2 = { kind: 'audio', stopped: false, stop() { this.stopped = true; } };
        log.tracks.push(t1, t2);
        return { getTracks: () => [t1, t2] };
      },
    };
    Object.defineProperty(navigator, 'mediaDevices', { value: fakeMedia, configurable: true });

    ${opts.disableMediaRecorder ? `window.MediaRecorder = undefined;` : `
    class FakeMediaRecorder {
      static isTypeSupported(m) { return m === 'audio/webm;codecs=opus' || m === 'audio/webm'; }
      constructor(_stream, o) {
        this.mimeType = (o && o.mimeType) || 'audio/webm';
        this.state = 'inactive';
        this.ondataavailable = null;
        this.onstop = null;
        this.onerror = null;
      }
      start() {
        this.state = 'recording';
        setTimeout(() => {
          if (this.state === 'recording' && this.ondataavailable) {
            this.ondataavailable({ data: new Blob([new Uint8Array(12288).fill(7)], { type: this.mimeType }) });
          }
        }, 40);
      }
      pause() { this.state = 'paused'; }
      resume() { this.state = 'recording'; }
      stop() {
        if (this.state === 'inactive') return;
        this.state = 'inactive';
        if (this.ondataavailable) {
          this.ondataavailable({ data: new Blob([new Uint8Array(4096).fill(9)], { type: this.mimeType }) });
        }
        if (this.onstop) setTimeout(() => this.onstop && this.onstop(), 10);
      }
    }
    window.MediaRecorder = FakeMediaRecorder;
    `}

    const profile = [42, 88, 145, 205, 172, 232, 190, 128, 215, 240, 168, 198, 134, 96, 152, 64];
    class FakeAudioContext {
      constructor() { this.state = 'running'; }
      createMediaStreamSource() { return { connect() {}, disconnect() {} }; }
      createAnalyser() {
        return {
          fftSize: 64,
          smoothingTimeConstant: 0.7,
          frequencyBinCount: 32,
          disconnect() {},
          getByteFrequencyData(arr) {
            for (let i = 0; i < arr.length; i += 1) arr[i] = profile[Math.floor(i / 2) % profile.length];
          },
        };
      }
      async close() { this.state = 'closed'; }
    }
    window.AudioContext = FakeAudioContext;
  })();`;
}

describe('Native intake & voice recorder CDP (Workbench + Zone A)', () => {
  it('verifies cold/warm router, recording lifecycle, multi-chunk share intake, PWA params, Zone A staging, and responsive layout', async () => {
    const chromeBin = findChromeBin();
    assert.ok(chromeBin, 'headless Chromium required for native_intake CDP test');

    const pngBytes = makeSamplePng(48, 48);
    const pdfBytes = Buffer.from('%PDF-1.4\n' + 'Impromptu mobile share-sheet sample report line.\n'.repeat(12) + '%%EOF\n');
    const chunkCap = Math.max(64, Math.floor(Math.min(pngBytes.length, pdfBytes.length) / 3));
    const files = {
      'architecture-preview.png': { b64: pngBytes.toString('base64'), mime: 'image/png', name: 'architecture-preview.png' },
      'q4-release-checklist.pdf': { b64: pdfBytes.toString('base64'), mime: 'application/pdf', name: 'q4-release-checklist.pdf' },
    };

    const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-ni-cdp-'));
    const zaDist = join(tmpDir, 'za-dist');
    const zaWww = join(tmpDir, 'za-www');
    execFileSync(resolve(REPO_ROOT, 'clients/mobile/scripts/sync_web.sh'), ['--dist', zaDist, '--out', zaWww], {
      cwd: REPO_ROOT,
      stdio: 'pipe',
    });

    const port = await allocPort();
    const origin = `http://127.0.0.1:${port}`;
    const uploadedBlobs: Array<{ sha256: string; mime: string; bytes: Buffer }> = [];
    const commits: Array<Record<string, unknown>> = [];
    const failedCommits: Array<Record<string, unknown>> = [];
    let failNextCommit = false;
    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css' && f !== 'diff_view.css')
      .sort();

    const buildManifest = () => ({
      ok: true,
      ui_version: 'ni-v1',
      asset_manifest_hash: SHA,
      user_name: 'alex',
      disabled: [],
      enabled: [
        {
          name: 'workbench', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          bootUrl: `/plugin-assets/workbench/${SHA}/ui/dist/boot.js`,
          entryUrl: `/plugin-assets/workbench/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'settings', plugin: 'workbench', title: 'Settings', description: 'Open Settings.',
            icon: 'settings', ariaLabel: 'Settings', nav: 'actions', navOrder: 100, defaultPriority: 1000,
            mode: 'module', layout: 'pane', widget: 'workbench.settings',
            params: ['section', 'q'], filterParams: ['q'], omnibox: true, focus: true,
          }],
        },
        {
          name: 'comm', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/comm/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'chat', plugin: 'comm', title: 'Chat', description: 'Chat',
            icon: 'message-circle', ariaLabel: 'Chat', nav: 'primary', navOrder: 10, defaultPriority: 10,
            mode: 'module', layout: 'pane', widget: 'comm.feed',
            params: ['channel', 'thread', 'q'], omnibox: true, focus: true,
          }],
        },
      ],
    });

    const commJs = `export function registerWorkbenchPlugin(wb) {
      wb.registerPlugin({
        plugin: 'comm',
        commands: [{ id: 'comm.send', title: 'Send', description: 'Send', door: 'two-way', capabilities: [], run: () => ({ ok: true }) }],
        composer: { commandId: 'comm.send', targetPageId: 'chat', detailParam: 'thread', supportsAttachments: true },
        widgets: {
          'comm.feed': (el) => {
            const d = document.createElement('div');
            d.style.padding = 'var(--imp-space-4)';
            d.style.color = 'var(--imp-fg-muted)';
            d.textContent = 'Chat · #main';
            el.append(d);
          },
        },
      });
    }`;

    const importMap = {
      imports: {
        '@imp/theme': `/assets/${SHA}/ui/theme/index.js`,
        '@imp/core/': `/assets/${SHA}/ui/core/`,
        '@imp/components/': `/assets/${SHA}/ui/components/`,
      },
    };

    const renderWbHtml = (): string => `<!doctype html>
<html lang="en" dir="ltr" data-theme="terminal-one-dark" data-scheme="dark">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="imp-ui-build-id" content="ni-v1">
<meta name="imp-asset-manifest" content="${SHA}">
<meta name="imp-instance-id" content="ni-inst">
<meta name="imp-user-name" content="alex">
<link rel="manifest" href="/manifest.webmanifest">
<link rel="stylesheet" href="/ui/dist/theme.css">
<link rel="stylesheet" href="/ui/theme/themes/terminal-one-dark.css">
<link rel="stylesheet" href="/ui/dist/boot.css">
${compCss.map((c) => `<link rel="stylesheet" href="/ui/components/${c}">`).join('\n')}
${['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'].map((c) => `<link rel="stylesheet" href="/packages/workbench/ui/${c}.css">`).join('\n')}
<script type="importmap" nonce="${NONCE}">${JSON.stringify(importMap)}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(buildManifest())}</script>
</head>
<body><div id="imp-root"></div>
<script type="module" nonce="${NONCE}" src="/plugin-assets/workbench/${SHA}/ui/dist/boot.js"></script>
</body></html>`;

    const sseClients = new Set<ServerResponse>();
    const srv: Server = createHttpServer((req, res) => {
      void (async () => {
        const u = new URL(req.url ?? '/', origin);
        const p = u.pathname;
        if (p === '/') {
          res.writeHead(200, {
            'content-type': MIME['.html']!,
            'cache-control': 'no-store',
            'permissions-policy': 'camera=(), microphone=(self), geolocation=(), payment=(), usb=()',
            'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' blob: data:; media-src 'self' blob:; connect-src 'self'`,
          });
          res.end(renderWbHtml());
          return;
        }
        if (p === '/manifest.webmanifest') {
          res.writeHead(200, { 'content-type': MIME['.webmanifest']! });
          res.end(readFileSync(resolve(REPO_ROOT, 'clients/web/static/manifest.webmanifest')));
          return;
        }
        if (p === '/favicon.ico' || p === '/favicon.svg') {
          res.writeHead(204);
          res.end();
          return;
        }
        if (p.startsWith('/za/')) {
          const rel = p.slice(4) || 'index.html';
          const fp = resolve(zaWww, rel);
          if (fp.startsWith(zaWww) && existsSync(fp)) {
            res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
            res.end(readFileSync(fp));
            return;
          }
          res.writeHead(404);
          res.end();
          return;
        }
        if (p === '/api/v1/blobs' && req.method === 'POST') {
          const bytes = await readBody(req);
          const sha256 = createHash('sha256').update(bytes).digest('hex');
          const mime = String(req.headers['content-type'] ?? 'application/octet-stream');
          uploadedBlobs.push({ sha256, mime, bytes });
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ id: sha256, sha256, mime_type: mime, size_bytes: bytes.length }));
          return;
        }
        if (p === '/api/v1/commit' && req.method === 'POST') {
          const body = JSON.parse((await readBody(req)).toString('utf8')) as Record<string, unknown>;
          if (failNextCommit) {
            failNextCommit = false;
            failedCommits.push(body);
            res.writeHead(500, { 'content-type': MIME['.json']! });
            res.end(JSON.stringify({ error: 'Temporary store error' }));
            return;
          }
          commits.push(body);
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ ok: true, head_seq: commits.length + 1, seq: commits.length + 1 }));
          return;
        }
        if (p.startsWith('/api/')) {
          if (p === '/api/events' || p === '/api/v1/events' || p === '/api/v1/watch') {
            res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
            res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'uid-ni', seq: 1, schema_version: 1, ui_version: 'ni-v1' })}\n\n`);
            sseClients.add(res);
            req.on('close', () => sseClients.delete(res));
            return;
          }
          res.setHeader('content-type', MIME['.json']!);
          if (p === '/api/mvp/plugins') res.end(JSON.stringify(buildManifest()));
          else if (p === '/api/hello') res.end(JSON.stringify({ ok: true, capabilities: [], auth_required: false, principal: 'alex', instance_id: 'ni-inst' }));
          else if (p === '/api/version') res.end(JSON.stringify({ ui_version: 'ni-v1', asset_manifest_hash: SHA, build_id: 'ni-v1', schema_version: 1, min_client_schema_version: 1 }));
          else res.end(JSON.stringify({ ok: true, seq: 1, head_seq: 1, results: [], nodes: [], edges: [], items: [], messages: [], channels: [], stores: [], has_more: false }));
          return;
        }
        if (p === `/plugin-assets/comm/${SHA}/ui/dist/index.js`) {
          res.writeHead(200, { 'content-type': MIME['.js']! });
          res.end(commJs);
          return;
        }
        const coreM = new RegExp(`^/assets/${SHA}/ui/(theme|core|components)/(.+)$`).exec(p);
        if (coreM) {
          const sub = coreM[2]!;
          const slash = sub.lastIndexOf('/');
          const fp = slash >= 0
            ? resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, sub.slice(0, slash), 'dist', sub.slice(slash + 1))
            : resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, 'dist', sub);
          if (sub.endsWith('.js') && existsSync(fp)) { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); return; }
        }
        const wbM = /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(.+)$/.exec(p);
        if (wbM) {
          const sub = wbM[1]!;
          const fp = resolve(WB_UI, 'dist', sub);
          if (sub.endsWith('.js') && existsSync(fp)) { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); return; }
        }
        if (p.startsWith('/ui/') || p.startsWith('/packages/workbench/ui/')) {
          const fp = resolve(REPO_ROOT, p.startsWith('/ui/') ? `clients/web/${p.slice(4)}` : p.slice(1));
          if (fp.startsWith(REPO_ROOT) && existsSync(fp)) {
            res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
            res.end(readFileSync(fp));
            return;
          }
        }
        res.writeHead(404);
        res.end();
      })();
    });

    await new Promise<void>((r) => srv.listen(port, '127.0.0.1', () => r()));
    const dbgPort = await allocPort();
    const userData = join(tmpDir, 'chrome');
    const chrome: ChildProcess = spawn(
      chromeBin,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        `--remote-debugging-port=${dbgPort}`,
        `--user-data-dir=${userData}`,
        'about:blank',
      ],
      { stdio: 'ignore' },
    );

    const openPage = async (initScript: string, url: string, vp: [number, number, boolean]): Promise<CdpClient> => {
      const target = (await (await fetch(`http://127.0.0.1:${dbgPort}/json/new?about:blank`, { method: 'PUT' })).json()) as {
        webSocketDebuggerUrl: string;
      };
      const c = await openCdp(target.webSocketDebuggerUrl);
      await c.send('Page.enable');
      await c.send('Runtime.enable');
      await setVp(c, vp[0], vp[1], vp[2]);
      await c.send('Page.addScriptToEvaluateOnNewDocument', { source: initScript });
      await c.send('Page.navigate', { url });
      return c;
    };

    try {
      await waitUntil(async () => {
        try { return (await fetch(`http://127.0.0.1:${dbgPort}/json/version`)).ok; } catch { return false; }
      }, 'chrome debug port');

      // 1. Cold-start Workbench with pre-queued `record` shortcut (plus duplicate in drainPending).
      const c1 = await openPage(
        buildHarnessInitScript({
          files,
          chunkCap,
          coldPending: [{ type: 'shortcut', action: 'record' }],
          drainActions: [{ type: 'shortcut', action: 'record' }],
          micCheck: 'prompt',
          micRequest: 'granted',
          directStoreOrigin: origin,
        }),
        `${origin}/`,
        [390, 844, true],
      );
      await waitUntil(
        () => evalJs<boolean>(c1, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'recording'`),
        'cold-start recording dialog open',
      );
      await sleep(1100);
      const recCheck = await evalJs<{
        count: number; timer: string; status: string; micChecks: number; micRequests: number;
        ready: number; drain: number; overflow: boolean; targets: Array<[string, number, number, number]>;
        barScales: string[];
      }>(c1, `(() => {
        const dlg = document.querySelector('[data-testid="voice-recorder-dialog"]');
        const surf = dlg.querySelector('.imp-dialog-surface');
        const ids = ['voice-recorder-cancel', 'voice-recorder-pause', 'voice-recorder-send', 'voice-recorder-dest-chat', 'voice-recorder-dest-task'];
        return {
          count: document.querySelectorAll('[data-testid="voice-recorder-dialog"]').length,
          timer: document.querySelector('[data-testid="voice-recorder-timer"]').textContent,
          status: document.querySelector('[data-testid="voice-recorder-status"]').textContent,
          micChecks: window.__niLog.micChecks,
          micRequests: window.__niLog.micRequests,
          ready: window.__niLog.ready,
          drain: window.__niLog.drain,
          overflow: surf.scrollWidth > surf.clientWidth + 1 || surf.getBoundingClientRect().right > window.innerWidth + 1,
          targets: ids.map((id) => { const r = document.querySelector('[data-testid="' + id + '"]').getBoundingClientRect(); return [id, Math.round(r.width), Math.round(r.height), Math.round(r.top)]; }),
          barScales: Array.from(document.querySelectorAll('.imp-vr-bar')).map((b) => b.style.transform),
        };
      })()`);
      assert.equal(recCheck.count, 1, 'opens exactly once on cold start');
      assert.equal(recCheck.status, 'Recording');
      assert.notEqual(recCheck.timer, '00:00', 'elapsed timer ticks');
      assert.equal(recCheck.micChecks, 1);
      assert.equal(recCheck.micRequests, 1);
      assert.equal(recCheck.ready, 1);
      assert.ok(recCheck.drain >= 1);
      assert.equal(recCheck.overflow, false, 'no horizontal overflow at 390x844');
      for (const [id, w, h] of recCheck.targets) {
        assert.ok(w >= 44 && h >= 44, `${id} touch target ${w}x${h} < 44x44`);
      }
      assert.ok(
        Math.abs(recCheck.targets[0]![3] - recCheck.targets[2]![3]) <= 2,
        `recorder footer should stay single-row at 390px: ${JSON.stringify(recCheck.targets.slice(0, 3))}`,
      );
      assert.ok(new Set(recCheck.barScales).size > 3, 'AnalyserNode drives distinct live level bars');

      // Screenshots: Recording sheet 390x844 & 1440x900 Dark/Light.
      await capture(c1, 'record-mobile-dark');
      await setThemeScheme(c1, 'default', 'light');
      await capture(c1, 'record-mobile-light');
      await setVp(c1, 1440, 900, false);
      await capture(c1, 'record-desktop-light');
      await setThemeScheme(c1, 'terminal-one-dark', 'dark');
      await capture(c1, 'record-desktop-dark');
      await setVp(c1, 390, 844, true);

      // Pause -> Resume -> Cancel releases ALL MediaStream tracks.
      await clickTestId(c1, 'voice-recorder-pause');
      await waitUntil(
        () => evalJs<boolean>(c1, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'paused'`),
        'paused phase',
      );
      const pausedTimer = await evalJs<string>(c1, `document.querySelector('[data-testid="voice-recorder-timer"]').textContent`);
      await sleep(350);
      assert.equal(await evalJs<string>(c1, `document.querySelector('[data-testid="voice-recorder-timer"]').textContent`), pausedTimer);
      await clickTestId(c1, 'voice-recorder-pause');
      await waitUntil(
        () => evalJs<boolean>(c1, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'recording'`),
        'resumed phase',
      );
      await clickTestId(c1, 'voice-recorder-cancel');
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="voice-recorder-dialog"]')`), 'recorder closed');
      const afterCancel = await evalJs<{ allStopped: boolean; activeUrls: number; trackCount: number }>(
        c1,
        `({ allStopped: window.__niLog.tracks.every((t) => t.stopped), activeUrls: window.__niLog.activeUrls.size, trackCount: window.__niLog.tracks.length })`,
      );
      assert.equal(afterCancel.trackCount, 2);
      assert.equal(afterCancel.allStopped, true, 'all tracks stopped on Cancel');
      assert.equal(afterCancel.activeUrls, 0, 'zero leaked blob URLs on Cancel');

      // Capture clean baseline (before opening sheet) at 390x844 and 1440x900.
      await capture(c1, 'before-mobile-dark');

      // 2. Direct in-app command toggle + failed-send retry (keeps clip, stops mic) + Stop & Send.
      await evalJs(c1, `window.__impWorkbench.dispatcher.dispatch('workbench.record.start')`);
      await waitUntil(
        () => evalJs<boolean>(c1, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'recording'`),
        'command open recorder',
      );
      // Escape mid-recording stops tracks.
      await c1.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' });
      await c1.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape' });
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="voice-recorder-dialog"]')`), 'escape closed recorder');
      assert.equal(await evalJs<boolean>(c1, `window.__niLog.tracks.every((t) => t.stopped)`), true);

      // Reopen, fail first commit (keeps clip in ready + revokes on final send).
      await evalJs(c1, `window.__impWorkbench.dispatcher.dispatch('workbench.record.start')`);
      await waitUntil(
        () => evalJs<boolean>(c1, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'recording'`),
        'reopen recorder for send',
      );
      await sleep(80);
      failNextCommit = true;
      await clickTestId(c1, 'voice-recorder-send');
      await waitUntil(
        () => evalJs<boolean>(c1, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'ready'`),
        'ready phase after failed commit',
      );
      assert.equal(await evalJs<boolean>(c1, `window.__niLog.tracks.every((t) => t.stopped)`), true, 'mic released on stop');
      assert.equal(await evalJs<boolean>(c1, `window.__niLog.activeUrls.size >= 1`), true, 'preview blob URL tracked');
      await clickTestId(c1, 'voice-recorder-send');
      await waitUntil(() => Promise.resolve(commits.length >= 1), 'retry commit received');
      assert.equal(failedCommits.length, 1);
      assert.ok(failedCommits[0]!['client_op_id'], 'failed commit carried client_op_id');
      assert.equal(
        commits[0]!['client_op_id'],
        failedCommits[0]!['client_op_id'],
        'retry reuses the same client_op_id within a dialog',
      );
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="voice-recorder-dialog"]')`), 'sent recorder closed');
      assert.equal(await evalJs<number>(c1, `window.__niLog.activeUrls.size`), 0, 'preview blob URL revoked on close');
      assert.equal(commits.length, 1);
      assert.ok(JSON.stringify(commits[0]).includes('Voice recording ('));

      // 3. Mic permission denied -> actionable state card -> switch to Quick Capture.
      await evalJs(c1, `document.querySelectorAll('imp-toast').forEach((t) => t.remove()); window.__niLog.micCheck = 'denied'; window.__impWorkbench.dispatcher.dispatch('workbench.record.start');`);
      await waitUntil(
        () => evalJs<boolean>(c1, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'denied'`),
        'denied phase',
      );
      await capture(c1, 'record-denied-mobile-dark');
      await clickTestId(c1, 'voice-recorder-switch-text');
      await waitUntil(() => evalJs<boolean>(c1, `Boolean(document.querySelector('[data-testid="quick-capture-dialog"]'))`), 'switched to capture');
      await clickTestId(c1, 'share-intake-cancel');
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="quick-capture-dialog"]')`), 'capture closed');

      // 4. Warm-resume Share Intake with text + url + 2 multi-chunk staged items -> Chat.
      const shareId1 = '550e8400-e29b-41d4-a716-446655440001';
      await evalJs(c1, `(() => {
        const p = {
          type: 'share',
          id: ${JSON.stringify(shareId1)},
          title: 'Mobile Share Sheet & Quick Actions Spec',
          url: 'https://example.com/docs/mobile-native-intake',
          text: 'Shared design notes covering iOS App Group staging, Android WebViewAssetLoader, and PWA shortcuts.',
          items: [
            { mime: 'image/png', name: 'architecture-preview.png', size: ${pngBytes.length}, path: 'architecture-preview.png' },
            { mime: 'application/pdf', name: 'q4-release-checklist.pdf', size: ${pdfBytes.length}, path: 'q4-release-checklist.pdf' },
          ],
        };
        window.__impPendingNativeActions.push(p);
        window.__impDispatchNativeAction(p);
        window.dispatchEvent(new CustomEvent('imp:native-action', { detail: p }));
      })()`);
      await waitUntil(
        () => evalJs<boolean>(c1, `Boolean(document.querySelector('[data-testid="share-intake-item-0"] img')) && document.querySelector('[data-testid="share-intake-dialog"] .imp-dialog-surface')?.dataset.state === 'open'`),
        'share intake image preview loaded',
      );
      await sleep(260);
      const shareCheck = await evalJs<{
        count: number; pendingLen: number; overflow: boolean; imgW: number; imgH: number;
        pngChunks: number; targets: Array<[string, number, number]>;
      }>(c1, `(() => {
        const dlg = document.querySelector('[data-testid="share-intake-dialog"]');
        const surf = dlg.querySelector('.imp-dialog-surface');
        const img = dlg.querySelector('[data-testid="share-intake-item-0"] img');
        const ids = ['share-intake-cancel', 'share-intake-submit', 'share-intake-dest-chat', 'share-intake-dest-task', 'share-intake-dest-omnibox'];
        return {
          count: document.querySelectorAll('[data-testid="share-intake-dialog"]').length,
          pendingLen: window.__impPendingNativeActions.length,
          overflow: surf.scrollWidth > surf.clientWidth + 1 || surf.getBoundingClientRect().right > window.innerWidth + 1,
          imgW: img.width,
          imgH: img.height,
          pngChunks: window.__niLog.reads.filter((r) => r.path === 'architecture-preview.png').length,
          targets: ids.map((id) => { const r = document.querySelector('[data-testid="' + id + '"]').getBoundingClientRect(); return [id, Math.round(r.width), Math.round(r.height)]; }),
        };
      })()`);
      assert.equal(shareCheck.count, 1);
      assert.equal(shareCheck.pendingLen, 0);
      assert.equal(shareCheck.overflow, false);
      assert.equal(shareCheck.imgW, 36);
      assert.equal(shareCheck.imgH, 36);
      assert.ok(shareCheck.pngChunks >= 3, `expected >=3 PNG chunks, got ${shareCheck.pngChunks}`);
      for (const [id, w, h] of shareCheck.targets) {
        assert.ok(w >= 44 && h >= 44, `${id} touch target ${w}x${h} < 44x44`);
      }

      // Screenshots: Share Intake sheet 390x844 & 1440x900 Dark/Light.
      await capture(c1, 'share-mobile-dark');
      await setThemeScheme(c1, 'default', 'light');
      await capture(c1, 'share-mobile-light');
      await setVp(c1, 1440, 900, false);
      await capture(c1, 'share-desktop-light');
      await setThemeScheme(c1, 'terminal-one-dark', 'dark');
      await capture(c1, 'share-desktop-dark');
      await setVp(c1, 390, 844, true);

      // Type note & Send to Chat -> exact reassembled bytes + clearShare + blob URL revoked.
      await evalJs(c1, `(() => {
        const ta = document.querySelector('[data-testid="share-intake-note"] textarea');
        ta.value = 'Please review before Friday.';
        ta.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);
      const blobsBefore = uploadedBlobs.length;
      await clickTestId(c1, 'share-intake-submit');
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="share-intake-dialog"]')`), 'share 1 sent');
      const sentBlobs = uploadedBlobs.slice(blobsBefore);
      assert.equal(sentBlobs.length, 2);
      assert.deepEqual(sentBlobs[0]!.bytes, pngBytes, 'PNG bytes reassembled identically');
      assert.deepEqual(sentBlobs[1]!.bytes, pdfBytes, 'PDF bytes reassembled identically');
      const pdfChunks = await evalJs<number>(c1, `window.__niLog.reads.filter((r) => r.path === 'q4-release-checklist.pdf').length`);
      assert.ok(pdfChunks >= 3, `expected >=3 PDF chunks, got ${pdfChunks}`);
      // PNG preview blob was reused (not re-read on send).
      assert.equal(
        await evalJs<number>(c1, `window.__niLog.reads.filter((r) => r.path === 'architecture-preview.png').length`),
        shareCheck.pngChunks,
      );
      assert.deepEqual(await evalJs<string[]>(c1, `window.__niLog.cleared`), [shareId1]);
      assert.equal(await evalJs<number>(c1, `window.__niLog.activeUrls.size`), 0, 'share preview blob URL revoked');
      assert.ok(JSON.stringify(commits[commits.length - 1]).includes('Please review before Friday.'));

      // 5. Share -> Create Task (with oversized item warning) & Share -> Omnibox & Share -> Cancel.
      const shareId2 = '550e8400-e29b-41d4-a716-446655440002';
      await evalJs(c1, `window.__impDispatchNativeAction({
        type: 'share', id: ${JSON.stringify(shareId2)}, title: 'Triage mobile clip',
        text: 'Check oversized handling',
        items: [{ mime: 'video/mp4', name: 'raw-demo.mp4', size: ${10 * 1024 * 1024}, path: 'raw-demo.mp4' }],
      })`);
      await waitUntil(() => evalJs<boolean>(c1, `Boolean(document.querySelector('[data-testid="share-intake-dialog"]'))`), 'share 2 open');
      assert.equal(await evalJs<boolean>(c1, `!document.querySelector('[data-testid="share-intake-warn"]').hidden`), true);
      await clickTestId(c1, 'share-intake-dest-task');
      await clickTestId(c1, 'share-intake-submit');
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="share-intake-dialog"]')`), 'share 2 sent');
      const taskCommit = JSON.stringify(commits[commits.length - 1]);
      assert.ok(taskCommit.includes('"status:todo"') && taskCommit.includes('Triage mobile clip'));

      const shareId3 = '550e8400-e29b-41d4-a716-446655440003';
      await evalJs(c1, `window.__impDispatchNativeAction({
        type: 'share', id: ${JSON.stringify(shareId3)}, text: 'Draft in omnibox', items: [],
      })`);
      await waitUntil(() => evalJs<boolean>(c1, `Boolean(document.querySelector('[data-testid="share-intake-dialog"]'))`), 'share 3 open');
      await clickTestId(c1, 'share-intake-dest-omnibox');
      await clickTestId(c1, 'share-intake-submit');
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="share-intake-dialog"]')`), 'share 3 sent');
      await waitUntil(
        () => evalJs<boolean>(c1, `window.__impWorkbench.omnibox.getDraftValue().includes('Draft in omnibox')`),
        'omnibox draft populated',
      );
      await waitUntil(
        () => evalJs<boolean>(c1, `window.__impWorkbench.omnibox.element.contains(document.activeElement)`),
        'omnibox retains focus after share dialog closes',
      );

      const shareId4 = '550e8400-e29b-41d4-a716-446655440004';
      await evalJs(c1, `window.__impDispatchNativeAction({
        type: 'share', id: ${JSON.stringify(shareId4)}, title: 'Cancel me',
        items: [{ mime: 'image/png', name: 'architecture-preview.png', size: ${pngBytes.length}, path: 'architecture-preview.png' }],
      })`);
      await waitUntil(() => evalJs<boolean>(c1, `Boolean(document.querySelector('[data-testid="share-intake-item-0"] img'))`), 'share 4 preview');
      await clickTestId(c1, 'share-intake-cancel');
      await waitUntil(() => evalJs<boolean>(c1, `!document.querySelector('[data-testid="share-intake-dialog"]')`), 'share 4 closed');
      assert.deepEqual(await evalJs<string[]>(c1, `window.__niLog.cleared`), [shareId1, shareId2, shareId3, shareId4]);
      assert.equal(await evalJs<number>(c1, `window.__niLog.activeUrls.size`), 0);

      // 5b. Re-entrancy regression: switching sheets with a queued share never opens overlapping dialogs.
      const shareId5 = '550e8400-e29b-41d4-a716-446655440005';
      const shareId6 = '550e8400-e29b-41d4-a716-446655440006';
      const shareId7 = '550e8400-e29b-41d4-a716-446655440007';
      await evalJs(c1, `window.__impDispatchNativeAction({ type: 'share', id: ${JSON.stringify(shareId5)}, title: 'Queued S1', items: [] })`);
      await waitUntil(() => evalJs<boolean>(c1, `document.querySelector('[data-testid="share-intake-title"]')?.textContent === 'Queued S1'`), 'S1 open');
      await evalJs(c1, `window.__impDispatchNativeAction({ type: 'share', id: ${JSON.stringify(shareId6)}, title: 'Queued S2', items: [] })`);
      await evalJs(c1, `window.__impDispatchNativeAction({ type: 'shortcut', action: 'record' })`);
      await waitUntil(() => evalJs<boolean>(c1, `Boolean(document.querySelector('[data-testid="voice-recorder-dialog"]'))`), 'recorder replaced S1');
      await sleep(80);
      const openDlgs = (c: typeof c1) =>
        evalJs<string[]>(c, `Array.from(document.querySelectorAll('imp-dialog')).filter((d) => d.open).map((d) => d.dataset.testid || d.className || 'dialog')`);
      const allDlgs = await evalJs<string[]>(c1, `Array.from(document.querySelectorAll('imp-dialog')).map((d) => (d.dataset.testid || d.className || 'dialog') + ':' + Boolean(d.open))`);
      assert.deepEqual(await openDlgs(c1), ['voice-recorder-dialog'], `no overlapping share dialog behind recorder (all=${allDlgs.join(',')})`);
      assert.equal(await evalJs<boolean>(c1, `!document.querySelector('[data-testid="share-intake-dialog"]')`), true);
      await clickTestId(c1, 'voice-recorder-cancel');
      await waitUntil(() => evalJs<boolean>(c1, `document.querySelector('[data-testid="share-intake-title"]')?.textContent === 'Queued S2'`), 'S2 pumped after recorder closed');
      assert.deepEqual(await openDlgs(c1), ['share-intake-dialog']);
      await evalJs(c1, `window.__impDispatchNativeAction({ type: 'share', id: ${JSON.stringify(shareId7)}, title: 'Queued S3', items: [] })`);
      await evalJs(c1, `window.__impDispatchNativeAction({ type: 'shortcut', action: 'search' })`);
      await sleep(80);
      assert.deepEqual(await openDlgs(c1), [], 'search suppresses queued share modal');
      await waitUntil(
        () => evalJs<boolean>(c1, `[${JSON.stringify(shareId5)}, ${JSON.stringify(shareId6)}, ${JSON.stringify(shareId7)}].every((id) => window.__niLog.cleared.includes(id))`),
        'S1/S2/S3 cleared',
      );

      const health1 = await evalJs<{ csp: string[]; rej: string[] }>(c1, `({ csp: window.__niLog.cspViolations, rej: window.__niLog.rejections })`);
      assert.deepEqual(health1.csp, [], `unexpected CSP violations: ${health1.csp.join(', ')}`);
      assert.deepEqual(health1.rej, [], `unexpected unhandled rejections: ${health1.rej.join(', ')}`);
      c1.close();

      // 6. PWA Web Share Target post-SetQueryStr query params (no share=1), unsupported MediaRecorder, and /?action=search.
      const c2 = await openPage(
        buildHarnessInitScript({ files, chunkCap, disableMediaRecorder: true, directStoreOrigin: origin }),
        `${origin}/?share_title=PWA%20Link&share_text=Hello%20web&share_url=https%3A%2F%2Fexample.com%2Fpwa`,
        [1440, 900, false],
      );
      await waitUntil(() => evalJs<boolean>(c2, `Boolean(document.querySelector('[data-testid="share-intake-dialog"]'))`), 'PWA share open');
      assert.equal(await evalJs<string>(c2, `document.querySelector('[data-testid="share-intake-title"]')?.textContent ?? ''`), 'PWA Link');
      assert.equal(await evalJs<boolean>(c2, `!location.search.includes('share_') && !location.search.includes('PWA')`), true);
      await clickTestId(c2, 'share-intake-cancel');
      await waitUntil(() => evalJs<boolean>(c2, `!document.querySelector('[data-testid="share-intake-dialog"]')`), 'PWA share closed');
      assert.deepEqual(await evalJs<string[]>(c2, `window.__niLog.cleared`), [], 'web share never calls native clearShare');
      await capture(c2, 'before-desktop-dark');

      await evalJs(c2, `window.__impDispatchNativeAction({ type: 'shortcut', action: 'record' })`);
      await waitUntil(
        () => evalJs<boolean>(c2, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'unsupported'`),
        'unsupported phase',
      );
      await clickTestId(c2, 'voice-recorder-cancel');
      await evalJs(c2, `window.__impDispatchNativeAction({ type: 'shortcut', action: 'search' })`);
      await waitUntil(
        () => evalJs<boolean>(c2, `window.__impWorkbench.omnibox.getDraftValue().startsWith('?') || window.__impWorkbench.omnibox.element.value.startsWith('?')`),
        'search opened omnibox',
      );
      c2.close();

      // 7. Zone A staged bundle (unconnected): record -> local IDB, share -> local IDB + clearShare, search -> guidance.
      const zaShareId = '550e8400-e29b-41d4-a716-446655440009';
      const c3 = await openPage(
        buildHarnessInitScript({
          files,
          chunkCap,
          coldPending: [{ type: 'shortcut', action: 'record' }],
          micCheck: 'prompt',
          micRequest: null, // iOS shape (no requestMicrophonePermission)
        }),
        `${origin}/za/index.html`,
        [390, 844, true],
      );
      await waitUntil(
        () => evalJs<boolean>(c3, `document.querySelector('[data-testid="voice-recorder-dialog"]')?.dataset.phase === 'recording'`),
        'Zone A cold-start recorder open',
      );
      assert.equal(await evalJs<boolean>(c3, `Boolean(document.querySelector('[data-testid="voice-recorder-notice"]'))`), true);
      assert.equal(await evalJs<boolean>(c3, `!document.querySelector('[data-testid="zone-a-staged-bar"]')`), true, 'no staged bar when empty');
      await sleep(120);
      await capture(c3, 'zone-a-record-mobile-dark');
      await clickTestId(c3, 'voice-recorder-send');
      await waitUntil(
        () => evalJs<boolean>(c3, `document.getElementById('imp-root')?.dataset.stagedCaptures === '1'`),
        'Zone A recording staged',
      );
      assert.equal(await evalJs<boolean>(c3, `window.__niLog.tracks.every((t) => t.stopped)`), true);

      await evalJs(c3, `window.__impDispatchNativeAction({
        type: 'share', id: ${JSON.stringify(zaShareId)}, title: 'Offline article',
        url: 'https://example.com/offline',
        items: [
          { mime: 'image/png', name: 'architecture-preview.png', size: ${pngBytes.length}, path: 'architecture-preview.png' },
          { mime: 'application/pdf', name: 'q4-release-checklist.pdf', size: ${pdfBytes.length}, path: 'q4-release-checklist.pdf' },
        ],
      })`);
      await waitUntil(() => evalJs<boolean>(c3, `Boolean(document.querySelector('[data-testid="share-intake-dialog"]'))`), 'Zone A share open');
      await clickTestId(c3, 'share-intake-submit');
      await waitUntil(
        () => evalJs<boolean>(c3, `document.getElementById('imp-root')?.dataset.stagedCaptures === '2'`),
        'Zone A share staged',
      );
      await waitUntil(() => evalJs<boolean>(c3, `window.__niLog.cleared.includes(${JSON.stringify(zaShareId)})`), 'Zone A clearShare called');
      await waitUntil(() => evalJs<boolean>(c3, `!document.querySelector('[data-testid="share-intake-dialog"]')`), 'Zone A share closed');

      // Persistent Saved captures (2) bar remains reachable after toasts dismiss and survives topbar re-renders.
      await evalJs(c3, `document.querySelectorAll('imp-toast').forEach((t) => t.remove())`);
      await waitUntil(() => evalJs<boolean>(c3, `Boolean(document.querySelector('[data-testid="zone-a-staged-trigger"]'))`), 'Zone A staged bar visible');
      const barMetrics = await evalJs<{ text: string; w: number; h: number; overflow: boolean }>(c3, `(() => {
        const bar = document.querySelector('[data-testid="zone-a-staged-bar"]');
        const btn = document.querySelector('[data-testid="zone-a-staged-trigger"]');
        const r = btn.getBoundingClientRect();
        return { text: bar.textContent || '', w: r.width, h: r.height, overflow: document.documentElement.scrollWidth > window.innerWidth };
      })()`);
      assert.ok(barMetrics.text.includes('Saved captures (2)'), `unexpected bar text: ${barMetrics.text}`);
      assert.ok(barMetrics.w >= 44 && barMetrics.h >= 44, `staged trigger < 44px: ${barMetrics.w}x${barMetrics.h}`);
      assert.equal(barMetrics.overflow, false, 'Zone A staged bar must not overflow horizontally');
      // Simulate mountZoneA topbarSlot.replaceChildren(frame.topbar).
      await evalJs(c3, `(() => {
        const slot = document.querySelector('.imp-za-topbar-slot');
        const tb = slot.querySelector('.imp-za-topbar');
        slot.replaceChildren(tb);
      })()`);
      await waitUntil(
        () => evalJs<boolean>(c3, `Boolean(document.querySelector('.imp-za-topbar-slot [data-testid="zone-a-staged-bar"]'))`),
        'staged bar survives topbarSlot.replaceChildren',
      );
      await sleep(80);
      await capture(c3, 'zone-a-staged-mobile-dark');

      // Open staged captures dialog via persistent trigger; verify multi-file Export 1/2 + independent Copy + Remove.
      await clickTestId(c3, 'zone-a-staged-trigger');
      await waitUntil(() => evalJs<boolean>(c3, `Boolean(document.querySelector('[data-testid="zone-a-staged-dialog"]'))`), 'staged dialog open');
      const shareRowBtns = await evalJs<string[]>(c3, `(() => {
        const rows = Array.from(document.querySelectorAll('[data-testid="zone-a-staged-dialog"] [data-capture-id]'));
        const row = rows.find((r) => (r.textContent || '').includes('Offline article'));
        return row ? Array.from(row.querySelectorAll('imp-button')).map((b) => (b.textContent || '').trim()) : [];
      })()`);
      assert.deepEqual(shareRowBtns, ['Export 1', 'Export 2', 'Copy', 'Remove']);
      for (const expected of ['1', '0']) {
        const remId = await evalJs<string>(c3, `document.querySelector('[data-testid^="za-staged-remove-"]')?.dataset.testid ?? ''`);
        assert.ok(remId, 'expected remove button');
        await clickTestId(c3, remId);
        await waitUntil(
          () => evalJs<boolean>(c3, `document.getElementById('imp-root')?.dataset.stagedCaptures === ${JSON.stringify(expected)}`),
          `staged count -> ${expected}`,
        );
      }
      await clickTestId(c3, 'zone-a-staged-close');
      await waitUntil(() => evalJs<boolean>(c3, `!document.querySelector('[data-testid="zone-a-staged-dialog"]')`), 'staged dialog closed');
      assert.equal(await evalJs<boolean>(c3, `!document.querySelector('[data-testid="zone-a-staged-bar"]')`), true, 'staged bar removed at 0');

      // Zone A re-entrancy: S1 open + S2 queued -> search opens alone -> closing search pumps S2.
      const zaQ1 = '550e8400-e29b-41d4-a716-446655440010';
      const zaQ2 = '550e8400-e29b-41d4-a716-446655440011';
      await evalJs(c3, `window.__impDispatchNativeAction({ type: 'share', id: ${JSON.stringify(zaQ1)}, title: 'ZA Q1', items: [] })`);
      await waitUntil(() => evalJs<boolean>(c3, `document.querySelector('[data-testid="share-intake-title"]')?.textContent === 'ZA Q1'`), 'ZA Q1 open');
      await evalJs(c3, `window.__impDispatchNativeAction({ type: 'share', id: ${JSON.stringify(zaQ2)}, title: 'ZA Q2', items: [] })`);
      await evalJs(c3, `window.__impDispatchNativeAction({ type: 'shortcut', action: 'search' })`);
      await waitUntil(() => evalJs<boolean>(c3, `Boolean(document.querySelector('[data-testid="zone-a-search-dialog"]'))`), 'Zone A search guidance');
      await sleep(80);
      assert.deepEqual(await openDlgs(c3), ['zone-a-search-dialog'], 'Zone A search has no overlapping share dialog');
      await clickTestId(c3, 'zone-a-search-close');
      await waitUntil(() => evalJs<boolean>(c3, `document.querySelector('[data-testid="share-intake-title"]')?.textContent === 'ZA Q2'`), 'ZA Q2 pumped after search');
      await clickTestId(c3, 'share-intake-cancel');
      await waitUntil(
        () => evalJs<boolean>(c3, `[${JSON.stringify(zaQ1)}, ${JSON.stringify(zaQ2)}].every((id) => window.__niLog.cleared.includes(id))`),
        'ZA Q1/Q2 cleared',
      );
      const health3 = await evalJs<{ csp: string[]; rej: string[] }>(c3, `({ csp: window.__niLog.cspViolations, rej: window.__niLog.rejections })`);
      assert.deepEqual(health3.csp, [], `Zone A CSP violations: ${health3.csp.join(', ')}`);
      assert.deepEqual(health3.rej, [], `Zone A unhandled rejections: ${health3.rej.join(', ')}`);
      c3.close();
    } finally {
      if (chrome.exitCode === null) {
        const exited = new Promise<void>((r) => chrome.once('exit', () => r()));
        chrome.kill('SIGKILL');
        await Promise.race([exited, sleep(2000)]);
      }
      for (const s of sseClients) { try { s.end(); } catch { /* ignore */ } }
      await new Promise<void>((r) => srv.close(() => r()));
      try { rmSync(tmpDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch { /* ignore */ }
    }
  });
});
