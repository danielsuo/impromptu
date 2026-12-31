// Fail-closed headless Chrome CDP verification for the Workbench Omnibox attachment paperclip,
// declarative plugin attachment-source picker, `speech2text` mic ordering invariant, multi-source
// & live plugin-lifecycle updates, local upload, inline error feedback, draft chip persistence on
// failed send / clearing on success, and mobile/foldable coarse-pointer viewports (375x812, 851x785).

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import {type AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';
import {deflateSync} from 'node:zlib';

import {findChromeBin, resolveTmpParent} from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  auditOverlayRoundtrip,
  captureResidue,
  diffResidue,
  formatRoundtripReport,
} from '../../../../clients/web/tests/interaction_roundtrip.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SKIP_REASON = !CHROME && !REQUIRE_CDP
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : false;

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(method, fn) {
      const list = listeners.get(method) ?? [];
      list.push(fn);
      listeners.set(method, list);
    },
    close() {
      ws.close();
    },
  };
}

interface SourceDescriptor {
  key: string;
  plugin: string;
  id: string;
  label: string;
  description: string;
  icon: string;
  group?: string;
  browse: boolean;
  upload: boolean;
  maxBytes: number;
  order: number;
}

const FS_SOURCE: SourceDescriptor = {
  key: 'fs:files',
  plugin: 'fs',
  id: 'files',
  label: 'Files',
  description: 'Browse workspace files or upload from your device.',
  icon: 'file',
  group: 'fs',
  browse: true,
  upload: true,
  maxBytes: 2 * 1024 * 1024,
  order: 10,
};

const NOTES_SOURCE: SourceDescriptor = {
  key: 'notes:snippets',
  plugin: 'notes',
  id: 'snippets',
  label: 'Snippets',
  description: 'Attach saved code snippets.',
  icon: 'code',
  browse: true,
  upload: false,
  maxBytes: 64 * 1024,
  order: 20,
};

const LONG_FILENAME = 'very_long_architecture_design_specification_document_for_foldable_viewport_overflow_check.md';

function sha256Hex(buf: Buffer): string {
  return createHash('sha256').update(buf).digest('hex');
}

function crc32(buf: Buffer): number {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i]!;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Buffer): Buffer {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const t = Buffer.from(type, 'ascii');
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([t, data])), 0);
  return Buffer.concat([len, t, data, crc]);
}

function makeSolidPng(r: number, g: number, b: number, size = 16): Buffer {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  const rows: Buffer[] = [];
  for (let y = 0; y < size; y++) {
    const row = Buffer.alloc(1 + size * 3);
    for (let x = 0; x < size; x++) {
      const shade = ((x + y) / (2 * size)) * 40;
      row[1 + x * 3] = Math.min(255, Math.round(r + shade));
      row[2 + x * 3] = Math.min(255, Math.round(g + shade));
      row[3 + x * 3] = Math.min(255, Math.round(b + shade));
    }
    rows.push(row);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', deflateSync(Buffer.concat(rows))),
    pngChunk('IEND', Buffer.alloc(0)),
  ]);
}

interface StoredMockBlob {
  id: string;
  filename: string;
  mime: string;
  data: Buffer;
  createdMs: number;
  width?: number;
  height?: number;
  thumb320?: Buffer;
  thumbMime?: string;
}

interface BlobReqLog {
  method: string;
  id: string;
  w: string | null;
  storeId: string | null;
  status: number;
  bytes: number;
  ifNoneMatch: string | null;
}

function makePaddedPng(r: number, g: number, b: number, size: number, padBytes: number): Buffer {
  const base = makeSolidPng(r, g, b, size);
  const iendOffset = base.length - 12;
  const pad = Buffer.alloc(padBytes + 4, 0x41);
  pad.write('pad\0', 0, 'ascii');
  return Buffer.concat([base.subarray(0, iendOffset), pngChunk('tEXt', pad), base.subarray(iendOffset)]);
}

function readBody(req: IncomingMessage): Promise<Buffer> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks)));
    req.on('error', rej);
  });
}

function sendJson(res: ServerResponse, status: number, payload: unknown): void {
  const buf = Buffer.from(JSON.stringify(payload));
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': String(buf.length),
    'cache-control': 'no-store',
  });
  res.end(buf);
}

function buildShellHtml(initialSources: readonly SourceDescriptor[]): string {
  const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
    .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
    .join('\n');
  const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
    .filter((f) => f.endsWith('.css'))
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
    .join('\n');
  const inlineManifest = JSON.stringify({
    enabled: [],
    disabled: [],
    attachmentSources: initialSources,
  }).replace(/</g, '\\u003c');

  return `<!doctype html>
<html lang="en" data-theme="default" data-mode="dark" data-motion="reduce">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
  <title>Workbench Attachments CDP</title>
  <link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
  <link rel="stylesheet" href="/repo/clients/web/dist/boot.css">
${compCss}
${wbCss}
  <link rel="stylesheet" href="/repo/packages/speech2text/ui/speech2text.css">
  <script type="importmap">
  {
    "imports": {
      "@imp/theme": "/assets/ui/theme/index.js",
      "@imp/core/": "/assets/ui/core/",
      "@imp/components/": "/assets/ui/components/"
    }
  }
  </script>
  <script type="application/json" id="imp-mvp-plugins">${inlineManifest}</script>
</head>
<body>
  <div id="app"></div>
  <script type="module">
    import * as wbIndex from '/repo/packages/workbench/ui/dist/index.js';
    import * as wbOmnibox from '/repo/packages/workbench/ui/dist/omnibox.js';
    import { mountSpeech2Text } from '/repo/packages/speech2text/ui/dist/index.js';
    const wbMod = { ...wbIndex, ...wbOmnibox };
    const { mountWorkbench, createMemoryUrlDriver } = wbMod;

    const connParam = new URLSearchParams(location.search).get('conn');
    if (connParam === 'saveData' || connParam === '2g' || connParam === 'slow-2g' || connParam === '4g') {
      const fakeConn = connParam === 'saveData'
        ? { saveData: true, effectiveType: '4g' }
        : { saveData: false, effectiveType: connParam };
      Object.defineProperty(navigator, 'connection', { configurable: true, get: () => fakeConn });
    }
    window.__setFakeConnection = (conn) => {
      Object.defineProperty(navigator, 'connection', { configurable: true, get: () => conn });
    };
    window.__sentAttachments = [];
    // Track object URLs to assert bounded warm LRU and zero leaked blob: previews on wipe/dispose.
    const liveObjectUrls = new Set();
    let createdObjectUrls = 0;
    const origCreate = URL.createObjectURL.bind(URL);
    const origRevoke = URL.revokeObjectURL.bind(URL);
    URL.createObjectURL = (obj) => {
      const u = origCreate(obj);
      liveObjectUrls.add(u);
      createdObjectUrls += 1;
      return u;
    };
    URL.revokeObjectURL = (u) => {
      liveObjectUrls.delete(u);
      return origRevoke(u);
    };
    window.__objUrls = () => ({ live: liveObjectUrls.size, created: createdObjectUrls });

    // Track client-side in-flight POST /api/blobs calls (immune to TCP FIN vs new-SYN ordering on abort).
    let activeBlobFetches = 0;
    let peakBlobFetches = 0;
    const origFetch = window.fetch.bind(window);
    window.fetch = (input, init) => {
      const urlStr = typeof input === 'string' ? input : (input instanceof URL ? input.href : input.url);
      const method = (init?.method ?? (input instanceof Request ? input.method : 'GET')).toUpperCase();
      if (method === 'POST' && new URL(urlStr, location.href).pathname === '/api/blobs') {
        activeBlobFetches += 1;
        peakBlobFetches = Math.max(peakBlobFetches, activeBlobFetches);
        return origFetch(input, init).finally(() => {
          activeBlobFetches = Math.max(0, activeBlobFetches - 1);
        });
      }
      return origFetch(input, init);
    };
    window.__blobFetches = () => ({ active: activeBlobFetches, peak: peakBlobFetches });
    window.__resetBlobFetchPeak = () => { peakBlobFetches = activeBlobFetches; };

    // Provide a stub SpeechRecognition constructor so the real speech2text plugin renders its mic button.
    class FakeSpeechRecognition {
      start() {}
      stop() {}
      abort() {}
    }
    window.webkitSpeechRecognition = FakeSpeechRecognition;

    const root = document.getElementById('app');
    const wb = mountWorkbench(root, {
      url: createMemoryUrlDriver('/?view=quota'),
      connectEvents: true,
      loadPlugins: true,
      initialPages: [
        {
          id: 'chat',
          plugin: 'swarm',
          title: 'Chat',
          icon: 'message-circle',
          nav: 'primary',
          navOrder: 20,
          defaultPriority: 10,
          layout: 'split',
          widget: 'swarm.feed',
          detailWidget: 'swarm.thread',
          detailParam: 'thread',
          params: ['channel', 'thread', 'q', 'filter'],
          scopeParam: 'channel',
          filterParams: ['q', 'filter'],
          unwindParams: ['thread'],
          slash: 'chat',
        },
        {
          id: 'agents',
          plugin: 'swarm',
          title: 'Agents',
          icon: 'cat',
          nav: 'primary',
          navOrder: 40,
          defaultPriority: 40,
          widget: 'swarm.agents',
          params: ['agent', 'human', 'focus', 'status', 'q'],
          slash: 'agents',
        },
        {
          id: 'quota',
          plugin: 'models',
          title: 'Quota',
          icon: 'gauge',
          nav: 'primary',
          navOrder: 50,
          defaultPriority: 50,
          widget: 'models.quota',
          params: ['tab', 'window', 'focus', 'q'],
          slash: 'quota',
        },
      ],
      initialPlugins: [
        {
          plugin: 'swarm',
          composer: {
            commandId: 'swarm.message.send',
            targetPageId: 'chat',
            detailParam: 'thread',
            supportsAttachments: true,
          },
          commands: [
            {
              id: 'swarm.message.send',
              title: 'Send message',
              description: 'Send a message via durable outbox.',
              category: 'Chat',
              door: 'two-way',
              capabilities: [],
              expose: { omnibox: false },
              run: async (args) => {
                const body = typeof args['body'] === 'string' ? args['body'] : '';
                const mentions = Array.isArray(args['mentions']) ? args['mentions'] : [];
                const attachments = Array.isArray(args['attachments']) ? args['attachments'] : [];
                const replyTo = typeof args['replyTo'] === 'string' ? args['replyTo'].trim() : '';
                const target = replyTo
                  ? Object.freeze({ kind: 'thread', threadId: replyTo, shortId: wbMod.formatThreadShortId(replyTo) })
                  : Object.freeze({ kind: 'omni' });
                if (!body.trim() && attachments.length === 0) return null;
                window.__sentAttachments.push(attachments.map((a) => ({ ...a })));
                return wbMod.enqueueReplySend(wb.state, { target, body, mentions, attachments });
              },
            },
          ],
        },
      ],
    });
    const s2t = mountSpeech2Text(wb);
    window.__wb = wb;
    window.__wbMod = wbMod;
    window.__s2t = s2t;
    window.__ready = true;
  </script>
</body>
</html>`;
}

describe('packages/workbench/ui — omnibox attachment paperclip & source picker (CDP)', { skip: SKIP_REASON }, () => {
  let server: Server;
  let baseUrl = '';
  let chrome: ChildProcess;
  let cdp: CdpSession;
  let cdpHttpOrigin = '';
  let tmpDir = '';
  let activeSources: SourceDescriptor[] = [];
  let disabledPlugins: string[] = [];
  let failNextReply = false;
  let blobSeq = 0;
  let sseSeq = 0;
  let holdBlobUploads = false;
  let holdRecents = false;
  let activeBlobUploads = 0;
  let peakBlobUploads = 0;
  let remoteAttachmentCalls = 0;
  let recentRequests = 0;
  let recent200s = 0;
  let recent304s = 0;
  let failNextRecentStatus = 0;
  let activeStoreUid = 'cdp-store-1';
  let holdVideoGets = false;
  let activeVideoGets = 0;
  let peakVideoGets = 0;
  const heldVideoGets: Array<() => void> = [];
  const blobRequests: BlobReqLog[] = [];
  const failBlobOnce = new Set<string>();
  const abortedBlobUploads: string[] = [];
  const uploadedBlobNames: string[] = [];
  const heldUploads: Array<{ filename: string; release: () => void }> = [];
  const heldRecents: Array<() => void> = [];
  const mockBlobs = new Map<string, StoredMockBlob>();
  let mockRecentIds: string[] = [];
  let extraRecentPayloads: Array<Record<string, unknown>> = [];
  const replies: Array<Record<string, unknown>> = [];
  const sseClients = new Set<ServerResponse>();
  const pageErrors: string[] = [];

  const seedBlob = (
    filename: string,
    mime: string,
    data: Buffer,
    createdMs: number,
    extra?: Pick<StoredMockBlob, 'width' | 'height' | 'thumb320' | 'thumbMime'>,
  ): StoredMockBlob => {
    const id = sha256Hex(data);
    const rec: StoredMockBlob = { id, filename, mime, data, createdMs, ...extra };
    mockBlobs.set(id, rec);
    if (!mockRecentIds.includes(id)) mockRecentIds.push(id);
    return rec;
  };

  const emitStoreEvent = async (kind: string, payload: Record<string, unknown>): Promise<void> => {
    const deadline = Date.now() + 5000;
    while (sseClients.size === 0 && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.ok(sseClients.size > 0, 'expected active /api/events SSE client');
    const seq = ++sseSeq;
    const frame = `id: ${seq}\nevent: store_event\ndata: ${JSON.stringify({
      seq,
      kind,
      actor: 'user',
      target: 'ui',
      payload,
      created_at: Date.now(),
    })}\n\n`;
    for (const client of sseClients) client.write(frame);
  };

  async function evalJs(expression: string): Promise<unknown> {
    const r = await cdp.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (r['exceptionDetails']) {
      throw new Error(`Runtime.evaluate failed: ${JSON.stringify(r['exceptionDetails'])}`);
    }
    const res = r['result'] as { value?: unknown } | undefined;
    return res?.value;
  }

  async function waitFor(expr: string, label: string, timeoutMs = 8000): Promise<void> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if ((await evalJs(`Boolean(${expr})`)) as boolean) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    const diag = (await evalJs(
      `JSON.stringify({ errors: ${JSON.stringify(pageErrors)}, html: document.body.innerHTML.slice(0, 600) })`,
    ).catch(() => '')) as string;
    throw new Error(`Timed out waiting for ${label}. ${diag}`);
  }

  async function setViewport(width: number, height: number, dpr: number, mobile: boolean): Promise<void> {
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width,
      height,
      deviceScaleFactor: dpr,
      mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
  }

  async function pressKey(key: string): Promise<void> {
    const vkMap: Record<string, number> = {
      ArrowLeft: 37,
      ArrowUp: 38,
      ArrowRight: 39,
      ArrowDown: 40,
      Home: 36,
      End: 35,
      Enter: 13,
      Escape: 27,
    };
    const windowsVirtualKeyCode = vkMap[key] ?? 0;
    const text = key === 'Enter' ? '\r' : undefined;
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyDown',
      key,
      code: key,
      windowsVirtualKeyCode,
      nativeVirtualKeyCode: windowsVirtualKeyCode,
      ...(text ? { text } : {}),
    });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key,
      code: key,
      windowsVirtualKeyCode,
      nativeVirtualKeyCode: windowsVirtualKeyCode,
    });
  }

  async function maybeShot(name: string): Promise<void> {
    const dir = process.env['IMP_SHOT_DIR'];
    if (!dir) return;
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(dir, name), Buffer.from(String(shot['data']), 'base64'));
  }

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-wb-attach-cdp-'));

    server = createServer(async (req, res) => {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = url.pathname;

      if (p === '/') {
        const html = Buffer.from(buildShellHtml(activeSources));
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(html.length) });
        res.end(html);
        return;
      }
      if (p.startsWith('/assets/ui/')) {
        const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
        const slash = rel.lastIndexOf('/');
        const abs = slash > 0
          ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1))
          : '';
        if (!abs || !abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          pageErrors.push(`404 ${p}`);
          res.writeHead(404);
          res.end('not found');
          return;
        }
        const data = readFileSync(abs);
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(data);
        return;
      }
      if (p.startsWith('/repo/')) {
        const rel = decodeURIComponent(p.slice('/repo/'.length));
        const abs = resolve(REPO_ROOT, rel);
        if (!abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          pageErrors.push(`404 ${p}`);
          res.writeHead(404);
          res.end('not found');
          return;
        }
        const data = readFileSync(abs);
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(data);
        return;
      }
      if (p === '/api/events') {
        res.writeHead(200, {
          'content-type': 'text/event-stream',
          'cache-control': 'no-cache',
          connection: 'keep-alive',
        });
        res.write(`event: hello\ndata: ${JSON.stringify({
          store_uid: activeStoreUid,
          schema_version: 1,
          head_seq: sseSeq,
          events_floor_seq: 0,
        })}\n\n`);
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }
      if (p === '/api/settings') {
        sendJson(res, 200, {
          file: { path: 'config.toml', exists: true, mtimeMs: 0, overrideCount: 0 },
          sections: [],
          pendingRestartKeys: [],
          allowRestart: false,
        });
        return;
      }
      if (p === '/api/mvp/plugins') {
        sendJson(res, 200, {
          enabled: [],
          disabled: disabledPlugins,
          attachmentSources: activeSources,
        });
        return;
      }
      if (p === '/api/attachments/recent' && req.method === 'GET') {
        recentRequests += 1;
        remoteAttachmentCalls += 1;
        if (holdRecents) {
          await new Promise<void>((resolve) => heldRecents.push(resolve));
        }
        if (failNextRecentStatus !== 0) {
          const st = failNextRecentStatus;
          failNextRecentStatus = 0;
          sendJson(res, st, { ok: false, error: `Simulated ${st}` });
          return;
        }
        const limit = Math.max(1, Math.min(40, Number(url.searchParams.get('limit') ?? 16) || 16));
        const storeId = url.searchParams.get('store_id') ?? url.searchParams.get('store') ?? 'default';
        const items = mockRecentIds
          .map((id) => mockBlobs.get(id))
          .filter((b): b is StoredMockBlob => Boolean(b))
          .sort((a, b) => b.createdMs - a.createdMs || a.id.localeCompare(b.id))
          .slice(0, limit)
          .map((b) => {
            const isImg = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(b.mime);
            return {
              id: b.id,
              blobId: b.id,
              url: `/api/blobs/${b.id}`,
              ...(isImg && b.width && b.height ? {
                ...(b.width > 320 ? { thumb_url: `/api/blobs/${b.id}?w=320` } : {}),
                width: b.width,
                height: b.height,
              } : {}),
              filename: b.filename,
              mime_type: b.mime,
              size_bytes: b.data.length,
              created_ms: b.createdMs,
              is_image: isImg,
              is_video: ['video/mp4', 'video/webm', 'video/quicktime', 'video/ogg'].includes(b.mime),
            };
          });
        const body = Buffer.from(JSON.stringify({ ok: true, store_id: storeId, items: [...extraRecentPayloads, ...items] }));
        const viewer = `${String(req.headers['cookie'] ?? '')}|${String(req.headers['authorization'] ?? '')}`;
        const etag = `W/"recents:${sha256Hex(Buffer.from(`${activeStoreUid}|${storeId}|${viewer}|${body.toString('utf8')}`)).slice(0, 16)}"`;
        const inm = String(req.headers['if-none-match'] ?? '').trim();
        const baseHdrs = {
          'cache-control': 'private, no-cache',
          vary: 'Accept-Encoding, Cookie, Authorization',
          etag,
        };
        if (inm && inm.split(',').some((t) => t.trim().replace(/^W\//, '') === etag.replace(/^W\//, ''))) {
          recent304s += 1;
          res.writeHead(304, baseHdrs);
          res.end();
          return;
        }
        recent200s += 1;
        res.writeHead(200, {
          ...baseHdrs,
          'content-type': 'application/json; charset=utf-8',
          'content-length': String(body.length),
        });
        res.end(body);
        return;
      }
      if (p === '/api/blobs' && req.method === 'POST') {
        remoteAttachmentCalls += 1;
        const filename = url.searchParams.get('filename') ?? 'attachment';
        const mime = String(req.headers['content-type'] ?? 'application/octet-stream').split(';')[0]!.trim().toLowerCase();
        const raw = await readBody(req);
        activeBlobUploads += 1;
        peakBlobUploads = Math.max(peakBlobUploads, activeBlobUploads);
        let closedEarly = false;
        let done = false;
        const finishCount = (): void => {
          if (done) return;
          done = true;
          activeBlobUploads = Math.max(0, activeBlobUploads - 1);
        };
        res.on('close', () => {
          if (!res.writableEnded) {
            closedEarly = true;
            abortedBlobUploads.push(filename);
            finishCount();
          }
        });
        if (holdBlobUploads) {
          await new Promise<void>((resolve) => {
            heldUploads.push({ filename, release: resolve });
            res.once('close', resolve);
          });
        }
        finishCount();
        if (closedEarly || res.destroyed) return;
        if (failBlobOnce.delete(filename)) {
          sendJson(res, 422, { ok: false, error: `Simulated upload rejection for ${filename}` });
          return;
        }
        if (raw.length > 8 * 1024 * 1024) {
          sendJson(res, 413, { ok: false, error: 'attachment exceeds 8 MiB limit' });
          return;
        }
        const rec = seedBlob(filename, mime, raw, Date.now());
        uploadedBlobNames.push(filename);
        sendJson(res, 201, {
          ok: true,
          store_id: 'default',
          id: rec.id,
          url: `/api/blobs/${rec.id}`,
          filename: rec.filename,
          mime_type: rec.mime,
          size_bytes: rec.data.length,
          created_ms: rec.createdMs,
          is_image: ['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(rec.mime),
          is_video: ['video/mp4', 'video/webm', 'video/quicktime', 'video/ogg'].includes(rec.mime),
        });
        return;
      }
      if (p.startsWith('/api/blobs/') && (req.method === 'GET' || req.method === 'HEAD')) {
        remoteAttachmentCalls += 1;
        const id = p.slice('/api/blobs/'.length);
        const w = url.searchParams.get('w');
        const storeId = url.searchParams.get('store_id') ?? url.searchParams.get('store');
        const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
        const rec = mockBlobs.get(id);
        if (!rec) {
          blobRequests.push({ method: req.method, id, w, storeId, status: 404, bytes: 0, ifNoneMatch: inm });
          if (req.method === 'HEAD') {
            res.writeHead(404, { 'cache-control': 'no-store' });
            res.end();
          } else {
            sendJson(res, 404, { error: `blob '${id}' not found` });
          }
          return;
        }
        const isVid = rec.mime.startsWith('video/');
        if (isVid && req.method === 'GET') {
          activeVideoGets += 1;
          peakVideoGets = Math.max(peakVideoGets, activeVideoGets);
          if (holdVideoGets) {
            await new Promise<void>((resolve) => {
              heldVideoGets.push(resolve);
              res.once('close', resolve);
            });
          }
          activeVideoGets = Math.max(0, activeVideoGets - 1);
          if (res.destroyed) return;
        }
        const safeImg = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(rec.mime);
        const useThumb = safeImg && w === '320' && rec.thumb320 !== undefined;
        const payload = useThumb ? rec.thumb320! : rec.data;
        const payloadMime = useThumb ? (rec.thumbMime ?? rec.mime) : rec.mime;
        const etag = `"${sha256Hex(payload)}"`;
        const notMod = Boolean(inm && inm.split(',').some((t) => t.trim().replace(/^W\//, '') === etag));
        const headers: Record<string, string> = {
          'x-content-type-options': 'nosniff',
          'cache-control': 'private, max-age=31536000, immutable',
          etag,
          ...(notMod ? {} : {
            'content-length': String(payload.length),
            'content-type': safeImg ? payloadMime : 'application/octet-stream',
          }),
          ...(safeImg ? {} : {
            'content-disposition': 'attachment; filename="download"',
            'content-security-policy': 'sandbox',
          }),
        };
        const status = notMod ? 304 : 200;
        const sentBytes = req.method === 'HEAD' || notMod ? 0 : payload.length;
        blobRequests.push({ method: req.method, id, w, storeId, status, bytes: sentBytes, ifNoneMatch: inm });
        res.writeHead(status, headers);
        res.end(req.method === 'HEAD' || notMod ? undefined : payload);
        return;
      }
      if (p === '/api/attachments/sources') {
        sendJson(res, 200, { ok: true, sources: activeSources });
        return;
      }
      if (p === '/api/attachments/sources/fs/files/items' && req.method === 'GET') {
        remoteAttachmentCalls += 1;
        if (!activeSources.some((s) => s.key === 'fs:files')) {
          sendJson(res, 404, { ok: false, code: 'not_found', reason: 'source_unavailable', error: 'Disabled' });
          return;
        }
        const dir = url.searchParams.get('path') ?? '';
        const q = (url.searchParams.get('q') ?? '').trim().toLowerCase();
        const rootItems = [
          { id: 'src', label: 'src', kind: 'dir' },
          { id: 'README.md', label: 'README.md', kind: 'file', size_bytes: 128, mime_type: 'text/markdown' },
          { id: LONG_FILENAME, label: LONG_FILENAME, kind: 'file', size_bytes: 4096, mime_type: 'text/markdown' },
          { id: 'blob.bin', label: 'blob.bin', kind: 'file', size_bytes: 64, mime_type: 'application/octet-stream' },
        ];
        const srcItems = [
          { id: 'src/main.rs', label: 'main.rs', subtitle: 'src/main.rs', kind: 'file', size_bytes: 256, mime_type: 'text/x-rust' },
        ];
        if (q) {
          const all = [...rootItems.filter((i) => i.kind === 'file'), ...srcItems];
          const items = all.filter((i) => i.id.toLowerCase().includes(q));
          sendJson(res, 200, { ok: true, source: 'fs:files', path: dir, items, truncated: false });
          return;
        }
        if (dir === 'src') {
          sendJson(res, 200, { ok: true, source: 'fs:files', path: 'src', parent_path: '', items: srcItems, truncated: false });
          return;
        }
        sendJson(res, 200, { ok: true, source: 'fs:files', path: '', items: rootItems, truncated: false });
        return;
      }
      if (p === '/api/attachments/sources/fs/files/attach' && req.method === 'POST') {
        const body = JSON.parse((await readBody(req)).toString('utf8')) as { item_id?: string };
        const id = body.item_id ?? '';
        if (id === 'blob.bin') {
          sendJson(res, 415, {
            ok: false,
            code: 'unsupported_media_type',
            reason: 'unsupported_binary',
            error: "Cannot attach 'blob.bin': binary files are not supported.",
          });
          return;
        }
        const blobId = `blob-${++blobSeq}`;
        const filename = id.split('/').pop() ?? id;
        sendJson(res, 201, {
          ok: true,
          id: blobId,
          blobId,
          url: `/api/blobs/${blobId}`,
          filename,
          mime_type: filename.endsWith('.rs') ? 'text/x-rust' : 'text/markdown',
          size_bytes: 128,
          is_image: false,
          source: 'fs:files',
          path: id,
        });
        return;
      }
      if (p === '/api/attachments/sources/fs/files/upload' && req.method === 'POST') {
        const filename = url.searchParams.get('filename') ?? '';
        const raw = await readBody(req);
        if (filename === '.env') {
          sendJson(res, 403, {
            ok: false,
            code: 'forbidden',
            reason: 'sensitive_file',
            error: "Cannot attach '.env': sensitive credential files are blocked.",
          });
          return;
        }
        const blobId = `blob-${++blobSeq}`;
        sendJson(res, 201, {
          ok: true,
          id: blobId,
          blobId,
          url: `/api/blobs/${blobId}`,
          filename,
          mime_type: 'text/plain',
          size_bytes: raw.length,
          is_image: false,
          source: 'fs:files',
        });
        return;
      }
      if (p === '/api/attachments/sources/notes/snippets/items' && req.method === 'GET') {
        sendJson(res, 200, {
          ok: true,
          source: 'notes:snippets',
          path: '',
          items: [{ id: 'hello', label: 'hello.rs', kind: 'file', size_bytes: 42, mime_type: 'text/x-rust' }],
          truncated: false,
        });
        return;
      }
      if (p === '/api/attachments/sources/notes/snippets/attach' && req.method === 'POST') {
        const blobId = `blob-${++blobSeq}`;
        sendJson(res, 201, {
          ok: true,
          id: blobId,
          blobId,
          url: `/api/blobs/${blobId}`,
          filename: 'hello.rs',
          mime_type: 'text/x-rust',
          size_bytes: 42,
          is_image: false,
          source: 'notes:snippets',
        });
        return;
      }
      if (p === '/api/reply' && req.method === 'POST') {
        const body = JSON.parse((await readBody(req)).toString('utf8')) as Record<string, unknown>;
        if (failNextReply) {
          failNextReply = false;
          sendJson(res, 422, { error: 'Simulated validation failure' });
          return;
        }
        replies.push(body);
        sendJson(res, 200, { ok: true, message: { id: `msg-${replies.length}` } });
        return;
      }
      if (p === '/sw.js') {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-store' });
        res.end('');
        return;
      }
      if (p === '/api/auth/status') {
        sendJson(res, 200, { authenticated: true });
        return;
      }
      sendJson(res, 200, { ok: true, items: [], agents: [], threads: [], messages: [] });
    });

    await new Promise<void>((res) => server.listen(0, '127.0.0.1', () => res()));
    const port = (server.address() as AddressInfo).port;
    baseUrl = `http://127.0.0.1:${port}`;

    const userDataDir = join(tmpDir, 'chrome-profile');
    chrome = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--remote-debugging-port=0',
        `--user-data-dir=${userDataDir}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome CDP startup timeout: ${buf}`)), 15_000);
      chrome.stderr?.on('data', (d: Buffer) => {
        buf += d.toString('utf8');
        const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
        if (m?.[1]) {
          clearTimeout(timer);
          res(m[1]);
        }
      });
      chrome.once('exit', (code) => {
        clearTimeout(timer);
        rej(new Error(`Chrome exited early (${code}): ${buf}`));
      });
    });

    const browserCdp = await openCdp(wsUrl);
    const { targetId } = (await browserCdp.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string };
    const origin = new URL(wsUrl).origin.replace('ws://', 'http://');
    cdpHttpOrigin = origin;
    const targets = (await (await fetch(`${origin}/json/list`)).json()) as Array<{ id: string; webSocketDebuggerUrl: string }>;
    const pageTarget = targets.find((t) => t.id === targetId);
    assert.ok(pageTarget?.webSocketDebuggerUrl, 'page target WS URL');
    browserCdp.close();

    cdp = await openCdp(pageTarget.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('DOM.enable');
    await cdp.send('Log.enable');
    cdp.on('Runtime.exceptionThrown', (params) => {
      pageErrors.push(JSON.stringify(params['exceptionDetails'] ?? params));
    });
    cdp.on('Log.entryAdded', (params) => {
      const entry = params['entry'] as { level?: string; source?: string; text?: string; url?: string } | undefined;
      if (entry?.level === 'error') {
        const u = entry.url ?? '';
        if (entry.source === 'network' && (u.includes('/api/attachments/') || u.includes('/api/blobs') || u.includes('/api/reply'))) return;
        pageErrors.push(`log:${entry.text ?? ''} (${u})`);
      }
    });
    cdp.on('Runtime.consoleAPICalled', (params) => {
      if (params['type'] === 'error') {
        const args = (params['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        pageErrors.push(`console.error:${args.map((a) => a.description ?? String(a.value ?? '')).join(' ')}`);
      }
    });

    await setViewport(851, 785, 2.44, true);
    await cdp.send('Page.navigate', { url: baseUrl });
    await waitFor('window.__ready === true', 'workbench mount');
    await waitFor('document.querySelector(\'[data-part="send"]\') !== null', 'omnibox send button');
    await waitFor('document.querySelector(\'[data-part="mic"]\') !== null', 'speech2text mic button');
  });

  after(async () => {
    while (heldUploads.length > 0) heldUploads.shift()!.release();
    while (heldRecents.length > 0) heldRecents.shift()!.call(undefined);
    while (heldVideoGets.length > 0) heldVideoGets.shift()!.call(undefined);
    for (const c of sseClients) c.end();
    sseClients.clear();
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      chrome.kill('SIGKILL');
      await new Promise((r) => chrome.once('exit', r));
    }
    if (server) await new Promise<void>((r) => server.close(() => r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
  });

  async function setInputFiles(selector: string, files: string[]): Promise<void> {
    const docNode = (await cdp.send('DOM.getDocument')) as { root: { nodeId: number } };
    const inputNode = (await cdp.send('DOM.querySelector', {
      nodeId: docNode.root.nodeId,
      selector,
    })) as { nodeId: number };
    assert.ok(inputNode.nodeId > 0, `missing file input ${selector}`);
    await cdp.send('DOM.setFileInputFiles', { nodeId: inputNode.nodeId, files });
  }

  async function openTrayAndSources(): Promise<void> {
    if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean) {
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'tray open');
    }
    if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"')) as boolean) {
      await evalJs('document.querySelector(\'[data-part="attach-action-sources"]\').click()');
    }
  }

  async function openFsSource(): Promise<void> {
    await openTrayAndSources();
    await waitFor('document.querySelector(\'[data-source-key="fs:files"]\') !== null', 'fs:files in source menu');
    await evalJs('document.querySelector(\'[data-source-key="fs:files"]\').click()');
  }

  async function clickSelector(selector: string): Promise<void> {
    const pt = (await evalJs(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
    })()`)) as { x: number; y: number; w: number; h: number } | null;
    assert.ok(pt && pt.w > 0 && pt.h > 0, `cannot click invisible/missing ${selector}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  }

  async function clearAllChips(): Promise<void> {
    await evalJs(`(() => {
      for (const btn of Array.from(document.querySelectorAll('[data-part="attachment-remove"]'))) btn.click();
    })()`);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 0', 'chips cleared');
  }

  async function waitUntil(fn: () => boolean, label: string, timeoutMs = 8000): Promise<void> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (fn()) return;
      await new Promise((r) => setTimeout(r, 25));
    }
    throw new Error(`Timed out waiting for ${label}`);
  }

  it('1. hides paperclip with 0 sources and places [target] [attach] [input] [placeholder] [actions] inline-start', async () => {
    assert.equal(recentRequests, 0, 'mount hydration must not trigger network fetch for recents');
    const hiddenWithZero = (await evalJs(`(() => {
      const btn = document.querySelector('[data-part="attach"]');
      const bar = document.querySelector('imp-omnibox [data-part="bar"]');
      const cs = getComputedStyle(bar);
      return {
        hidden: btn.hidden,
        width: btn.getBoundingClientRect().width,
        cols: cs.gridTemplateColumns.trim().split(/\\s+/).length,
        padStart: parseFloat(cs.paddingInlineStart) || 0,
      };
    })()`)) as { hidden: boolean; width: number; cols: number; padStart: number };
    assert.equal(hiddenWithZero.hidden, true);
    assert.equal(hiddenWithZero.width, 0);
    assert.equal(hiddenWithZero.cols, 2, 'hidden attach keeps 2-column grid with zero dead track');
    assert.equal(hiddenWithZero.padStart, 12, 'hidden attach keeps --imp-space-3 start padding');

    // Enable fs:files live via real store_event `plugin.group_toggled` frame.
    activeSources = [FS_SOURCE];
    await emitStoreEvent('plugin.group_toggled', { group: 'fs', enabled: true });
    await waitFor('!document.querySelector(\'[data-part="attach"]\').hidden', 'paperclip visible after SSE');

    const withMic = (await evalJs(`(() => {
      const bar = document.querySelector('imp-omnibox [data-part="bar"]');
      const a = document.querySelector('[data-part="attach"]');
      const m = document.querySelector('[data-part="mic"]');
      const s = document.querySelector('[data-part="send"]');
      const inp = document.querySelector('imp-omnibox [data-part="input"]');
      const ph = document.querySelector('imp-omnibox [data-part="placeholder"]');
      const cs = getComputedStyle(bar);
      const rect = (el) => {
        const r = el.getBoundingClientRect();
        return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height };
      };
      return {
        label: a.getAttribute('aria-label'),
        ariaHaspopup: a.getAttribute('aria-haspopup'),
        barOrder: Array.from(bar.children).map((c) => c.getAttribute('data-part') || c.tagName),
        actionsOrder: Array.from(s.parentElement.children).map((c) => c.getAttribute('data-part') || c.tagName),
        cols: cs.gridTemplateColumns.trim().split(/\\s+/).length,
        padStart: parseFloat(cs.paddingInlineStart) || 0,
        padEnd: parseFloat(cs.paddingInlineEnd) || 0,
        phDisplayEmpty: getComputedStyle(ph).display,
        attach: rect(a),
        mic: rect(m),
        send: rect(s),
        input: rect(inp),
        placeholder: rect(ph),
      };
    })()`)) as {
      label: string | null;
      ariaHaspopup: string | null;
      barOrder: string[];
      actionsOrder: string[];
      cols: number;
      padStart: number;
      padEnd: number;
      phDisplayEmpty: string;
      attach: { left: number; right: number; top: number; bottom: number; width: number; height: number };
      mic: { left: number; right: number; top: number; bottom: number; width: number; height: number };
      send: { left: number; right: number; top: number; bottom: number; width: number; height: number };
      input: { left: number; right: number; top: number; bottom: number; width: number; height: number };
      placeholder: { left: number; right: number; top: number; bottom: number; width: number; height: number };
    };

    assert.ok(withMic.label && withMic.label.length > 0, 'accessible aria-label required');
    assert.ok(withMic.ariaHaspopup, 'aria-haspopup required');
    assert.deepEqual(withMic.barOrder, ['target', 'attach', 'input', 'placeholder', 'actions'], `unexpected bar DOM order: ${JSON.stringify(withMic.barOrder)}`);
    assert.deepEqual(withMic.actionsOrder, ['mic', 'send'], `unexpected actions DOM order: ${JSON.stringify(withMic.actionsOrder)}`);
    assert.equal(withMic.cols, 3, 'visible attach activates 3-column grid');
    assert.equal(withMic.padStart, withMic.padEnd, `symmetric inline padding required (${withMic.padStart} vs ${withMic.padEnd})`);
    assert.notEqual(withMic.phDisplayEmpty, 'none', 'placeholder visible when input is empty');
    assert.ok(withMic.attach.right <= withMic.input.left + 0.5, `attach overlaps input: ${JSON.stringify(withMic)}`);
    assert.ok(withMic.attach.right <= withMic.placeholder.left + 0.5, `attach overlaps placeholder: ${JSON.stringify(withMic)}`);
    assert.ok(withMic.input.right <= withMic.mic.left + 0.5, `input overlaps mic: ${JSON.stringify(withMic)}`);
    assert.ok(withMic.mic.right <= withMic.send.left + 0.5, `mic overlaps send: ${JSON.stringify(withMic)}`);
    assert.ok(Math.abs(withMic.attach.bottom - withMic.send.bottom) <= 0.5, `single-line attach/send vertical alignment drift: ${withMic.attach.bottom} vs ${withMic.send.bottom}`);

    // Typing hides placeholder (preserving `.imp-omnibox-input + .imp-omnibox-placeholder` adjacency)
    // and Tab order matches visual order: attach -> input -> mic -> send.
    await evalJs(`(() => {
      const box = document.querySelector('#workbench-omnibox');
      box.value = 'hello';
      box.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    const phTyping = (await evalJs(`getComputedStyle(document.querySelector('imp-omnibox [data-part="placeholder"]')).display`)) as string;
    assert.equal(phTyping, 'none', 'placeholder must hide when typing');
    await evalJs(`document.querySelector('[data-part="attach"]').focus()`);
    const tabSeq: string[] = [];
    for (let i = 0; i < 4; i++) {
      tabSeq.push((await evalJs(`document.activeElement?.getAttribute('data-part') || ''`)) as string);
      if (i < 3) await pressKey('Tab');
    }
    assert.deepEqual(tabSeq, ['attach', 'input', 'mic', 'send'], `Tab order must match visual order: ${JSON.stringify(tabSeq)}`);

    // Target pill + multiline growth: attach stays bottom-aligned with mic/send and clear of target & input.
    const multiline = (await evalJs(`(async () => {
      const box = document.querySelector('#workbench-omnibox');
      box.target = { id: 't-1', label: 'Thread #1' };
      box.value = 'Line 1\\nLine 2\\nLine 3';
      box.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rect = (sel) => {
        const r = document.querySelector(sel).getBoundingClientRect();
        return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, height: r.height };
      };
      const out = {
        target: rect('imp-omnibox [data-part="target"]'),
        attach: rect('[data-part="attach"]'),
        input: rect('imp-omnibox [data-part="input"]'),
        mic: rect('[data-part="mic"]'),
        send: rect('[data-part="send"]'),
      };
      box.target = null;
      box.value = '';
      box.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      return out;
    })()`)) as {
      target: { bottom: number; height: number };
      attach: { left: number; right: number; top: number; bottom: number };
      input: { left: number; right: number; top: number; bottom: number; height: number };
      mic: { left: number; right: number; top: number; bottom: number };
      send: { left: number; right: number; top: number; bottom: number };
    };
    assert.ok(multiline.target.height > 0 && multiline.target.bottom <= multiline.attach.top + 0.5, `target pill overlaps attach: ${JSON.stringify(multiline)}`);
    assert.ok(multiline.input.height > 48, `expected multiline input growth, got ${multiline.input.height}`);
    assert.ok(multiline.attach.right <= multiline.input.left + 0.5, `multiline attach overlaps input: ${JSON.stringify(multiline)}`);
    assert.ok(Math.abs(multiline.attach.bottom - multiline.send.bottom) <= 0.5, `multiline attach must stay bottom-aligned with send: ${multiline.attach.bottom} vs ${multiline.send.bottom}`);
    assert.ok(Math.abs(multiline.attach.bottom - multiline.mic.bottom) <= 0.5, `multiline attach must stay bottom-aligned with mic: ${multiline.attach.bottom} vs ${multiline.mic.bottom}`);

    // Commands mode hides attach and reverts bar to 2-column grid with --imp-space-3 start padding.
    const cmdMode = (await evalJs(`(() => {
      const wrap = document.querySelector('.imp-wb-omnibox');
      const prev = wrap.dataset.composerMode;
      wrap.dataset.composerMode = 'commands';
      const bar = document.querySelector('imp-omnibox [data-part="bar"]');
      const a = document.querySelector('[data-part="attach"]');
      const cs = getComputedStyle(bar);
      const out = {
        attachDisplay: getComputedStyle(a).display,
        cols: cs.gridTemplateColumns.trim().split(/\\s+/).length,
        padStart: parseFloat(cs.paddingInlineStart) || 0,
      };
      wrap.dataset.composerMode = prev;
      return out;
    })()`)) as { attachDisplay: string; cols: number; padStart: number };
    assert.equal(cmdMode.attachDisplay, 'none', 'commands mode hides attach');
    assert.equal(cmdMode.cols, 2, 'commands mode keeps 2-column grid');
    assert.equal(cmdMode.padStart, 12, 'commands mode keeps --imp-space-3 start padding');

    // Re-inserting mic inside actions leaves attach untouched at inline-start of bar.
    const afterMicReinsert = (await evalJs(`(() => {
      const bar = document.querySelector('imp-omnibox [data-part="bar"]');
      const acts = document.querySelector('imp-omnibox [data-part="actions"]');
      const a = document.querySelector('[data-part="attach"]');
      const m = document.querySelector('[data-part="mic"]');
      const s = document.querySelector('[data-part="send"]');
      acts.insertBefore(m, s);
      return {
        parentIsBar: a.parentElement === bar,
        nextIsInput: a.nextElementSibling === document.querySelector('imp-omnibox [data-part="input"]'),
        actionsOrder: Array.from(acts.children).map((c) => c.getAttribute('data-part') || c.tagName),
      };
    })()`)) as { parentIsBar: boolean; nextIsInput: boolean; actionsOrder: string[] };
    assert.equal(afterMicReinsert.parentIsBar, true);
    assert.equal(afterMicReinsert.nextIsInput, true);
    assert.deepEqual(afterMicReinsert.actionsOrder, ['mic', 'send']);

    // When mic is hidden/disabled, paperclip stays inline-start of input and input sits left of Send.
    const withoutMic = (await evalJs(`(() => {
      const m = document.querySelector('[data-part="mic"]');
      m.hidden = true;
      const a = document.querySelector('[data-part="attach"]').getBoundingClientRect();
      const i = document.querySelector('imp-omnibox [data-part="input"]').getBoundingClientRect();
      const s = document.querySelector('[data-part="send"]').getBoundingClientRect();
      m.hidden = false;
      return { attachRight: a.right, inputLeft: i.left, inputRight: i.right, sendLeft: s.left };
    })()`)) as { attachRight: number; inputLeft: number; inputRight: number; sendLeft: number };
    assert.ok(withoutMic.attachRight <= withoutMic.inputLeft + 0.5);
    assert.ok(withoutMic.inputRight <= withoutMic.sendLeft + 0.5);
    await maybeShot('attach_851x785_closed.png');
  });

  it('2. opens 0ms 3-button empty tray for single upload source, browses fs:files when a 2nd source is registered, and preserves chips on failed send', async () => {
    const emptyTray = (await evalJs(`(() => {
      document.querySelector('[data-part="attach"]').click();
      const p = document.querySelector('[data-part="attach-picker"]');
      const tray = document.querySelector('[data-part="attach-tray"]');
      const rec = document.querySelector('[data-part="attach-recents"]');
      const div = document.querySelector('.imp-wb-attach-divider');
      const acts = Array.from(document.querySelectorAll('[data-part="attach-actions"] > button:not([hidden])'));
      const srcBtn = document.querySelector('[data-part="attach-action-sources"]');
      const tr = tray.getBoundingClientRect();
      const ar = document.querySelector('[data-part="attach-actions"]').getBoundingClientRect();
      return {
        hidden: p.hidden,
        view: p.dataset.view,
        hasRecents: p.dataset.hasRecents,
        recHidden: rec.hidden,
        divHidden: div.hidden,
        sourcesHidden: srcBtn.hidden,
        hasLoadingText: p.textContent.includes('Loading'),
        parts: acts.map((b) => b.dataset.part),
        icons: acts.map((b) => b.querySelector('imp-icon')?.getAttribute('name')),
        missingIcons: acts.some((b) => b.querySelector('imp-icon')?.hasAttribute('data-missing')),
        leadingGap: Math.abs(ar.left - tr.left),
        trailingGap: Math.abs(tr.right - ar.right),
      };
    })()`)) as {
      hidden: boolean;
      view: string;
      hasRecents: string;
      recHidden: boolean;
      divHidden: boolean;
      sourcesHidden: boolean;
      hasLoadingText: boolean;
      parts: string[];
      icons: string[];
      missingIcons: boolean;
      leadingGap: number;
      trailingGap: number;
    };
    assert.equal(emptyTray.hidden, false, 'tray opens synchronously at 0ms');
    assert.equal(emptyTray.view, 'tray');
    assert.equal(emptyTray.hasRecents, 'false');
    assert.equal(emptyTray.recHidden, true);
    assert.equal(emptyTray.divHidden, true);
    assert.equal(emptyTray.sourcesHidden, true, 'single upload-capable source hides redundant sources button');
    assert.equal(emptyTray.hasLoadingText, false, 'no Loading flash on tray open');
    assert.deepEqual(emptyTray.parts, [
      'attach-action-file',
      'attach-action-camera',
      'attach-action-video',
    ]);
    assert.deepEqual(emptyTray.icons, ['folder', 'camera', 'video']);
    assert.equal(emptyTray.missingIcons, false);
    assert.ok(emptyTray.leadingGap <= 1 && emptyTray.trailingGap <= 1, `unexpected empty-tray spacer: ${JSON.stringify(emptyTray)}`);

    // Initial focus & roving focus skip the hidden sources button.
    await waitFor('document.activeElement?.dataset?.part === "attach-action-file"', 'initial focus on folder file button');
    await pressKey('ArrowLeft');
    assert.equal(await evalJs('document.activeElement?.dataset?.part'), 'attach-action-video');
    await pressKey('ArrowRight');
    assert.equal(await evalJs('document.activeElement?.dataset?.part'), 'attach-action-file');

    // Register a 2nd plugin source -> sources action appears with `more-horizontal` (no blank-page `file` icon).
    await evalJs(`(() => {
      window.__unregT2 = window.__wb.registerPlugin({
        plugin: 'extra',
        attachmentSources: [{ id: 'pick', label: 'Extra', icon: 'plus', order: 50, pick: async () => [] }],
      });
    })()`);
    await waitFor('!document.querySelector(\'[data-part="attach-action-sources"]\').hidden', 'sources button shown for 2 sources');
    assert.deepEqual(
      await evalJs(`Array.from(document.querySelectorAll('[data-part="attach-actions"] > button:not([hidden])')).map((b) => b.querySelector('imp-icon')?.getAttribute('name'))`),
      ['more-horizontal', 'folder', 'camera', 'video'],
    );

    // Drill into fs:files via the sources menu; Back returns to menu then tray.
    await openFsSource();
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "source" && document.querySelectorAll(\'[data-part="attach-item"]\').length === 4',
      'fs:files open with 4 items',
    );
    const header = (await evalJs(`(() => ({
      title: document.querySelector('[data-part="attach-title"]').textContent.trim(),
      backHidden: document.querySelector('[data-part="attach-back"]').hidden,
      backLabel: document.querySelector('[data-part="attach-back"]').getAttribute('aria-label'),
      focusedSearch: document.activeElement === document.querySelector('[data-part="attach-search"]'),
    }))()`)) as { title: string; backHidden: boolean; backLabel: string | null; focusedSearch: boolean };
    assert.equal(header.title, 'Files');
    assert.equal(header.backHidden, false);
    assert.equal(header.backLabel, 'Back to attachment sources');
    assert.equal(header.focusedSearch, true);

    await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "sources"', 'Back returns to sources');
    await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'Back returns to tray');
    await openFsSource();
    await waitFor('document.querySelectorAll(\'[data-part="attach-item"]\').length === 4', 're-open Files source');

    // Keyboard navigation: ArrowDown -> src dir, Enter drills in, Up returns.
    await pressKey('ArrowDown');
    await pressKey('Enter');
    await waitFor(
      'document.querySelector(\'[data-item-id="src/main.rs"]\') !== null',
      'drill into src/',
    );
    await evalJs('document.querySelector(\'[data-part="attach-up"]\').click()');
    await waitFor(
      'document.querySelector(\'[data-item-id="README.md"]\') !== null',
      'navigate back up to root',
    );

    // Search filters recursively.
    await evalJs(`(() => {
      const s = document.querySelector('[data-part="attach-search"]');
      s.value = 'main';
      s.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    await waitFor(
      'document.querySelectorAll(\'[data-part="attach-item"]\').length === 1 && document.querySelector(\'[data-item-id="src/main.rs"]\') !== null',
      'search returns src/main.rs',
    );
    await evalJs(`(() => {
      const s = document.querySelector('[data-part="attach-search"]');
      s.value = '';
      s.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    await waitFor(
      'document.querySelector(\'[data-item-id="blob.bin"]\') !== null',
      'clear search restores root',
    );

    // Inline error feedback on unsupported binary keeps popover open.
    await evalJs('document.querySelector(\'[data-item-id="blob.bin"]\').click()');
    await waitFor(
      '!document.querySelector(\'[data-part="attach-error"]\').hidden',
      'inline error displayed',
    );
    const errInfo = (await evalJs(`(() => {
      const e = document.querySelector('[data-part="attach-error"]');
      const p = document.querySelector('[data-part="attach-picker"]');
      return {
        role: e.getAttribute('role'),
        code: e.dataset.errorCode || '',
        reason: e.dataset.errorReason || '',
        text: e.textContent.trim(),
        open: !p.hidden,
      };
    })()`)) as { role: string | null; code: string; reason: string; text: string; open: boolean };
    assert.equal(errInfo.role, 'alert');
    assert.equal(errInfo.code, 'unsupported_media_type');
    assert.equal(errInfo.reason, 'unsupported_binary');
    assert.match(errInfo.text, /binary files are not supported/i);
    assert.equal(errInfo.open, true);

    // Attach README.md and long filename.
    await evalJs('document.querySelector(\'[data-item-id="README.md"]\').click()');
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 1', 'README chip');

    // Re-open source browser, then attach long file & test source-validated upload.
    await openFsSource();
    await waitFor(`document.querySelector('[data-item-id="${LONG_FILENAME}"]') !== null`, 'reopen picker');
    await evalJs(`document.querySelector('[data-item-id="${LONG_FILENAME}"]').click()`);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 2', 'long file chip');

    // Source-view device upload via hidden <input type="file"> (one valid file + one blocked .env).
    await openFsSource();
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "source"', 'reopen source for upload');
    const localFile = join(tmpDir, 'device_note.txt');
    writeFileSync(localFile, 'uploaded from device');
    await setInputFiles('[data-part="attach-file-input"]', [localFile]);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 3', 'uploaded chip');

    // Blocked .env upload inside fs source browser surfaces inline error.
    await openFsSource();
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "source"', 'reopen source for .env upload');
    const envFile = join(tmpDir, '.env');
    writeFileSync(envFile, 'SECRET=1');
    await setInputFiles('[data-part="attach-file-input"]', [envFile]);
    await waitFor(
      'document.querySelector(\'[data-part="attach-error"]\')?.dataset.errorReason === "sensitive_file"',
      '.env upload inline error',
    );
    await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    const errClearance = (await evalJs(`(() => ({
      pickerBottom: document.querySelector('[data-part="attach-picker"]').getBoundingClientRect().bottom,
      barTop: document.querySelector('imp-omnibox [data-part="bar"]').getBoundingClientRect().top,
    }))()`)) as { pickerBottom: number; barTop: number };
    assert.ok(
      errClearance.pickerBottom <= errClearance.barTop + 0.5,
      `picker overlaps omnibox bar with error banner: ${JSON.stringify(errClearance)}`,
    );
    await maybeShot('attach_851x785_open_error.png');

    // Escape closes picker and returns focus to paperclip.
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'picker closed on Escape');
    assert.equal(
      (await evalJs('document.activeElement === document.querySelector(\'[data-part="attach"]\')')) as boolean,
      true,
      'Escape restores focus to paperclip',
    );

    // Remove 1 chip (device_note.txt) before send -> 2 remain.
    await evalJs('document.querySelector(\'[aria-label="Remove device_note.txt"]\').click()');
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 2', '2 chips remain');

    // Attachment-only Send is enabled and data-ready.
    const sendReady = (await evalJs(`(() => {
      const s = document.querySelector('[data-part="send"]');
      return { disabled: s.disabled, ready: s.hasAttribute('data-ready') };
    })()`)) as { disabled: boolean; ready: boolean };
    assert.equal(sendReady.disabled, false);
    assert.equal(sendReady.ready, true);

    // Failed send (HTTP 422) preserves draft text and both attachment chips.
    failNextReply = true;
    await evalJs('document.querySelector(\'[data-part="send"]\').click()');
    await waitFor(
      'document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 2',
      'chips preserved after 422',
    );
    // Give the async outbox callback a tick to ensure it really fired and restored.
    await new Promise((r) => setTimeout(r, 150));
    assert.equal(failNextReply, false, '422 request actually executed');
    assert.equal(
      (await evalJs('document.querySelectorAll(\'[data-part="attachment-chip"]\').length')) as number,
      2,
      'both chips preserved after failed send',
    );

    // Successful send includes both attachment blob links and clears chips + disables Send.
    await evalJs('document.querySelector(\'[data-part="send"]\').click()');
    await waitFor(
      'document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 0',
      'chips cleared after successful send',
    );
    const replyDeadline = Date.now() + 5000;
    while (replies.length < 1 && Date.now() < replyDeadline) {
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.equal(replies.length, 1);
    const sentBody = String(replies[0]!['body'] ?? '');
    assert.match(sentBody, /\[README\.md\]\(\/api\/blobs\/blob-\d+\)/);
    assert.ok(sentBody.includes(LONG_FILENAME), `missing long filename in payload: ${sentBody}`);
    assert.equal((await evalJs('document.querySelector(\'[data-part="send"]\').disabled')) as boolean, true);

    // Unregistering the 2nd source while viewing the source menu returns cleanly to the 3-button tray.
    await openTrayAndSources();
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "sources"', 'source menu open before unreg');
    await evalJs('window.__unregT2(); delete window.__unregT2;');
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray" && document.querySelector(\'[data-part="attach-action-sources"]\').hidden',
      'returns to 3-button tray when only fs:files remains',
    );
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close tray after unreg');
  });

  it('3. multi-source menu, UI registerPlugin contribution, and live disable/re-enable lifecycle', async () => {
    activeSources = [FS_SOURCE, NOTES_SOURCE];
    await emitStoreEvent('table.put', {
      table: 'plugins',
      pk: 'notes',
      row: { pk: 'notes', fields: { name: 'notes', enabled: 1 } },
    });
    await waitFor('window.__wb.attachmentSources.value.length === 2', '2 manifest sources loaded');

    // Also register a 3rd UI-only plugin contribution and verify it appears with its label & icon.
    await evalJs(`(() => {
      window.__unregUi = window.__wb.registerPlugin({
        plugin: 'clip',
        attachmentSources: [{
          id: 'quick',
          label: 'Quick Note',
          icon: 'plus',
          order: 30,
          pick: async () => [{ blobId: 'ui-1', name: 'quick.txt', mime: 'text/plain', size: 5 }],
        }],
      });
    })()`);
    await waitFor('window.__wb.attachmentSources.value.length === 3', '3 total sources');

    await openTrayAndSources();
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "sources" && document.querySelectorAll(\'[data-part="attach-source"]\').length === 3',
      'multi-source menu with 3 sources',
    );
    const menu = (await evalJs(`
      Array.from(document.querySelectorAll('[data-part="attach-source"]')).map((el) => ({
        key: el.dataset.sourceKey,
        text: el.querySelector('.imp-wb-attach-row-label').textContent.trim(),
        icon: el.querySelector('imp-icon')?.getAttribute('name') || el.querySelector('imp-icon')?.name || '',
      }))
    `)) as Array<{ key: string; text: string; icon: string }>;
    assert.deepEqual(menu, [
      { key: 'fs:files', text: 'Files', icon: 'file' },
      { key: 'notes:snippets', text: 'Snippets', icon: 'code' },
      { key: 'clip:quick', text: 'Quick Note', icon: 'plus' },
    ]);

    // Unregister UI-only source -> 2 sources remain.
    await evalJs('window.__unregUi()');
    await waitFor('document.querySelectorAll(\'[data-part="attach-source"]\').length === 2', '2 sources after unreg');

    // Open Files, confirm Back button returns to source menu and then tray, then re-enter Files.
    await evalJs('document.querySelector(\'[data-source-key="fs:files"]\').click()');
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.source === "fs:files" && !document.querySelector(\'[data-part="attach-back"]\').hidden',
      'Files open with Back button',
    );
    await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "sources"',
      'Back returns to source menu',
    );
    await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"',
      'Back from source menu returns to tray',
    );
    await evalJs('document.querySelector(\'[data-part="attach-action-sources"]\').click()');
    await waitFor('document.querySelector(\'[data-source-key="fs:files"]\') !== null', 're-open source menu');
    await evalJs('document.querySelector(\'[data-source-key="fs:files"]\').click()');
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.source === "fs:files"',
      're-entered Files',
    );

    // Disable fs live while Files is open -> immediately drops fs and switches cleanly to Snippets.
    activeSources = [NOTES_SOURCE];
    disabledPlugins = ['fs'];
    await emitStoreEvent('plugin.group_toggled', { group: 'fs', enabled: false });
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.source === "notes:snippets" && document.querySelector(\'[data-item-id="hello"]\') !== null',
      'live switch to remaining Snippets source',
    );

    // Attach from Snippets works cleanly while fs is disabled.
    await evalJs('document.querySelector(\'[data-item-id="hello"]\').click()');
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 1', 'snippet attached');

    // Re-open: single browse-only source keeps its distinct `code` icon and drills straight in;
    // then disable notes too -> picker closes and paperclip hides cleanly.
    if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean) {
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('!document.querySelector(\'[data-part="attach-picker"]\').hidden', 'reopen tray');
    }
    assert.deepEqual(
      await evalJs(`Array.from(document.querySelectorAll('[data-part="attach-actions"] > button:not([hidden])')).map((b) => b.querySelector('imp-icon')?.getAttribute('name'))`),
      ['code', 'folder', 'camera', 'video'],
    );
    await evalJs('document.querySelector(\'[data-part="attach-action-sources"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.source === "notes:snippets"', 'single browse-only direct open');
    assert.equal(await evalJs('document.querySelector(\'[data-part="attach-back"]\').getAttribute("aria-label")'), 'Back to attachment tray');
    await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'back to tray from single browse-only');
    activeSources = [];
    disabledPlugins = ['fs', 'notes'];
    await emitStoreEvent('plugin.group_toggled', { group: 'notes', enabled: false });
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\').hidden && document.querySelector(\'[data-part="attach"]\').hidden',
      'picker closed and paperclip hidden when 0 sources remain',
    );

    // Re-enable both for viewport geometry checks.
    activeSources = [FS_SOURCE, NOTES_SOURCE];
    disabledPlugins = [];
    await emitStoreEvent('config.updated', { changed_paths: ['plugins.fs.enabled'] });
    await waitFor('!document.querySelector(\'[data-part="attach"]\').hidden', 'paperclip restored');
  });

  it('4. enforces >=44px touch targets and zero overflow across 375x812, 443x862, 851x785, and 1440x900 (empty + 12 recents)', async () => {
    // Capture compact 0-recents tray at 375x812 first.
    await setViewport(375, 812, 2, true);
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', '375 empty tray');
    await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    await maybeShot('attach_375x812_tray_empty.png');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close empty tray');

    // Attach the long-named file too so chips are stress-tested on all viewports.
    await openTrayAndSources();
    await waitFor('document.querySelector(\'[data-source-key="fs:files"]\') !== null', 'menu open');
    await evalJs('document.querySelector(\'[data-source-key="fs:files"]\').click()');
    await waitFor(`document.querySelector('[data-item-id="${LONG_FILENAME}"]') !== null`, 'files loaded');
    await evalJs(`document.querySelector('[data-item-id="${LONG_FILENAME}"]').click()`);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 2', '2 chips for layout test');

    // Seed 12 recent files (images, video, code, shell, XSS-named file, docs) + 1 secret payload to filter out.
    const baseTs = 1_700_000_000_000;
    const img1 = seedBlob('sunset.png', 'image/png', makeSolidPng(210, 95, 55, 24), baseTs + 1200);
    seedBlob('diagram.png', 'image/png', makeSolidPng(45, 130, 195, 24), baseTs + 1100);
    seedBlob('clip.mp4', 'video/mp4', Buffer.from('not-a-real-mp4-fallback-check'), baseTs + 1000);
    seedBlob('main.rs', 'text/x-rust', Buffer.from('fn main() {}\n'), baseTs + 900);
    seedBlob('deploy.sh', 'text/plain', Buffer.from('#!/bin/sh\necho ok\n'), baseTs + 800);
    const xssName = '<img src=x onerror=window.__xss=1>.txt';
    const xssBlob = seedBlob(xssName, 'text/plain', Buffer.from('safe text'), baseTs + 700);
    seedBlob('forest.png', 'image/png', makeSolidPng(55, 155, 95, 24), baseTs + 600);
    seedBlob('spec.pdf', 'application/pdf', Buffer.from('%PDF-1.4\n'), baseTs + 500);
    seedBlob('memo.m4a', 'audio/mp4', Buffer.from('audio-bytes'), baseTs + 400);
    seedBlob('config.json', 'application/json', Buffer.from('{"ok":true}'), baseTs + 300);
    seedBlob('notes.md', 'text/markdown', Buffer.from('# Notes\n'), baseTs + 200);
    seedBlob('archive.txt', 'text/plain', Buffer.from('older archive'), baseTs + 100);
    extraRecentPayloads = [
      { id: 'f'.repeat(64), filename: '.env.local', mime_type: 'text/plain', size_bytes: 16, created_ms: baseTs + 9999 },
      { id: 'not-a-sha', filename: 'bad.txt', mime_type: 'text/plain', size_bytes: 16, created_ms: baseTs + 9998 },
    ];

    // Verify 0ms open with held SWR fetch produces zero height jump and zero inline-start anchor shift when 12 recents arrive.
    await setViewport(1440, 900, 1, false);
    holdRecents = true;
    const beforeSwr = (await evalJs(`(() => {
      document.querySelector('[data-part="attach"]').click();
      const p = document.querySelector('[data-part="attach-picker"]').getBoundingClientRect();
      return { h: p.height, top: p.top, left: p.left, right: p.right, tiles: document.querySelectorAll('[data-part="attach-recent"]').length };
    })()`)) as { h: number; top: number; left: number; right: number; tiles: number };
    assert.equal(beforeSwr.tiles, 0);
    await waitUntil(() => heldRecents.length > 0, 'held recents request');
    holdRecents = false;
    while (heldRecents.length > 0) heldRecents.shift()!();
    await waitFor('document.querySelectorAll(\'[data-part="attach-recent"]\').length === 12', '12 filtered recents rendered');
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${img1.id}"]')?.dataset.hasMedia === 'true'`,
      'sunset.png blob: thumbnail loaded',
    );
    const afterSwr = (await evalJs(`(() => {
      const p = document.querySelector('[data-part="attach-picker"]').getBoundingClientRect();
      const img = document.querySelector('[data-part="attach-recent"][data-blob-id="${img1.id}"] img');
      const xssTile = document.querySelector('[data-part="attach-recent"][data-blob-id="${xssBlob.id}"]');
      return {
        h: p.height,
        top: p.top,
        left: p.left,
        right: p.right,
        imgSrc: img?.getAttribute('src') ?? '',
        xssText: xssTile?.querySelector('.imp-wb-attach-tile-name')?.textContent ?? '',
        xssImgs: xssTile?.querySelectorAll('img').length ?? -1,
        xssFired: Boolean(window.__xss),
      };
    })()`)) as {
      h: number; top: number; left: number; right: number;
      imgSrc: string; xssText: string; xssImgs: number; xssFired: boolean;
    };
    assert.ok(Math.abs(afterSwr.h - beforeSwr.h) <= 0.5, `tray height shifted: ${beforeSwr.h} -> ${afterSwr.h}`);
    assert.ok(Math.abs(afterSwr.top - beforeSwr.top) <= 0.5, `tray top shifted: ${beforeSwr.top} -> ${afterSwr.top}`);
    assert.ok(Math.abs(afterSwr.left - beforeSwr.left) <= 0.5, `top-start tray anchor shifted: ${beforeSwr.left} -> ${afterSwr.left}`);
    assert.ok(afterSwr.imgSrc.startsWith('blob:'), `expected blob: preview URL, got ${afterSwr.imgSrc}`);
    assert.equal(afterSwr.xssText, xssName);
    assert.equal(afterSwr.xssImgs, 0);
    assert.equal(afterSwr.xssFired, false);
    extraRecentPayloads = [];

    // Re-open with held fetch: cached SWR recents appear synchronously at 0ms.
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close after SWR');
    holdRecents = true;
    const warmCount = (await evalJs(`(() => {
      document.querySelector('[data-part="attach"]').click();
      return document.querySelectorAll('[data-part="attach-recent"]').length;
    })()`)) as number;
    assert.equal(warmCount, 12, 'warm SWR recents render synchronously on open');
    holdRecents = false;
    while (heldRecents.length > 0) heldRecents.shift()!();
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close warm tray');

    for (const vp of [
      { width: 375, height: 812, dpr: 2, mobile: true, tag: '375x812' },
      { width: 443, height: 862, dpr: 2, mobile: true, tag: '443x862' },
      { width: 851, height: 785, dpr: 2.44, mobile: true, tag: '851x785' },
      { width: 1440, height: 900, dpr: 1, mobile: false, tag: '1440x900' },
    ]) {
      await setViewport(vp.width, vp.height, vp.dpr, vp.mobile);

      if (!((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean)) {
        await pressKey('Escape');
        await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', `${vp.tag} close`);
      }
      const closed = (await evalJs(`(() => {
        const box = (el) => {
          const r = el.getBoundingClientRect();
          return { w: r.width, h: r.height, l: r.left, r: r.right };
        };
        const chips = Array.from(document.querySelectorAll('[data-part="attachment-chip"]'));
        const files = document.querySelector('.imp-wb-omnibox-files');
        return {
          scrollW: document.documentElement.scrollWidth,
          innerW: window.innerWidth,
          attach: box(document.querySelector('[data-part="attach"]')),
          mic: box(document.querySelector('[data-part="mic"]')),
          send: box(document.querySelector('[data-part="send"]')),
          input: box(document.querySelector('imp-omnibox [data-part="input"]')),
          chipMaxRight: Math.max(0, ...chips.map((c) => c.getBoundingClientRect().right)),
          filesScrollH: files ? files.scrollHeight : 0,
          filesClientH: files ? files.clientHeight : 0,
        };
      })()`)) as {
        scrollW: number;
        innerW: number;
        attach: { w: number; h: number; l: number; r: number };
        mic: { w: number; h: number; l: number; r: number };
        send: { w: number; h: number; l: number; r: number };
        input: { w: number; l: number; r: number };
        chipMaxRight: number;
        filesScrollH: number;
        filesClientH: number;
      };

      assert.ok(closed.scrollW <= closed.innerW, `${vp.tag} closed overflow: ${closed.scrollW} > ${closed.innerW}`);
      if (vp.mobile) {
        assert.ok(closed.attach.w >= 44 && closed.attach.h >= 44, `${vp.tag} attach <44px: ${JSON.stringify(closed.attach)}`);
        assert.ok(closed.mic.w >= 44 && closed.mic.h >= 44, `${vp.tag} mic <44px: ${JSON.stringify(closed.mic)}`);
        assert.ok(closed.send.w >= 44 && closed.send.h >= 44, `${vp.tag} send <44px: ${JSON.stringify(closed.send)}`);
      }
      assert.ok(closed.attach.r <= closed.input.l + 0.5, `${vp.tag} attach overlaps input: ${JSON.stringify(closed)}`);
      assert.ok(closed.input.w >= 100 && closed.input.r <= closed.mic.l + 0.5, `${vp.tag} input clipped/overlaps mic: ${JSON.stringify(closed)}`);
      assert.ok(closed.mic.r <= closed.send.l + 0.5, `${vp.tag} mic overlaps send`);
      assert.ok(closed.chipMaxRight <= closed.innerW + 0.5, `${vp.tag} chip overflows: ${closed.chipMaxRight} > ${closed.innerW}`);
      assert.ok(
        closed.filesScrollH <= closed.filesClientH,
        `${vp.tag} spurious chip-strip vertical scrollbar: ${closed.filesScrollH} > ${closed.filesClientH}`,
      );

      // Open tray (12 recents), then 2-source menu, then 1-source browser.
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', `${vp.tag} open tray`);
      await waitFor(
        `document.querySelector('[data-part="attach-recent"][data-blob-id="${img1.id}"]')?.dataset.hasMedia === 'true'`,
        `${vp.tag} thumb ready`,
      );
      await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
      const trayGeom = (await evalJs(`(() => {
        const p = document.querySelector('[data-part="attach-picker"]').getBoundingClientRect();
        const rec = document.querySelector('[data-part="attach-recents"]');
        const rr = rec.getBoundingClientRect();
        const tile = document.querySelector('[data-part="attach-recent"]').getBoundingClientRect();
        const acts = Array.from(document.querySelectorAll('[data-part="attach-actions"] > button:not([hidden])')).map((b) => {
          const r = b.getBoundingClientRect();
          return { part: b.dataset.part, w: r.width, h: r.height, l: r.left, r: r.right };
        });
        return {
          pickerRight: p.right,
          recW: rr.width,
          recRight: rr.right,
          recScrollW: rec.scrollWidth,
          recClientW: rec.clientWidth,
          tileW: tile.width,
          tileH: tile.height,
          acts,
          camCapture: document.querySelector('[data-part="attach-camera-input"]').getAttribute('capture'),
          vidCapture: document.querySelector('[data-part="attach-video-input"]').getAttribute('capture'),
          camAccept: document.querySelector('[data-part="attach-camera-input"]').getAttribute('accept'),
          vidAccept: document.querySelector('[data-part="attach-video-input"]').getAttribute('accept'),
        };
      })()`)) as {
        pickerRight: number; recW: number; recRight: number; recScrollW: number; recClientW: number;
        tileW: number; tileH: number;
        acts: Array<{ part: string; w: number; h: number; l: number; r: number }>;
        camCapture: string | null; vidCapture: string | null; camAccept: string | null; vidAccept: string | null;
      };
      assert.ok(trayGeom.recW >= 100, `${vp.tag} recents strip too narrow: ${trayGeom.recW}`);
      assert.ok(trayGeom.recScrollW > trayGeom.recClientW, `${vp.tag} 12 recents should scroll horizontally inside strip`);
      assert.ok(Math.abs(trayGeom.tileW - trayGeom.tileH) <= 0.5 && trayGeom.tileW >= 44, `${vp.tag} tile not >=44px square`);
      assert.ok(trayGeom.recRight <= trayGeom.acts[0]!.l + 0.5, `${vp.tag} recents overlap trailing actions`);
      for (const a of trayGeom.acts) {
        assert.ok(a.w >= 44 && a.h >= 44, `${vp.tag} ${a.part} <44px: ${JSON.stringify(a)}`);
        assert.ok(a.r <= trayGeom.pickerRight + 0.5, `${vp.tag} ${a.part} clipped past picker right`);
      }
      assert.equal(trayGeom.camAccept, 'image/*');
      assert.equal(trayGeom.vidAccept, 'video/*');
      assert.equal(trayGeom.camCapture, vp.mobile ? 'environment' : null, `${vp.tag} camera capture`);
      assert.equal(trayGeom.vidCapture, vp.mobile ? 'environment' : null, `${vp.tag} video capture`);

      for (const state of ['tray', 'menu', 'files'] as const) {
        if (state === 'menu') {
          await evalJs('document.querySelector(\'[data-part="attach-action-sources"]\').click()');
          await waitFor('document.querySelector(\'[data-source-key="fs:files"]\') !== null', `${vp.tag} open menu`);
        } else if (state === 'files') {
          await evalJs('document.querySelector(\'[data-source-key="fs:files"]\').click()');
          await waitFor('document.querySelector(\'[data-item-id="README.md"]\') !== null', `${vp.tag} open files`);
        }
        await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
        const open = (await evalJs(`(() => {
          const r = document.querySelector('[data-part="attach-picker"]').getBoundingClientRect();
          const bar = document.querySelector('imp-omnibox [data-part="bar"]').getBoundingClientRect();
          return {
            scrollW: document.documentElement.scrollWidth,
            innerW: window.innerWidth,
            innerH: window.innerHeight,
            barTop: bar.top,
            rect: { left: r.left, right: r.right, top: r.top, bottom: r.bottom },
          };
        })()`)) as {
          scrollW: number;
          innerW: number;
          innerH: number;
          barTop: number;
          rect: { left: number; right: number; top: number; bottom: number };
        };
        assert.ok(open.scrollW <= open.innerW, `${vp.tag} ${state} overflow: ${open.scrollW} > ${open.innerW}`);
        assert.ok(
          open.rect.left >= -0.5 && open.rect.right <= open.innerW + 0.5 &&
            open.rect.top >= -0.5 && open.rect.bottom <= open.innerH + 0.5,
          `${vp.tag} ${state} picker out of viewport: ${JSON.stringify(open)}`,
        );
        assert.ok(
          open.rect.bottom <= open.barTop + 0.5,
          `${vp.tag} ${state} picker overlaps omnibox bar: ${JSON.stringify(open)}`,
        );
        if (state === 'tray' || vp.tag === '375x812') {
          await maybeShot(`attach_${vp.tag}_${state}.png`);
        }
        if (state === 'tray' && vp.tag === '443x862' && process.env['IMP_SHOT_DIR']) {
          const prevScheme = await evalJs(`(() => {
            const r = document.documentElement;
            const prev = r.getAttribute('data-scheme');
            r.setAttribute('data-scheme', 'dark');
            return prev;
          })()`);
          await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
          await maybeShot('attach_443x862_tray_dark.png');
          await evalJs(`((prev) => {
            const r = document.documentElement;
            if (prev === null) r.removeAttribute('data-scheme');
            else r.setAttribute('data-scheme', prev);
          })(${JSON.stringify(prevScheme)})`);
        }
      }
    }
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close after vp sweep');

    // Also verify default single-source (fs:files) 3-button tray [folder, camera, video] across 375/443/1440.
    activeSources = [FS_SOURCE];
    disabledPlugins = ['notes'];
    await emitStoreEvent('plugin.group_toggled', { group: 'notes', enabled: false });
    await waitFor('window.__wb.attachmentSources.value.length === 1', 'single fs:files source for 3-button sweep');
    for (const vp of [
      { w: 375, h: 812, dpr: 2, mobile: true, tag: '375x812' },
      { w: 443, h: 862, dpr: 2.44, mobile: true, tag: '443x862' },
      { w: 1440, h: 900, dpr: 1, mobile: false, tag: '1440x900' },
    ] as const) {
      await setViewport(vp.w, vp.h, vp.dpr, vp.mobile);
      if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean) {
        await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
        await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', `${vp.tag} single tray open`);
      }
      await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
      const single = (await evalJs(`(() => {
        const p = document.querySelector('[data-part="attach-picker"]').getBoundingClientRect();
        const rr = document.querySelector('[data-part="attach-recents"]').getBoundingClientRect();
        const acts = Array.from(document.querySelectorAll('[data-part="attach-actions"] > button:not([hidden])')).map((b) => {
          const r = b.getBoundingClientRect();
          return { icon: b.querySelector('imp-icon')?.getAttribute('name'), w: r.width, h: r.height, l: r.left, r: r.right };
        });
        return { scrollW: document.documentElement.scrollWidth, innerW: window.innerWidth, pLeft: p.left, pRight: p.right, recRight: rr.right, acts };
      })()`)) as {
        scrollW: number; innerW: number; pLeft: number; pRight: number; recRight: number;
        acts: Array<{ icon: string | null; w: number; h: number; l: number; r: number }>;
      };
      assert.deepEqual(single.acts.map((a) => a.icon), ['folder', 'camera', 'video'], `${vp.tag} single-source icons`);
      assert.ok(single.scrollW <= single.innerW, `${vp.tag} single-source overflow`);
      assert.ok(single.pLeft >= -0.5 && single.pRight <= single.innerW + 0.5, `${vp.tag} single-source bounds`);
      assert.ok(single.recRight <= single.acts[0]!.l + 0.5, `${vp.tag} single-source recents overlap`);
      for (const a of single.acts) {
        assert.ok(a.w >= 44 && a.h >= 44 && a.r <= single.pRight + 0.5, `${vp.tag} action bounds: ${JSON.stringify(a)}`);
      }
      await maybeShot(`attach_${vp.tag}_tray_single.png`);
      await pressKey('Escape');
      await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', `${vp.tag} single tray close`);
    }
    activeSources = [FS_SOURCE, NOTES_SOURCE];
    disabledPlugins = [];
    await emitStoreEvent('config.updated', { changed_paths: ['plugins.notes.enabled'] });
    await waitFor('window.__wb.attachmentSources.value.length === 2', 'restore 2 sources after sweep');
    await clearAllChips();
  });

  it('5. supports recent 1-tap attach/toggle/dedup, stale-blob prune, roving keyboard, dismiss, cancel, and <250ms/reduced motion', async () => {
    // Keep each test isolated if a prior assertion fails.
    holdBlobUploads = false;
    while (heldUploads.length > 0) heldUploads.shift()!.release();
    if (!((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean)) {
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'reset picker closed');
    }
    await clearAllChips();
    await setViewport(1440, 900, 1, false);
    const firstId = [...mockBlobs.values()].sort((a, b) => b.createdMs - a.createdMs)[0]!.id;
    const stale = seedBlob('ephemeral.txt', 'text/plain', Buffer.from('gone-soon'), 1_700_000_005_000);

    // Type draft text and verify it survives picker open, cancel, Escape, outside tap, and view switch.
    await evalJs(`(() => {
      const box = document.querySelector('#workbench-omnibox');
      box.value = 'Keep this draft';
      box.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);

    // Full-motion check: compositor-only opacity/transform, <250ms, entering -> open -> exiting -> closed.
    await evalJs('document.documentElement.dataset.motion = "full"');
    const motionOpen = (await evalJs(`(() => {
      document.querySelector('[data-part="attach"]').click();
      const p = document.querySelector('[data-part="attach-picker"]');
      const cs = getComputedStyle(p);
      const tiles = Array.from(document.querySelectorAll('[data-part="attach-recent"]')).map((t) => {
        const tc = getComputedStyle(t);
        return { dur: tc.transitionDuration, delay: tc.transitionDelay };
      });
      return {
        state: p.dataset.state,
        prop: cs.transitionProperty,
        dur: cs.transitionDuration,
        tiles,
      };
    })()`)) as { state: string; prop: string; dur: string; tiles: Array<{ dur: string; delay: string }> };
    assert.ok(motionOpen.state === 'entering' || motionOpen.state === 'open', `state=${motionOpen.state}`);
    assert.equal(motionOpen.prop, 'opacity, transform');
    const toMs = (v: string): number => parseFloat(v) * (v.endsWith('ms') ? 1 : 1000);
    const enterMs = toMs(motionOpen.dur);
    assert.ok(enterMs > 0 && enterMs < 250, `expected 0 < enterMs < 250, got ${motionOpen.dur}`);
    assert.ok(motionOpen.tiles.length > 0, 'expected tiles during full-motion open');
    for (const tile of motionOpen.tiles) {
      assert.equal(toMs(tile.delay), 0, `tile stagger must be 0ms, got ${tile.delay}`);
      assert.ok(toMs(tile.dur) + toMs(tile.delay) <= enterMs, `tile transition (${tile.dur}+${tile.delay}) lags popover (${motionOpen.dur})`);
    }
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.state === "open"', 'motion settled open');

    const motionExit = (await evalJs(`(() => {
      document.querySelector('[data-part="attach"]').click();
      const p = document.querySelector('[data-part="attach-picker"]');
      const cs = getComputedStyle(p);
      return { state: p.dataset.state, dur: cs.transitionDuration, expanded: document.querySelector('[data-part="attach"]').getAttribute('aria-expanded') };
    })()`)) as { state: string; dur: string; expanded: string | null };
    assert.equal(motionExit.state, 'exiting');
    assert.equal(motionExit.expanded, 'false');
    const exitMs = parseFloat(motionExit.dur) * (motionExit.dur.endsWith('ms') ? 1 : 1000);
    assert.ok(exitMs > 0 && exitMs < 250, `expected 0 < exitMs < 250, got ${motionExit.dur}`);
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'motion exit complete');

    // Reduced-motion check: instant 0s transition & immediate close.
    await evalJs('document.documentElement.dataset.motion = "reduce"');
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
    });
    const reduced = (await evalJs(`(() => {
      document.querySelector('[data-part="attach"]').click();
      const p = document.querySelector('[data-part="attach-picker"]');
      const cs = getComputedStyle(p);
      return { state: p.dataset.state, dur: cs.transitionDuration, transform: cs.transform };
    })()`)) as { state: string; dur: string; transform: string };
    assert.equal(reduced.state, 'open');
    assert.equal(parseFloat(reduced.dur), 0);
    assert.equal(reduced.transform, 'none');

    // Wait for stale tile, then test roving keyboard navigation (Home/End/ArrowLeft/ArrowRight).
    await waitFor(`document.querySelector('[data-part="attach-recent"][data-blob-id="${stale.id}"]') !== null`, 'stale tile visible');
    await evalJs('document.querySelector(\'[data-part="attach-recent"]\').focus()');
    await pressKey('End');
    assert.equal(await evalJs('document.activeElement?.dataset?.part'), 'attach-action-video');
    await pressKey('ArrowLeft');
    assert.equal(await evalJs('document.activeElement?.dataset?.part'), 'attach-action-camera');
    await pressKey('ArrowLeft');
    assert.equal(await evalJs('document.activeElement?.dataset?.part'), 'attach-action-file');
    await pressKey('Home');
    assert.equal(await evalJs('document.activeElement?.dataset?.blobId'), stale.id);
    await pressKey('ArrowRight');
    assert.equal(await evalJs('document.activeElement?.dataset?.blobId'), firstId);

    // 1-tap recent attach closes tray at 0ms and stages chip; re-open shows selected state; tap again toggles off.
    const tapped = (await evalJs(`(() => {
      document.querySelector('[data-part="attach-recent"][data-blob-id="${firstId}"]').click();
      return {
        expanded: document.querySelector('[data-part="attach"]').getAttribute('aria-expanded'),
        chips: document.querySelectorAll('[data-part="attachment-chip"]').length,
      };
    })()`)) as { expanded: string | null; chips: number };
    assert.equal(tapped.expanded, 'false', 'recent tap closes tray at 0ms');
    assert.equal(tapped.chips, 1, 'recent tap mounts optimistic chip at 0ms');
    await waitFor(
      `document.querySelector('[data-part="attachment-chip"][data-blob-id="${firstId}"]')?.dataset.state === 'ready'`,
      'recent chip verified ready',
    );

    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'reopen tray for toggle');
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${firstId}"]')?.dataset.hasMedia === 'true'`,
      'selected thumb ready',
    );
    const selState = (await evalJs(`(() => {
      const t = document.querySelector('[data-part="attach-recent"][data-blob-id="${firstId}"]');
      return { selected: t.dataset.selected, pressed: t.getAttribute('aria-pressed') };
    })()`)) as { selected: string; pressed: string | null };
    assert.deepEqual(selState, { selected: 'true', pressed: 'true' });
    await maybeShot('attach_1440x900_tray_selected.png');

    const topAfterChipRemove = (await evalJs(`(() => {
      document.querySelector('[data-part="attach-recent"][data-blob-id="${firstId}"]').click();
      return document.querySelector('[data-part="attach-picker"]').style.top;
    })()`)) as string;
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 0', 'toggle removes chip');
    assert.equal(
      await evalJs(`document.querySelector('[data-part="attach-recent"][data-blob-id="${firstId}"]').getAttribute('aria-pressed')`),
      'false',
    );

    // Canceling native File/Camera/Video pickers leaves draft and tray intact.
    await evalJs(`(() => {
      for (const part of ['attach-file-input', 'attach-camera-input', 'attach-video-input']) {
        document.querySelector('[data-part="' + part + '"]').dispatchEvent(new Event('cancel'));
      }
    })()`);
    assert.equal(await evalJs('window.__wb.omnibox.getDraftValue()'), 'Keep this draft');

    // Verify File/Camera/Video buttons: direct showOpenFilePicker (cancel, re-entrancy, draft pinning,
    // partial getFile() error, policy-block fallback + sticky bypass) and synchronous <input type="file"> fallback.
    assert.equal(await evalJs('typeof window.showOpenFilePicker'), 'function', 'Chromium exposes showOpenFilePicker in secure context');
    await evalJs(`(() => {
      window.__origShowOpenFilePicker = Object.getOwnPropertyDescriptor(window, 'showOpenFilePicker');
      window.__origUserActivation = Object.getOwnPropertyDescriptor(navigator, 'userActivation');
      window.__fileInputClicks = 0;
      window.__onFileInputClick = (e) => { e.preventDefault(); window.__fileInputClicks += 1; };
      document.querySelector('[data-part="attach-file-input"]').addEventListener('click', window.__onFileInputClick);
    })()`);
    try {
      // (a) Unavailable showOpenFilePicker -> synchronous <input type="file"> fallback for File, plus Camera/Video.
      const clickedInputs = (await evalJs(`(() => {
        Object.defineProperty(window, 'showOpenFilePicker', { value: undefined, configurable: true, writable: true });
        const seen = [];
        for (const [btnPart, inpPart] of [
          ['attach-action-file', 'attach-file-input'],
          ['attach-action-camera', 'attach-camera-input'],
          ['attach-action-video', 'attach-video-input'],
        ]) {
          const inp = document.querySelector('[data-part="' + inpPart + '"]');
          const onClick = (e) => { e.preventDefault(); seen.push(inpPart); };
          inp.addEventListener('click', onClick, { once: true });
          document.querySelector('[data-part="' + btnPart + '"]').click();
        }
        return seen;
      })()`)) as string[];
      assert.deepEqual(clickedInputs, ['attach-file-input', 'attach-camera-input', 'attach-video-input']);

      // (b) Direct showOpenFilePicker cancel (AbortError) keeps tray open + draft intact and never clicks fallback input.
      await evalJs(`(() => {
        window.__fileInputClicks = 0;
        window.__pickerCalls = [];
        Object.defineProperty(window, 'showOpenFilePicker', {
          configurable: true,
          writable: true,
          value: async (opts) => {
            window.__pickerCalls.push(opts);
            throw new DOMException('The user aborted a request.', 'AbortError');
          },
        });
      })()`);
      await clickSelector('[data-part="attach-action-file"]');
      await waitFor('window.__pickerCalls.length === 1', 'showOpenFilePicker invoked on cancel test');
      await new Promise((r) => setTimeout(r, 40));
      assert.deepEqual(await evalJs('window.__pickerCalls'), [{ multiple: true }]);
      assert.equal(await evalJs('window.__fileInputClicks'), 0, 'AbortError must not trigger fallback input');
      assert.equal(await evalJs('document.querySelector(\'[data-part="attach-picker"]\').dataset.view'), 'tray');
      assert.equal(await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden'), false);
      assert.equal(await evalJs('document.querySelector(\'[data-part="attach-picker"]\').style.top'), topAfterChipRemove, 'tray repositions synchronously on chip removal without delayed shift');
      assert.equal(await evalJs('window.__wb.omnibox.getDraftValue()'), 'Keep this draft');

      // (c) Source-view unfiltered "Upload from device" also routes through showOpenFilePicker.
      await openFsSource();
      await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "source"', 'fs source open for uploadBtn');
      await clickSelector('[data-part="attach-upload"]');
      await waitFor('window.__pickerCalls.length === 2', 'uploadBtn calls showOpenFilePicker');
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(await evalJs('window.__fileInputClicks'), 0, 'uploadBtn AbortError must not trigger fallback input');
      await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
      await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
      await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'back to tray after uploadBtn');

      // (d) Double-tap re-entrancy guard, click-time draft pinning, and partial handle.getFile() failure.
      await evalJs(`(() => {
        window.__pickerCalls = [];
        window.__resolvePicker = null;
        Object.defineProperty(window, 'showOpenFilePicker', {
          configurable: true,
          writable: true,
          value: (opts) => {
            window.__pickerCalls.push(opts);
            return new Promise((r) => { window.__resolvePicker = r; });
          },
        });
        window.__wb.setParams({ thread: 'msg-pick' });
      })()`);
      await clickSelector('[data-part="attach-action-file"]');
      await clickSelector('[data-part="attach-action-file"]');
      await waitFor('typeof window.__resolvePicker === "function"', 'pending showOpenFilePicker');
      assert.equal(await evalJs('window.__pickerCalls.length'), 1, 'concurrent tap ignored while picker is open');
      await evalJs(`(() => {
        window.__wb.setParams({ thread: '' });
        window.__resolvePicker([
          { name: 'picked_direct.txt', getFile: async () => new File(['direct'], 'picked_direct.txt', { type: 'text/plain' }) },
          { name: 'missing.pdf', getFile: async () => { throw new DOMException('File missing', 'NotFoundError'); } },
        ]);
      })()`);
      await waitUntil(() => uploadedBlobNames.includes('picked_direct.txt'), 'picked_direct.txt uploaded');
      await waitFor('document.body.textContent.includes("missing.pdf")', 'partial getFile failure toast shown');
      assert.equal(await evalJs('window.__fileInputClicks'), 0, 'partial getFile failure must not reopen fallback input');
      assert.equal(await evalJs('document.querySelectorAll(\'[data-part="attachment-chip"]\').length'), 0, 'did not leak into omni draft');
      await evalJs('window.__wb.setParams({ thread: "msg-pick" })');
      await waitFor(
        'document.querySelector(\'[data-part="attachment-chip"] .imp-wb-attach-chip-label\')?.textContent === "picked_direct.txt"',
        'picked_direct.txt pinned to msg-pick draft',
      );
      await clearAllChips();
      await evalJs('window.__wb.setParams({ thread: "" })');
      assert.equal(await evalJs('window.__wb.omnibox.getDraftValue()'), 'Keep this draft');

      // (e) Policy block (NotAllowedError) with expired activation shows inline retry message and sticks to fallback on next tap.
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'reopen tray for policy block');
      await evalJs(`(() => {
        window.__pickerCalls = [];
        window.__fileInputClicks = 0;
        window.__fakeActivation = { isActive: true, hasBeenActive: true };
        Object.defineProperty(navigator, 'userActivation', { get: () => window.__fakeActivation, configurable: true });
        Object.defineProperty(window, 'showOpenFilePicker', {
          configurable: true,
          writable: true,
          value: async (opts) => {
            window.__pickerCalls.push(opts);
            window.__fakeActivation.isActive = false;
            throw new DOMException('Blocked by policy', 'NotAllowedError');
          },
        });
      })()`);
      await clickSelector('[data-part="attach-action-file"]');
      await waitFor(
        'document.querySelector(\'[data-part="attach-error"]\')?.dataset.errorReason === "activation_expired"',
        'inline retry error shown when activation expired after policy block',
      );
      assert.equal(await evalJs('window.__fileInputClicks'), 0);
      await evalJs('window.__fakeActivation.isActive = true');
      await clickSelector('[data-part="attach-action-file"]');
      await waitFor('window.__fileInputClicks === 1', 'next tap uses fallback input directly');
      assert.equal(await evalJs('window.__pickerCalls.length'), 1, 'sticky bypass skips blocked showOpenFilePicker');
      assert.equal(await evalJs('document.querySelector(\'[data-part="attach-error"]\').hidden'), true, 'retry clears error');
    } finally {
      await evalJs(`(() => {
        document.querySelector('[data-part="attach-file-input"]')?.removeEventListener('click', window.__onFileInputClick);
        if (window.__origShowOpenFilePicker) Object.defineProperty(window, 'showOpenFilePicker', window.__origShowOpenFilePicker);
        else delete window.showOpenFilePicker;
        if (window.__origUserActivation) Object.defineProperty(navigator, 'userActivation', window.__origUserActivation);
        else delete navigator.userActivation;
        delete window.__origShowOpenFilePicker;
        delete window.__origUserActivation;
        delete window.__fakeActivation;
        delete window.__fileInputClicks;
        delete window.__onFileInputClick;
        delete window.__pickerCalls;
        delete window.__resolvePicker;
      })()`);
    }

    // Delete stale blob from server while tray is open -> tapping removes chip, shows error hint, and prunes tile.
    mockBlobs.delete(stale.id);
    mockRecentIds = mockRecentIds.filter((id) => id !== stale.id);
    await evalJs(`document.querySelector('[data-part="attach-recent"][data-blob-id="${stale.id}"]').click()`);
    await waitFor(
      'document.querySelector(\'[data-part="command-hint"]\')?.textContent?.includes("no longer available")',
      'stale blob error hint',
    );
    assert.equal(await evalJs('document.querySelectorAll(\'[data-part="attachment-chip"]\').length'), 0);
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'reopen after prune');
    assert.equal(
      await evalJs(`document.querySelector('[data-part="attach-recent"][data-blob-id="${stale.id}"]') === null`),
      true,
      'stale recent pruned immediately',
    );

    // Outside tap inside the main pane (clear of the left nav rail) dismisses without clearing draft.
    const outsidePt = (await evalJs(`(() => {
      const r = document.querySelector('[data-slot="main"]').getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + 80) };
    })()`)) as { x: number; y: number };
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: outsidePt.x, y: outsidePt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: outsidePt.x, y: outsidePt.y, button: 'left', clickCount: 1 });
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'outside tap closes tray');
    assert.equal(await evalJs('window.__wb.omnibox.getDraftValue()'), 'Keep this draft');

    // View switch dismisses without clearing draft.
    assert.notEqual(await evalJs('document.getElementById("shell")?.dataset.view'), 'agents');
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('!document.querySelector(\'[data-part="attach-picker"]\').hidden', 'open before view switch');
    await evalJs('window.__wb.navigateView("agents")');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'view switch closes tray');
    await evalJs('window.__wb.navigateView("quota")');
    assert.equal(await evalJs('window.__wb.omnibox.getDraftValue()'), 'Keep this draft');
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    // Clearing emulated prefers-reduced-motion triggers theme.ts to reset data-motion when motionScale='system'.
    await evalJs('new Promise((r) => requestAnimationFrame(() => { document.documentElement.dataset.motion = "reduce"; r(); }))');
  });

  it('6. stages files/camera/video/paste/drop at 0ms with concurrency=3, keyed DOM, abort, retry, send-when-ready, and draft pinning', async () => {
    await setViewport(1440, 900, 1, false);
    await evalJs('document.documentElement.dataset.motion = "reduce"; window.__resetBlobFetchPeak();');
    const f1 = join(tmpDir, 'c1.png');
    const f2 = join(tmpDir, 'c2.txt');
    const f3 = join(tmpDir, 'c3.txt');
    const f4 = join(tmpDir, 'c4.txt');
    writeFileSync(f1, makeSolidPng(180, 60, 140, 16));
    writeFileSync(f2, 'cancel-me');
    writeFileSync(f3, 'fail-once-then-retry');
    writeFileSync(f4, 'fourth-queued');

    holdBlobUploads = true;
    peakBlobUploads = 0;
    abortedBlobUploads.length = 0;
    heldUploads.length = 0;
    failBlobOnce.add('c3.txt');

    // Open tray, pick 4 files -> tray closes at 0ms, all 4 chips appear immediately while uploads are held.
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'open tray for batch');
    await setInputFiles('[data-part="attach-file-input"]', [f1, f2, f3, f4]);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 4', '4 optimistic chips');
    const optState = (await evalJs(`(() => {
      const chips = Array.from(document.querySelectorAll('[data-part="attachment-chip"]'));
      window.__chip1 = chips[0];
      window.__chip1Img = chips[0].querySelector('img');
      window.__chip1Src = window.__chip1Img?.getAttribute('src') ?? '';
      return {
        pickerHidden: document.querySelector('[data-part="attach-picker"]').hidden,
        pickerState: document.querySelector('[data-part="attach-picker"]').dataset.state,
        expanded: document.querySelector('[data-part="attach"]').getAttribute('aria-expanded'),
        states: chips.map((c) => c.dataset.state),
        names: chips.map((c) => c.querySelector('.imp-wb-attach-chip-label').textContent),
        imgSrc: window.__chip1Src,
      };
    })()`)) as {
      pickerHidden: boolean; pickerState: string | undefined; expanded: string | null;
      states: string[]; names: string[]; imgSrc: string;
    };
    assert.equal(optState.expanded, 'false', JSON.stringify(optState));
    assert.equal(optState.pickerHidden, true, JSON.stringify(optState));
    assert.deepEqual(optState.states, ['uploading', 'uploading', 'uploading', 'uploading']);
    assert.deepEqual(optState.names, ['c1.png', 'c2.txt', 'c3.txt', 'c4.txt']);
    assert.ok(optState.imgSrc.startsWith('blob:'), 'instant local objectURL thumbnail on c1.png');

    // Bounded concurrency: exactly 3 in flight, 4th waits.
    await waitUntil(() => heldUploads.length === 3, '3 concurrent uploads started');
    await new Promise((r) => setTimeout(r, 120));
    assert.equal(heldUploads.length, 3, '4th upload must wait behind concurrency cap 3');
    assert.equal(peakBlobUploads, 3);
    assert.deepEqual(await evalJs('window.__blobFetches()'), { active: 3, peak: 3 });

    // Abort c2.txt mid-upload -> chip disappears, request aborts, c4.txt starts immediately, c1 DOM untouched.
    await evalJs('document.querySelector(\'[aria-label="Cancel c2.txt"]\').click()');
    assert.equal(await evalJs('document.querySelectorAll(\'[data-part="attachment-chip"]\').length'), 3);
    await waitUntil(() => abortedBlobUploads.includes('c2.txt'), 'c2.txt aborted on server');
    await waitUntil(() => heldUploads.some((u) => u.filename === 'c4.txt'), 'c4.txt started after abort');
    assert.equal(activeBlobUploads, 3);
    assert.deepEqual(await evalJs('window.__blobFetches()'), { active: 3, peak: 3 });

    // Release c4 before c1 (out of order) + c3 (fails 422 once) -> insertion order & c1 chip/img identity preserved.
    heldUploads.find((u) => u.filename === 'c4.txt')!.release();
    heldUploads.find((u) => u.filename === 'c3.txt')!.release();
    heldUploads.find((u) => u.filename === 'c1.png')!.release();
    await waitFor(
      'document.querySelectorAll(\'[data-part="attachment-chip"][data-state="ready"]\').length === 2 && document.querySelectorAll(\'[data-part="attachment-chip"][data-state="failed"]\').length === 1',
      'c1/c4 ready and c3 failed',
    );
    const preserved = (await evalJs(`(() => {
      const chips = Array.from(document.querySelectorAll('[data-part="attachment-chip"]'));
      return {
        names: chips.map((c) => c.querySelector('.imp-wb-attach-chip-label').textContent),
        sameChip: chips[0] === window.__chip1,
        sameImg: chips[0].querySelector('img') === window.__chip1Img,
        sameSrc: chips[0].querySelector('img')?.getAttribute('src') === window.__chip1Src,
        retryVisible: !document.querySelector('[aria-label="Retry c3.txt"]')?.hidden,
      };
    })()`)) as { names: string[]; sameChip: boolean; sameImg: boolean; sameSrc: boolean; retryVisible: boolean };
    assert.deepEqual(preserved.names, ['c1.png', 'c3.txt', 'c4.txt']);
    assert.equal(preserved.sameChip, true, 'chip DOM node preserved across uploading -> ready');
    assert.equal(preserved.sameImg, true, 'img DOM node preserved with zero re-decode');
    assert.equal(preserved.sameSrc, true, 'local blob: URL preserved across uploading -> ready');
    assert.equal(preserved.retryVisible, true);

    // 1-tap retry on c3.txt retains File; test send-when-ready cancel and then auto-flush.
    heldUploads.length = 0;
    await evalJs('document.querySelector(\'[aria-label="Retry c3.txt"]\').click()');
    await waitUntil(() => heldUploads.some((u) => u.filename === 'c3.txt'), 'c3.txt retry started');
    const repliesBefore = replies.length;
    await evalJs('document.querySelector(\'[data-part="send"]\').click()');
    await waitFor('!document.querySelector(\'[data-part="send-pending"]\').hidden', 'send-pending banner visible');
    assert.equal(replies.length, repliesBefore, 'does not send prematurely while uploading');
    await evalJs('document.querySelector(\'[data-part="send-pending-cancel"]\').click()');
    await waitFor('document.querySelector(\'[data-part="send-pending"]\').hidden', 'send-pending canceled');
    assert.equal(await evalJs('window.__wb.omnibox.getDraftValue()'), 'Keep this draft');

    // Re-arm send-when-ready and release c3.txt -> auto-sends with all 3 attachments and clears draft.
    await evalJs('document.querySelector(\'[data-part="send"]\').click()');
    await waitFor('!document.querySelector(\'[data-part="send-pending"]\').hidden', 'send-pending re-armed');
    holdBlobUploads = false;
    while (heldUploads.length > 0) heldUploads.shift()!.release();
    await waitUntil(() => replies.length === repliesBefore + 1, 'auto-sent after c3.txt completed');
    const autoBody = String(replies[replies.length - 1]!['body'] ?? '');
    assert.ok(autoBody.includes('Keep this draft') && autoBody.includes('c1.png') && autoBody.includes('c3.txt') && autoBody.includes('c4.txt'), autoBody);
    assert.ok(!autoBody.includes('c2.txt'), 'canceled file must not be sent');
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 0', 'chips cleared after auto-send');
    assert.equal(await evalJs('window.__wb.omnibox.getDraftValue()'), '');

    // Camera & video inputs + synchronous paste/drop + >2 MiB photo upload.
    const camFile = join(tmpDir, 'cam_big.jpg');
    writeFileSync(camFile, Buffer.alloc(2 * 1024 * 1024 + 4096, 0x42));
    const vidFile = join(tmpDir, 'rec.mp4');
    writeFileSync(vidFile, Buffer.from('video-capture-bytes'));
    await setInputFiles('[data-part="attach-camera-input"]', [camFile]);
    await setInputFiles('[data-part="attach-video-input"]', [vidFile]);
    const syncPasteDrop = (await evalJs(`(() => {
      const inp = document.querySelector('#workbench-omnibox').inputElement;
      const dt1 = new DataTransfer();
      dt1.items.add(new File(['pasted'], 'pasted.txt', { type: 'text/plain' }));
      inp.dispatchEvent(new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: dt1 }));
      const afterPaste = document.querySelectorAll('[data-part="attachment-chip"]').length;
      const dt2 = new DataTransfer();
      dt2.items.add(new File(['dropped'], 'dropped.txt', { type: 'text/plain' }));
      document.querySelector('.imp-wb-omnibox').dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt2 }));
      const afterDrop = document.querySelectorAll('[data-part="attachment-chip"]').length;
      return { afterPaste, afterDrop };
    })()`)) as { afterPaste: number; afterDrop: number };
    assert.equal(syncPasteDrop.afterPaste, 3);
    assert.equal(syncPasteDrop.afterDrop, 4);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"][data-state="ready"]\').length === 4', 'camera/video/paste/drop ready');
    assert.ok(uploadedBlobNames.includes('cam_big.jpg') && uploadedBlobNames.includes('rec.mp4'));
    await clearAllChips();

    // Draft-switch pinning: start upload on thread t-1, switch to omni before it completes.
    holdBlobUploads = true;
    heldUploads.length = 0;
    await evalJs('window.__wb.setParams({ view: "chat", thread: "msg-t1" })');
    const pinFile = join(tmpDir, 'pinned_t1.txt');
    writeFileSync(pinFile, 'belongs-to-t1');
    await setInputFiles('[data-part="attach-file-input"]', [pinFile]);
    await waitUntil(() => heldUploads.some((u) => u.filename === 'pinned_t1.txt'), 'pinned_t1 upload started');
    await evalJs('window.__wb.setParams({ thread: "" })');
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 0', 'omni has 0 chips');
    holdBlobUploads = false;
    while (heldUploads.length > 0) heldUploads.shift()!.release();
    await waitUntil(() => uploadedBlobNames.includes('pinned_t1.txt'), 'pinned_t1 finished');
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(await evalJs('document.querySelectorAll(\'[data-part="attachment-chip"]\').length'), 0, 'did not leak into omni');
    await evalJs('window.__wb.setParams({ thread: "msg-t1" })');
    await waitFor(
      'document.querySelector(\'[data-part="attachment-chip"] .imp-wb-attach-chip-label\')?.textContent === "pinned_t1.txt"',
      'pinned_t1 landed on thread draft',
    );
    await clearAllChips();
    await evalJs('window.__wb.setParams({ thread: "" })');
    await evalJs('delete window.__chip1; delete window.__chip1Img; delete window.__chip1Src;');
  });

  it('7. keeps local File/Camera/Video staging working offline, gates remote sources/recents, enforces max-16, wipes on signOut, and leaks 0 objectURLs', async () => {
    holdBlobUploads = false;
    while (heldUploads.length > 0) heldUploads.shift()!.release();
    failBlobOnce.clear();
    await evalJs('window.__wb.setParams({ thread: "" })');
    await clearAllChips();
    await setViewport(443, 862, 2, true);
    const uncached = seedBlob('remote_only.txt', 'text/plain', Buffer.from('never-cached-locally'), Date.now() + 5000);
    // Refresh tray once online so remote_only.txt enters snap:recent_attachments without caching its blob.
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor(`document.querySelector('[data-part="attach-recent"][data-blob-id="${uncached.id}"]') !== null`, 'uncached recent listed');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before offline');

    // Enforce MAX_DRAFT_ATTACHMENTS = 16 and non-overlapping >=44px coarse-pointer chip remove targets.
    await evalJs(`(() => {
      const dt = new DataTransfer();
      for (let i = 0; i < 2; i++) {
        dt.items.add(new File(['long-' + i], 'very_long_architecture_design_spec_' + i + '.txt', { type: 'text/plain' }));
      }
      for (let i = 2; i < 18; i++) dt.items.add(new File(['n' + i], 'cap_' + i + '.txt', { type: 'text/plain' }));
      document.querySelector('.imp-wb-omnibox').dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }));
    })()`);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"][data-state="ready"]\').length === 16', 'capped at 16 chips');
    assert.equal(await evalJs('document.querySelectorAll(\'[data-part="attachment-chip"]\').length'), 16);
    const chipHits = (await evalJs(`(() => {
      const files = document.querySelector('.imp-wb-omnibox-files');
      const fr = files.getBoundingClientRect();
      const rms = Array.from(document.querySelectorAll('[data-part="attachment-remove"]'));
      const rects = rms.map((b) => ({ b, label: b.getAttribute('aria-label'), r: b.getBoundingClientRect() }));
      const overlaps = [];
      for (let i = 0; i < rects.length; i++) {
        for (let j = i + 1; j < rects.length; j++) {
          const a = rects[i].r, c = rects[j].r;
          if (a.left < c.right - 0.5 && a.right > c.left + 0.5 && a.top < c.bottom - 0.5 && a.bottom > c.top + 0.5) {
            overlaps.push([rects[i].label, rects[j].label]);
          }
        }
      }
      const hits = rects
        .filter(({ r }) => r.top >= fr.top - 1 && r.bottom <= fr.bottom + 1)
        .map(({ b, label, r }) => {
          const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          return { label, w: r.width, h: r.height, hitSelf: hit === b, hitLabel: hit?.getAttribute('aria-label') ?? null };
        });
      const r0 = rects[0].r;
      const hit0 = document.elementFromPoint(r0.left + r0.width / 2, r0.top + r0.height / 2);
      const barHits = ['attach', 'mic', 'send'].map((part) => {
        const el = document.querySelector('[data-part="' + part + '"]');
        const r = el.getBoundingClientRect();
        const hit = document.elementFromPoint(r.left + r.width / 2, r.bottom - 4);
        return { part, ok: hit?.closest('[data-part="' + part + '"]') === el };
      });
      return {
        filesH: fr.height,
        overlaps,
        hits,
        hit0Label: hit0?.getAttribute('aria-label') ?? null,
        barHits,
        scrollW: document.documentElement.scrollWidth,
        innerW: window.innerWidth,
      };
    })()`)) as {
      filesH: number;
      overlaps: Array<[string | null, string | null]>;
      hits: Array<{ label: string | null; w: number; h: number; hitSelf: boolean; hitLabel: string | null }>;
      hit0Label: string | null;
      barHits: Array<{ part: string; ok: boolean }>;
      scrollW: number;
      innerW: number;
    };
    assert.equal(chipHits.hit0Label, 'Remove very_long_architecture_design_spec_0.txt', JSON.stringify(chipHits));
    assert.deepEqual(chipHits.overlaps, [], `overlapping chip remove hit targets: ${JSON.stringify(chipHits.overlaps)}`);
    assert.ok(chipHits.hits.length >= 2, `expected >=2 visible chip remove targets: ${JSON.stringify(chipHits)}`);
    for (const h of chipHits.hits) {
      assert.ok(h.w >= 44 && h.h >= 44, `chip remove <44px: ${JSON.stringify(h)}`);
      assert.equal(h.hitSelf, true, `chip remove occluded: ${JSON.stringify(h)}`);
    }
    for (const bh of chipHits.barHits) {
      assert.equal(bh.ok, true, `omnibox ${bh.part} occluded by chip hit target`);
    }
    assert.ok(chipHits.filesH <= 144, `16-chip strip too tall on mobile: ${chipHits.filesH}`);
    assert.ok(chipHits.scrollW <= chipHits.innerW, `16-chip overflow: ${chipHits.scrollW} > ${chipHits.innerW}`);
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor(`document.querySelector('[data-part="attach-recent"][data-blob-id="${uncached.id}"]') !== null`, 'tray open at cap');
    await evalJs(`document.querySelector('[data-part="attach-recent"][data-blob-id="${uncached.id}"]').click()`);
    await waitFor('document.querySelector(\'[data-part="attach-error"]\')?.dataset.errorReason === "max_attachments"', 'max_attachments inline error');
    await pressKey('Escape');
    await clearAllChips();

    // Go offline: paperclip stays enabled, uncached recent & browse-only source are gated, zero remote calls.
    await evalJs('window.__wb.setOnline(false)');
    await new Promise((r) => setTimeout(r, 80));
    const callsBefore = remoteAttachmentCalls;
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'offline tray open');
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${uncached.id}"]')?.disabled === true`,
      'uncached recent disabled offline',
    );
    const offTray = (await evalJs(`(() => ({
      attachDisabled: document.querySelector('[data-part="attach"]').disabled,
      uncachedTitle: document.querySelector('[data-part="attach-recent"][data-blob-id="${uncached.id}"]').title,
      fileDisabled: document.querySelector('[data-part="attach-action-file"]').disabled,
      camDisabled: document.querySelector('[data-part="attach-action-camera"]').disabled,
      vidDisabled: document.querySelector('[data-part="attach-action-video"]').disabled,
    }))()`)) as {
      attachDisabled: boolean; uncachedTitle: string;
      fileDisabled: boolean; camDisabled: boolean; vidDisabled: boolean;
    };
    assert.equal(offTray.attachDisabled, false);
    assert.equal(offTray.uncachedTitle, 'Unavailable offline');
    assert.equal(offTray.fileDisabled, false);
    assert.equal(offTray.camDisabled, false);
    assert.equal(offTray.vidDisabled, false);

    // Source menu gates browse-only notes:snippets; fs:files shows Unavailable offline without hitting network.
    await evalJs('document.querySelector(\'[data-part="attach-action-sources"]\').click()');
    await waitFor('document.querySelector(\'[data-source-key="notes:snippets"]\') !== null', 'offline source menu');
    const notesOff = (await evalJs(`(() => {
      const n = document.querySelector('[data-source-key="notes:snippets"]');
      return { disabled: n.disabled, title: n.title };
    })()`)) as { disabled: boolean; title: string };
    assert.deepEqual(notesOff, { disabled: true, title: 'Unavailable offline' });
    await evalJs('document.querySelector(\'[data-source-key="fs:files"]\').click()');
    await waitFor(
      'document.querySelector(\'[data-part="attach-empty"]\')?.textContent === "Unavailable offline"',
      'fs browse gated offline',
    );
    await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
    await evalJs('document.querySelector(\'[data-part="attach-back"]\').click()');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "tray"', 'back to offline tray');

    // Local camera file stages offline into IDB + blob.upload outbox with 0 network calls.
    const offFile = join(tmpDir, 'offline_shot.png');
    const offBytes = makeSolidPng(90, 90, 210, 16);
    writeFileSync(offFile, offBytes);
    await setInputFiles('[data-part="attach-camera-input"]', [offFile]);
    await waitFor(
      `document.querySelector('[data-part="attachment-chip"][data-blob-id="${sha256Hex(offBytes)}"]')?.dataset.state === 'ready'`,
      'offline camera photo staged',
    );
    assert.equal(remoteAttachmentCalls, callsBefore, 'zero remote attachment/blob calls while offline');

    // Also verify snap:recent_attachments is populated, then wiped on signOut (purgeInstance), with 0 leaked objectURLs.
    const snapBefore = await evalJs('window.__wb.offlineCache.getPage(window.__wbMod.RECENT_ATTACHMENTS_SNAP_KEY).then(Boolean)');
    assert.equal(snapBefore, true);
    await clearAllChips();
    const urlsBeforeSignOut = (await evalJs('window.__objUrls()')) as { live: number; created: number };
    assert.ok(urlsBeforeSignOut.created > 0, 'expected objectURLs to have been exercised');
    assert.ok(urlsBeforeSignOut.live <= 12, `warm preview LRU exceeded cap: ${JSON.stringify(urlsBeforeSignOut)}`);
    const urlsAfterMemWarn = (await evalJs('(() => { window.__wb.offlineCache.handleMemoryWarning(); return window.__objUrls(); })()')) as { live: number; created: number };
    assert.equal(urlsAfterMemWarn.live, 0, `leaked objectURLs after close/clear + memory warning: ${JSON.stringify(urlsAfterMemWarn)}`);

    await evalJs('window.__wb.signOut({ navigate: false })');
    const afterSignOut = (await evalJs(`(async () => {
      const dbs = typeof indexedDB.databases === 'function' ? await indexedDB.databases() : [];
      return {
        impDbs: dbs.map((d) => d.name || '').filter((n) => n.startsWith('imp-ui-v2:default:')),
        urls: window.__objUrls(),
      };
    })()`)) as { impDbs: string[]; urls: { live: number; created: number } };
    assert.deepEqual(afterSignOut.impDbs, [], 'purgeInstance wiped default instance IDB including cached recents');
    assert.equal(afterSignOut.urls.live, 0, 'zero leaked objectURLs after signOut');
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
  });

  it('8. renders warm tray on frame 0 with ?w=320 thumbs, 0-refetch LRU, ETag/304, bounded video, gated prefetch, and <=100ms wipes', async () => {
    mockBlobs.clear();
    mockRecentIds = [];
    extraRecentPayloads = [];
    activeSources = [FS_SOURCE];
    disabledPlugins = [];
    activeStoreUid = 'cdp-store-fast-1';
    const ts = 1_800_000_000_000;
    const bigFull = makePaddedPng(30, 120, 210, 48, 256 * 1024);
    const bigThumb = makeSolidPng(30, 120, 210, 24);
    const bigImg = seedBlob('hero.png', 'image/png', bigFull, ts + 600, {
      width: 1440,
      height: 900,
      thumb320: bigThumb,
    });
    const smallImg = seedBlob('tiny.png', 'image/png', makeSolidPng(200, 80, 40, 20), ts + 500, {
      width: 20,
      height: 20,
    });
    const hugeVid = seedBlob('movie.mp4', 'video/mp4', Buffer.alloc(600 * 1024, 0x55), ts + 400);
    const smallVidA = seedBlob('a.mp4', 'video/mp4', Buffer.from('tiny-vid-a'), ts + 300);
    const smallVidB = seedBlob('b.mp4', 'video/mp4', Buffer.from('tiny-vid-b'), ts + 200);

    const navigateFresh = async (query: string): Promise<void> => {
      await cdp.send('Page.navigate', { url: `${baseUrl}/${query}` });
      await waitFor('window.__ready === true && !document.querySelector(\'[data-part="attach"]\')?.hidden', `ready ${query}`);
    };

    // (a) P2-idle and pointerdown prefetch stay suppressed under saveData and 2g.
    await setViewport(1440, 900, 1, false);
    for (const mode of ['saveData', '2g']) {
      recentRequests = 0;
      blobRequests.length = 0;
      await navigateFresh(`?conn=${mode}`);
      await new Promise((r) => setTimeout(r, 300));
      await evalJs(`document.querySelector('[data-part="attach"]').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'touch' }))`);
      await new Promise((r) => setTimeout(r, 80));
      assert.equal(recentRequests, 0, `expected 0 speculative recent prefetches on ${mode}`);
      assert.equal(blobRequests.length, 0, `expected 0 speculative blob prefetches on ${mode}`);
    }

    // (b) On 4g, P2-idle warms recents + ?w=320 thumb (never full-res hero.png, never videos).
    recentRequests = 0;
    recent200s = 0;
    recent304s = 0;
    blobRequests.length = 0;
    await navigateFresh('?conn=4g');
    await evalJs('document.documentElement.dataset.motion = "reduce"');
    await waitUntil(() => recentRequests >= 1, 'P2-idle recents prefetch');
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"]')?.dataset.hasMedia === 'true'`,
      'P2-idle warmed hero.png thumbnail',
    );
    const heroGets = blobRequests.filter((r) => r.id === bigImg.id && r.method === 'GET');
    assert.equal(heroGets.length, 1);
    assert.equal(heroGets[0]!.w, '320');
    assert.equal(heroGets[0]!.bytes, bigThumb.length);
    assert.ok(heroGets[0]!.bytes * 100 < bigFull.length, `thumb ${heroGets[0]!.bytes}B vs full ${bigFull.length}B`);
    assert.equal(
      blobRequests.filter((r) => r.id === hugeVid.id || r.id === smallVidA.id || r.id === smallVidB.id).length,
      0,
      'P2-idle must never prefetch videos',
    );
    const smallGets = blobRequests.filter((r) => r.id === smallImg.id && r.method === 'GET');
    assert.ok(smallGets.every((r) => r.w === null), 'image <= 320px skips ?w=320');

    // (c) Open tray: frame-0 warm hero.png already decoded; hugeVid (>512 KiB) gets 0 fetches;
    //     small uncached videos run with concurrency <= 1; recents revalidation gets 304.
    holdVideoGets = true;
    peakVideoGets = 0;
    const r304Before = recent304s;
    const r200Before = recent200s;
    const desktopOpen = (await evalJs(`(() => {
      const t0 = performance.now();
      document.querySelector('[data-part="attach"]').click();
      const dt = performance.now() - t0;
      const tile = document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"]');
      const img = tile?.querySelector('img');
      window.__heroImg = img;
      return {
        dt,
        tiles: document.querySelectorAll('[data-part="attach-recent"]').length,
        hasMedia: tile?.dataset.hasMedia ?? '',
        src: img?.getAttribute('src') ?? '',
        complete: Boolean(img?.complete),
      };
    })()`)) as { dt: number; tiles: number; hasMedia: string; src: string; complete: boolean };
    assert.equal(desktopOpen.tiles, 5);
    assert.equal(desktopOpen.hasMedia, 'true', 'hero.png decoded on frame 0');
    assert.equal(desktopOpen.complete, true);
    assert.ok(desktopOpen.src.startsWith('blob:'));
    await waitUntil(() => recent304s > r304Before, 'ETag/304 on /api/attachments/recent');
    assert.equal(recent200s, r200Before, 'unchanged recents served 304 without 200 body');
    await waitUntil(() => heldVideoGets.length === 1, 'first small video GET started');
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(peakVideoGets, 1, 'uncached video preview concurrency capped at 1');
    holdVideoGets = false;
    while (heldVideoGets.length > 0) heldVideoGets.shift()!();
    await waitUntil(
      () => blobRequests.filter((r) => r.id === smallVidA.id || r.id === smallVidB.id).length === 2,
      'both small video GETs finished sequentially',
    );
    assert.equal(peakVideoGets, 1);
    assert.equal(blobRequests.filter((r) => r.id === hugeVid.id).length, 0, 'huge uncached video never fetched eagerly');

    // (d) Warm close -> reopen (desktop + mobile): 0 blob re-fetches, 0 new objectURLs, same <img> element,
    //     plus 0ms pointerdown coalesces with click into 1 conditional 304.
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close warm desktop tray');
    const blobsBeforeReopen = blobRequests.length;
    const urlsBeforeReopen = (await evalJs('window.__objUrls()')) as { live: number; created: number };
    assert.ok(urlsBeforeReopen.live >= 1 && urlsBeforeReopen.live <= 12, `warm LRU live=${urlsBeforeReopen.live}`);
    const reqsBeforeTap = recentRequests;
    holdRecents = true;
    let reopenDesktop: { dt: number; sameImg: boolean; src: string; urls: { live: number; created: number } };
    try {
      await evalJs(`document.querySelector('[data-part="attach"]').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'touch' }))`);
      await waitUntil(() => recentRequests === reqsBeforeTap + 1, '0ms pointerdown fired recents refresh');
      reopenDesktop = (await evalJs(`(() => {
        const t0 = performance.now();
        document.querySelector('[data-part="attach"]').click();
        const dt = performance.now() - t0;
        const img = document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"] img');
        return { dt, sameImg: img === window.__heroImg, src: img?.getAttribute('src') ?? '', urls: window.__objUrls() };
      })()`)) as { dt: number; sameImg: boolean; src: string; urls: { live: number; created: number } };
    } finally {
      holdRecents = false;
      while (heldRecents.length > 0) heldRecents.shift()!();
    }
    assert.equal(reopenDesktop.sameImg, true, 'warm <img> element preserved across close/reopen');
    assert.equal(reopenDesktop.src, desktopOpen.src, 'warm blob: URL preserved across close/reopen');
    assert.equal(reopenDesktop.urls.created, urlsBeforeReopen.created, '0 new objectURLs on warm reopen');
    assert.ok(reopenDesktop.dt <= 16, `desktop warm reopen ${reopenDesktop.dt.toFixed(2)}ms > 16ms`);
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(recentRequests, reqsBeforeTap + 1, 'pointerdown + click coalesced into 1 recents request');
    assert.equal(blobRequests.length, blobsBeforeReopen, '0 blob re-fetches on warm close->reopen');

    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before mobile reopen');
    await setViewport(443, 862, 2, true);
    const reopenMobile = (await evalJs(`(() => {
      const t0 = performance.now();
      document.querySelector('[data-part="attach"]').click();
      const dt = performance.now() - t0;
      const img = document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"] img');
      return { dt, sameImg: img === window.__heroImg, hasMedia: img?.parentElement?.dataset.hasMedia ?? '' };
    })()`)) as { dt: number; sameImg: boolean; hasMedia: string };
    assert.equal(reopenMobile.sameImg, true);
    assert.equal(reopenMobile.hasMedia, 'true');
    assert.ok(reopenMobile.dt <= 32, `mobile warm reopen ${reopenMobile.dt.toFixed(2)}ms > 32ms`);
    assert.equal(blobRequests.length, blobsBeforeReopen, '0 blob re-fetches on mobile warm reopen');

    // (e) Offline parity: thumbnail-only hero.png stays offline-disabled (full-res uncached),
    //     while full-res-cached tiny.png and offline-staged image stay enabled & attach with 0 network.
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before offline parity');
    await evalJs('window.__wb.setOnline(false)');
    await new Promise((r) => setTimeout(r, 60));
    const stagedBytes = makeSolidPng(12, 200, 120, 18);
    const stagedId = sha256Hex(stagedBytes);
    const stagedPath = join(tmpDir, 'staged_fast.png');
    writeFileSync(stagedPath, stagedBytes);
    const callsBeforeOff = remoteAttachmentCalls;
    await setInputFiles('[data-part="attach-camera-input"]', [stagedPath]);
    await waitFor(
      `document.querySelector('[data-part="attachment-chip"][data-blob-id="${stagedId}"]')?.dataset.state === 'ready'`,
      'staged image ready offline',
    );
    // Keep staged blob pinned on another draft so removing from active draft keeps it in recents for re-attach.
    await evalJs(`window.__wb.offlineCache.addBlobPin('${stagedId}', 'draft:thread:keep')`);
    await clearAllChips();
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${stagedId}"]')?.dataset.hasMedia === 'true'`,
      'staged recent preview rendered offline',
    );
    const offStates = (await evalJs(`(() => ({
      heroDisabled: document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"]')?.disabled,
      tinyDisabled: document.querySelector('[data-part="attach-recent"][data-blob-id="${smallImg.id}"]')?.disabled,
      stagedDisabled: document.querySelector('[data-part="attach-recent"][data-blob-id="${stagedId}"]')?.disabled,
    }))()`)) as { heroDisabled: boolean; tinyDisabled: boolean; stagedDisabled: boolean };
    assert.deepEqual(offStates, { heroDisabled: true, tinyDisabled: false, stagedDisabled: false });
    await evalJs(`document.querySelector('[data-part="attach-recent"][data-blob-id="${stagedId}"]').click()`);
    await waitFor(
      `document.querySelector('[data-part="attachment-chip"][data-blob-id="${stagedId}"]')?.dataset.state === 'ready'`,
      'staged recent re-attached offline',
    );
    assert.equal(remoteAttachmentCalls, callsBeforeOff, '0 network for offline staged preview + re-attach');
    await clearAllChips();
    await evalJs(`window.__wb.offlineCache.releaseBlobPin('${stagedId}', 'draft:thread:keep')`);

    // (f) Back online: selecting thumbnail-previewed hero.png verifies full-res HEAD and sends exact
    //     original blobId/name/mime/size (never thumbnail bytes or ?w=320 URL).
    await evalJs('window.__wb.setOnline(true)');
    await setViewport(1440, 900, 1, false);
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'tray closed before send');
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"]')?.disabled === false`,
      'hero.png enabled online',
    );
    const repliesBefore = replies.length;
    await evalJs(`document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"]').click()`);
    await waitFor(
      `document.querySelector('[data-part="attachment-chip"][data-blob-id="${bigImg.id}"]')?.dataset.state === 'ready'`,
      'hero.png chip verified',
    );
    assert.ok(
      blobRequests.some((r) => r.id === bigImg.id && r.method === 'HEAD' && r.w === null && r.status === 200),
      'verifyRecent issued HEAD on full-res blobId',
    );
    assert.equal(
      blobRequests.filter((r) => r.id === bigImg.id && r.method === 'GET' && r.w === null).length,
      0,
      'never downloaded full-res hero.png for tray or chip preview',
    );
    await evalJs(`(() => {
      const box = document.querySelector('#workbench-omnibox');
      box.value = 'send hero';
      box.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      document.querySelector('[data-part="send"]').click();
    })()`);
    await waitUntil(() => replies.length === repliesBefore + 1, 'hero reply sent');
    const lastSent = (await evalJs('window.__sentAttachments.at(-1)')) as Array<Record<string, unknown>>;
    assert.deepEqual(lastSent, [{
      blobId: bigImg.id,
      name: 'hero.png',
      mime: 'image/png',
      size: bigFull.length,
    }]);
    const sentBody = String(replies[replies.length - 1]!['body'] ?? '');
    assert.ok(sentBody.includes(`/api/blobs/${bigImg.id})`), `expected full-res URL in ${sentBody}`);

    // (g) Sync peekPage frame-0 hydration after resetAttachmentRecents() while network fetch is held.
    await waitFor('window.__wb.offlineCache.peekPage(window.__wbMod.RECENT_ATTACHMENTS_SNAP_KEY) !== null', 'L1 snap populated');
    holdRecents = true;
    const peekOpen = (await evalJs(`(() => {
      window.__wb.omnibox.resetAttachmentRecents();
      const cleared = document.querySelectorAll('[data-part="attach-recent"]').length;
      const t0 = performance.now();
      document.querySelector('[data-part="attach"]').click();
      return {
        cleared,
        dt: performance.now() - t0,
        tiles: document.querySelectorAll('[data-part="attach-recent"]').length,
      };
    })()`)) as { cleared: number; dt: number; tiles: number };
    assert.equal(peekOpen.cleared, 0);
    assert.ok(peekOpen.tiles >= 5, `expected sync peekPage hydration, got ${peekOpen.tiles}`);
    holdRecents = false;
    while (heldRecents.length > 0) heldRecents.shift()!();
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${bigImg.id}"]')?.dataset.hasMedia === 'true'`,
      'hero preview reloaded from IDB',
    );
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before wipes');

    // (h) Warm preview LRU cap (<= 12) + synchronous revocation on memory warning, 401,
    //     BroadcastChannel purge, store_changed SSE, and destroy() (all <= 100 ms).
    for (let i = 0; i < 14; i++) {
      seedBlob(`lru_${i}.png`, 'image/png', makeSolidPng(10 + i * 10, 60, 180, 16), ts + 1000 + i, {
        width: 800,
        height: 600,
        thumb320: makeSolidPng(10 + i * 10, 60, 180, 12),
      });
    }
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelectorAll(\'[data-part="attach-recent"][data-media-kind="image"]\').length >= 14', '14+ image tiles');
    await evalJs(`(async () => {
      const r = document.querySelector('[data-part="attach-recents"]');
      for (const frac of [0, 0.5, 1]) {
        r.scrollLeft = Math.round(r.scrollWidth * frac);
        await new Promise((res) => setTimeout(res, 60));
      }
      r.scrollLeft = 0;
    })()`);
    await waitFor('document.querySelectorAll(\'[data-part="attach-recent"][data-has-media="true"]\').length >= 16', 'all 16 image previews loaded');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close to trim warm LRU');
    const afterLruTrim = (await evalJs('window.__objUrls().live')) as number;
    assert.ok(afterLruTrim > 0 && afterLruTrim <= 12, `expected 1..12 warm previews, got ${afterLruTrim}`);

    const memWarn = (await evalJs(`(() => {
      const t0 = performance.now();
      window.__wbMod.notifyOfflineCacheMemoryWarning();
      return { dt: performance.now() - t0, live: window.__objUrls().live };
    })()`)) as { dt: number; live: number };
    assert.equal(memWarn.live, 0, 'memory warning revokes warm previews synchronously');
    assert.ok(memWarn.dt <= 100);

    // Re-warm from IDB (0 new blob GETs), then verify 401 on /api/attachments/recent wipes <= 100 ms.
    const blobsBeforeIdbWarm = blobRequests.length;
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelectorAll(\'[data-part="attach-recent"][data-has-media="true"]\').length >= 4', 're-warmed after mem warning');
    assert.equal(blobRequests.length, blobsBeforeIdbWarm, 're-warmed from IDB with 0 network');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before 401');
    failNextRecentStatus = 401;
    const wipe401 = (await evalJs(`(async () => {
      const t0 = performance.now();
      document.querySelector('[data-part="attach"]').click();
      while (performance.now() - t0 < 500) {
        if (
          window.__objUrls().live === 0
          && document.querySelectorAll('[data-part="attach-recent"]').length === 0
          && window.__wb.offlineCache.peekPage(window.__wbMod.RECENT_ATTACHMENTS_SNAP_KEY) === null
        ) break;
        await new Promise((r) => setTimeout(r, 2));
      }
      return {
        dt: performance.now() - t0,
        live: window.__objUrls().live,
        tiles: document.querySelectorAll('[data-part="attach-recent"]').length,
        peek: window.__wb.offlineCache.peekPage(window.__wbMod.RECENT_ATTACHMENTS_SNAP_KEY),
      };
    })()`)) as { dt: number; live: number; tiles: number; peek: unknown };
    assert.equal(wipe401.live, 0);
    assert.equal(wipe401.tiles, 0);
    assert.equal(wipe401.peek, null);
    assert.ok(wipe401.dt <= 100, `401 wipe took ${wipe401.dt.toFixed(2)}ms > 100ms`);
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close after 401');

    // Re-open after 401: thumbnail HTTP revalidation uses If-None-Match -> 304; then test BroadcastChannel purge.
    const thumb304Before = blobRequests.filter((r) => r.w === '320' && r.status === 304).length;
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelectorAll(\'[data-part="attach-recent"][data-has-media="true"]\').length >= 4', 'reloaded after 401');
    assert.ok(
      blobRequests.filter((r) => r.w === '320' && r.status === 304).length > thumb304Before,
      'thumbnail revalidation returned 304 via If-None-Match',
    );
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before BC purge');
    const wipeBc = (await evalJs(`(async () => {
      const part = window.__wb.offlineCache.partition;
      const t0 = performance.now();
      const bc = new BroadcastChannel('imp-ui-v2:cache-purge');
      bc.postMessage({ dbName: part.dbName, instanceId: part.instanceId });
      while (performance.now() - t0 < 500) {
        if (
          window.__objUrls().live === 0
          && document.querySelectorAll('[data-part="attach-recent"]').length === 0
          && window.__wb.offlineCache.peekPage(window.__wbMod.RECENT_ATTACHMENTS_SNAP_KEY) === null
        ) break;
        await new Promise((r) => setTimeout(r, 2));
      }
      bc.close();
      return {
        dt: performance.now() - t0,
        live: window.__objUrls().live,
        tiles: document.querySelectorAll('[data-part="attach-recent"]').length,
        peek: window.__wb.offlineCache.peekPage(window.__wbMod.RECENT_ATTACHMENTS_SNAP_KEY),
      };
    })()`)) as { dt: number; live: number; tiles: number; peek: unknown };
    assert.equal(wipeBc.live, 0);
    assert.equal(wipeBc.tiles, 0);
    assert.equal(wipeBc.peek, null);
    assert.ok(wipeBc.dt <= 100, `BroadcastChannel wipe took ${wipeBc.dt.toFixed(2)}ms > 100ms`);

    // Re-warm, then emit SSE store_changed -> revokes warm previews & clears old-store recents immediately.
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelectorAll(\'[data-part="attach-recent"][data-has-media="true"]\').length >= 4', 'reloaded before store switch');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before store switch');
    activeStoreUid = 'cdp-store-fast-2';
    mockBlobs.clear();
    mockRecentIds = [];
    const store2Img = seedBlob('store2.png', 'image/png', makeSolidPng(220, 200, 30, 20), ts + 9000, {
      width: 640,
      height: 480,
      thumb320: makeSolidPng(220, 200, 30, 12),
    });
    const resyncFrame = `event: resync\ndata: ${JSON.stringify({
      store_id: 'default',
      reason: 'store_changed',
      store_uid: activeStoreUid,
      schema_version: 1,
      head_seq: ++sseSeq,
    })}\n\n`;
    holdRecents = true;
    for (const c of sseClients) c.write(resyncFrame);
    await waitFor(
      'window.__objUrls().live === 0 && document.querySelectorAll(\'[data-part="attach-recent"]\').length === 0',
      'store_changed wiped warm previews & recents',
    );
    holdRecents = false;
    while (heldRecents.length > 0) heldRecents.shift()!();
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor(
      `document.querySelector('[data-part="attach-recent"][data-blob-id="${store2Img.id}"]')?.dataset.hasMedia === 'true'`,
      'store2 preview loaded',
    );
    assert.equal(await evalJs('document.querySelectorAll(\'[data-part="attach-recent"]\').length'), 1);

    // Shell destroy revokes all remaining warm previews synchronously.
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'close before destroy');
    const afterDestroy = (await evalJs('(() => { window.__wb.destroy(); return window.__objUrls().live; })()')) as number;
    assert.equal(afterDestroy, 0, 'destroy revokes warm previews synchronously');
    console.log(JSON.stringify({
      attachPerf: {
        thumbBytes: bigThumb.length,
        fullBytes: bigFull.length,
        desktopFirstWarmOpenMs: Number(desktopOpen.dt.toFixed(2)),
        desktopReopenMs: Number(reopenDesktop.dt.toFixed(2)),
        mobileReopenMs: Number(reopenMobile.dt.toFixed(2)),
        peekOpenMs: Number(peekOpen.dt.toFixed(2)),
        afterLruTrim,
        memWarnMs: Number(memWarn.dt.toFixed(2)),
        wipe401Ms: Number(wipe401.dt.toFixed(2)),
        wipeBcMs: Number(wipeBc.dt.toFixed(2)),
      },
    }));
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
  });

  it('9. task-408: canonical <imp-popover> attach picker round-trip, RTL/rail/safe-area clamp, bar-input dismiss & Escape ladder', async () => {
    mockBlobs.clear();
    mockRecentIds = [];
    extraRecentPayloads = [];
    activeSources = [FS_SOURCE, NOTES_SOURCE];
    disabledPlugins = [];
    activeStoreUid = 'cdp-store-t408';
    await setViewport(1440, 900, 1, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?conn=4g` });
    await waitFor('window.__ready === true && !document.querySelector(\'[data-part="attach"]\')?.hidden', 't408 ready');
    await evalJs('document.documentElement.dataset.motion = "reduce"');

    // Trusted interaction round-trip across 1440x900 (mouse), 443x862 (touch), and 375x812 (touch).
    for (const vp of [
      { w: 1440, h: 900, dpr: 1, mobile: false, tag: '1440x900' },
      { w: 443, h: 862, dpr: 2, mobile: true, tag: '443x862' },
      { w: 375, h: 812, dpr: 2, mobile: true, tag: '375x812' },
    ] as const) {
      await setViewport(vp.w, vp.h, vp.dpr, vp.mobile);
      const rt = await auditOverlayRoundtrip(cdp, {
        label: `t408-attach-${vp.tag}`,
        triggerSelector: '#workbench-omnibox [data-part="attach"]',
        overlaySelector: 'imp-popover[data-part="attach-picker"][open]',
        modality: vp.mobile ? 'touch' : 'mouse',
      });
      assert.equal(rt.ok, true, formatRoundtripReport(rt));
    }

    // LTR & RTL anchoring, rail clamping, safe-area/VK clamping, non-inert sibling file inputs, and mobile >=44px.
    for (const vp of [
      { w: 1440, h: 900, dpr: 1, mobile: false },
      { w: 375, h: 812, dpr: 2, mobile: true },
    ] as const) {
      await setViewport(vp.w, vp.h, vp.dpr, vp.mobile);
      for (const dir of ['ltr', 'rtl'] as const) {
        await evalJs(`(async () => {
          document.documentElement.dir = ${JSON.stringify(dir)};
          document.documentElement.style.setProperty('--imp-inset-left', '16px');
          document.documentElement.style.setProperty('--imp-inset-right', '16px');
          document.documentElement.style.setProperty('--imp-inset-kb', ${vp.mobile ? '"200px"' : '"0px"'});
          document.getElementById('shell')?.measure?.();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        })()`);
        await openFsSource();
        await waitFor('document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "source" && document.querySelector(\'[data-item-id="README.md"]\') !== null', `${vp.w} ${dir} source open`);
        const info = (await evalJs(`(() => {
          const p = document.querySelector('[data-part="attach-picker"]');
          const r = p.getBoundingClientRect();
          const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
          const rail = document.querySelector('#shell [data-slot="rail"][data-nav-mode="rail"]');
          let railOverlap = 0;
          if (rail && !rail.hidden) {
            const rr = rail.getBoundingClientRect();
            if (rr.width > 0 && rr.height > 0) {
              railOverlap = Math.max(0, Math.min(r.right, rr.right) - Math.max(r.left, rr.left));
            }
          }
          const inputsInert = ['attach-file-input', 'attach-camera-input', 'attach-video-input']
            .some((pt) => { const el = document.querySelector('[data-part="' + pt + '"]'); return Boolean(!el || el.inert || el.closest('[inert]')); });
          const closeR = p.querySelector('[data-part="attach-close"]').getBoundingClientRect();
          const rowR = p.querySelector('[data-part="attach-item"]').getBoundingClientRect();
          const upR = p.querySelector('[data-part="attach-upload"]').getBoundingClientRect();
          const aR = document.querySelector('#workbench-omnibox [data-part="attach"]').getBoundingClientRect();
          const iR = document.querySelector('#workbench-omnibox [data-part="input"]').getBoundingClientRect();
          const mR = document.querySelector('#workbench-omnibox [data-part="mic"]').getBoundingClientRect();
          const sR = document.querySelector('#workbench-omnibox [data-part="send"]').getBoundingClientRect();
          const originStr = p.style.getPropertyValue('--imp-attach-origin');
          const originParts = originStr.trim().split(/\\s+/).map((v) => parseFloat(v));
          const expectedOx = Math.round(Math.max(0, Math.min(p.offsetWidth, aR.left + aR.width * 0.5 - parseFloat(p.style.left))));
          return {
            tag: p.tagName, id: p.id, role: p.getAttribute('role'), trigger: p.getAttribute('trigger'),
            placement: p.getAttribute('placement'), popoverOpen: p.matches(':popover-open'),
            state: p.dataset.state,
            left: r.left, right: r.right, top: r.top, bottom: r.bottom, barTop: bar.top,
            railOverlap, inputsInert,
            overflow: document.documentElement.scrollWidth - window.innerWidth,
            minHit: Math.min(closeR.width, closeR.height, rowR.height, upR.height),
            attachL: aR.left, attachR: aR.right,
            inputL: iR.left, inputR: iR.right,
            micL: mR.left, micR: mR.right,
            sendL: sR.left, sendR: sR.right,
            originX: originParts[0] ?? -1,
            expectedOx,
          };
        })()`)) as {
          tag: string; id: string; role: string | null; trigger: string | null; placement: string | null;
          popoverOpen: boolean; state: string | undefined;
          left: number; right: number; top: number; bottom: number; barTop: number;
          railOverlap: number; inputsInert: boolean; overflow: number; minHit: number;
          attachL: number; attachR: number; inputL: number; inputR: number;
          micL: number; micR: number; sendL: number; sendR: number;
          originX: number; expectedOx: number;
        };
        assert.equal(info.tag, 'IMP-POPOVER');
        assert.equal(info.id, 'workbench-omnibox-attach-picker');
        assert.equal(info.role, 'dialog');
        assert.equal(info.trigger, 'manual');
        assert.equal(info.placement, 'top-start');
        assert.equal(info.popoverOpen, true);
        assert.equal(info.state, 'open');
        assert.equal(info.inputsInert, false, `${vp.w} ${dir}: native file inputs must stay non-inert`);
        assert.ok(info.overflow <= 0, `${vp.w} ${dir}: overflow ${info.overflow}px`);
        assert.ok(info.railOverlap <= 0.5, `${vp.w} ${dir}: rail overlap ${info.railOverlap}px`);
        assert.ok(info.left >= 15.5 && info.right <= vp.w - 15.5 && info.top >= -0.5, `${vp.w} ${dir}: safe-area clamp ${JSON.stringify(info)}`);
        assert.ok(info.bottom <= info.barTop + 0.5, `${vp.w} ${dir}: overlaps bar ${JSON.stringify(info)}`);
        if (dir === 'ltr') {
          assert.ok(info.attachR <= info.inputL + 0.5 && info.inputR <= info.micL + 0.5 && info.micR <= info.sendL + 0.5, `${vp.w} ltr geometry: ${JSON.stringify(info)}`);
        } else {
          assert.ok(info.inputR <= info.attachL + 0.5 && info.micR <= info.inputL + 0.5 && info.sendR <= info.micL + 0.5, `${vp.w} rtl geometry: ${JSON.stringify(info)}`);
        }
        assert.ok(Math.abs(info.originX - info.expectedOx) <= 2, `${vp.w} ${dir}: --imp-attach-origin X (${info.originX} vs ${info.expectedOx})`);
        if (vp.mobile) assert.ok(info.minHit >= 44, `${vp.w} ${dir}: coarse hit <44px (${info.minHit})`);
        await pressKey('Escape');
        await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', `${vp.w} ${dir} close`);
      }
    }
    await evalJs(`(() => {
      document.documentElement.dir = 'ltr';
      for (const k of ['--imp-inset-left', '--imp-inset-right', '--imp-inset-kb']) document.documentElement.style.removeProperty(k);
      document.getElementById('shell')?.measure?.();
    })()`);
    await setViewport(1440, 900, 1, false);

    // Clicking omnibox input (inside anchor bar) closes picker without stealing focus back to paperclip.
    await clickSelector('#workbench-omnibox [data-part="attach"]');
    await waitFor('document.querySelector(\'imp-popover[data-part="attach-picker"]\')?.open === true', 'open for bar-input click');
    await clickSelector('#workbench-omnibox [data-part="input"]');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'bar-input click closes picker');
    assert.equal(await evalJs('document.activeElement === document.querySelector(\'#workbench-omnibox [data-part="input"]\')'), true, 'input retains focus');

    // Escape ladder: open thread + active filter + draft, IME/Shift Escape safety, and open omnibox popup.
    await evalJs(`(async () => {
      window.__wb.navigateView('chat');
      window.__wb.setParams({ thread: 't-408', q: 'keep' }, { history: 'replace' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const box = document.querySelector('#workbench-omnibox');
      box.value = 'Keep me';
      box.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    const baseEsc = await captureResidue(cdp, undefined, undefined, '#workbench-omnibox [data-part="attach"]');
    await clickSelector('#workbench-omnibox [data-part="attach"]');
    await waitFor('document.querySelector(\'imp-popover[data-part="attach-picker"]\')?.open === true', 'open in thread');
    const guarded = (await evalJs(`(() => {
      const p = document.querySelector('[data-part="attach-picker"]');
      p.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
      const a = p.open;
      p.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', shiftKey: true, bubbles: true, cancelable: true }));
      return [a, p.open];
    })()`)) as [boolean, boolean];
    assert.deepEqual(guarded, [true, true], 'IME/Shift Escape must keep attach picker open');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', '1st Escape closes attach picker');
    assert.deepEqual(
      await evalJs(`(() => {
        const pr = window.__wb.params.peek();
        return [pr.thread, pr.q, window.__wb.omnibox.getDraftValue(), document.activeElement === document.querySelector('#workbench-omnibox [data-part="attach"]')];
      })()`),
      ['t-408', 'keep', 'Keep me', true],
      '1st Escape preserves thread, filter, draft, and restores focus to paperclip',
    );
    assert.deepEqual(diffResidue(baseEsc, await captureResidue(cdp, undefined, undefined, '#workbench-omnibox [data-part="attach"]')), [], 'post-Escape zero residue');

    // Open attach picker + open omnibox popup with focus inside picker -> 1st Escape closes only picker.
    await clickSelector('#workbench-omnibox [data-part="attach"]');
    await waitFor('document.querySelector(\'imp-popover[data-part="attach-picker"]\')?.open === true', 'open for popup ladder');
    await evalJs(`(async () => {
      const box = document.querySelector('#workbench-omnibox');
      box.openBrowse('/');
      await new Promise((r) => setTimeout(r, 40));
      document.querySelector('[data-part="attach-action-file"]').focus();
    })()`);
    assert.equal(await evalJs('Boolean(document.querySelector("#workbench-omnibox").popupOpen)'), true, 'omnibox popup open');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'[data-part="attach-picker"]\').hidden', 'picker closes before omnibox popup');
    assert.equal(await evalJs('Boolean(document.querySelector("#workbench-omnibox").popupOpen)'), true, 'omnibox popup stays open on 1st Escape');
    await evalJs('document.querySelector("#workbench-omnibox").closeModal()');

    // Attach picker mounted inside an open <imp-dialog>: 1st Escape closes only picker, 2nd closes dialog.
    await evalJs(`(async () => {
      const [reactive, dispMod, keyMod, stateMod, memMod] = await Promise.all([
        import('@imp/core/reactive.js'),
        import('@imp/core/dispatch.js'),
        import('@imp/core/key.js'),
        import('@imp/core/state.js'),
        import('@imp/core/transports/memory.js'),
        import('@imp/components/dialog.js'),
      ]);
      const dlg = document.createElement('imp-dialog');
      dlg.id = 't408-att-dlg';
      dlg.title = 'Dialog host';
      const dock = document.createElement('div');
      dlg.appendChild(dock);
      document.body.appendChild(dlg);
      dlg.show();
      const ac = new AbortController();
      const uiState = stateMod.createState({ transport: memMod.createMemoryTransport() });
      const drafts = window.__wbMod.createDraftStore({ loadSync: () => ({}), save: () => {} });
      const dispatcher = dispMod.createDispatcher();
      const keyEngine = keyMod.createKeyEngine({ dispatcher, signal: ac.signal });
      window.__wbMod.mountWorkbenchOmnibox(dock, {
        view: reactive.signal('chat'),
        thread: reactive.signal(''),
        chipDismissed: reactive.signal(false),
        drafts, dispatcher, keyEngine, state: uiState,
        slashAliases: [],
        composer: reactive.signal({ commandId: 'swarm.message.send', targetPageId: 'chat', detailParam: 'thread', supportsAttachments: true }),
        attachmentSources: reactive.signal([{ key: 'fs:files', plugin: 'fs', id: 'files', label: 'Files', description: '', icon: 'file', browse: true, upload: true, maxBytes: 1024, order: 1 }]),
        isPluginDisabled: () => false,
        getMentionCandidates: () => [],
        extraProviders: reactive.signal([]),
        uploadAttachment: async () => { throw new Error('unused'); },
        jumpToTarget: () => {},
        signal: ac.signal,
      });
      const btn = dlg.querySelector('[data-part="attach"]');
      btn.focus();
      btn.click();
      window.__t408Dlg = { dlg, ac, drafts, uiState };
    })()`);
    await waitFor('Boolean(document.querySelector(\'#t408-att-dlg imp-popover[data-part="attach-picker"][open]\'))', 'dialog attach picker open');
    await pressKey('Escape');
    await waitFor('document.querySelector(\'#t408-att-dlg [data-part="attach-picker"]\')?.hidden === true', 'dialog picker closed');
    assert.deepEqual(
      await evalJs('[Boolean(document.getElementById("t408-att-dlg")?.open), document.activeElement === document.querySelector(\'#t408-att-dlg [data-part="attach"]\')]'),
      [true, true],
      '1st Escape closes only attach picker inside dialog and restores focus',
    );
    await pressKey('Escape');
    await waitFor('!document.getElementById("t408-att-dlg")?.open', '2nd Escape closes dialog');
    await evalJs('const d = window.__t408Dlg; d.ac.abort(); d.drafts.dispose(); d.uiState.dispose(); d.dlg.remove(); delete window.__t408Dlg;');

    // Pre-upgrade omnibox_bar stub -> lazy omnibox.js upgrade adopts exact stub button with 0 duplicates, 0 shift, and replays click.
    const lazyUpgrade = (await evalJs(`(async () => {
      const [barMod, reactive, dispMod, keyMod, stateMod, memMod] = await Promise.all([
        import('/repo/packages/workbench/ui/dist/omnibox_bar.js?stub_upgrade_check=1'),
        import('@imp/core/reactive.js'),
        import('@imp/core/dispatch.js'),
        import('@imp/core/key.js'),
        import('@imp/core/state.js'),
        import('@imp/core/transports/memory.js'),
      ]);
      const host = document.createElement('div');
      host.style.cssText = 'position:fixed;inset-inline-start:16px;inset-block-end:16px;inline-size:480px;';
      document.body.appendChild(host);
      const ac = new AbortController();
      const uiState = stateMod.createState({ transport: memMod.createMemoryTransport() });
      const drafts = window.__wbMod.createDraftStore({ loadSync: () => ({}), save: () => {} });
      const dispatcher = dispMod.createDispatcher();
      const keyEngine = keyMod.createKeyEngine({ dispatcher, signal: ac.signal });
      barMod.mountLazyWorkbenchOmnibox(host, {
        view: reactive.signal('chat'),
        thread: reactive.signal(''),
        chipDismissed: reactive.signal(false),
        drafts, dispatcher, keyEngine, state: uiState,
        slashAliases: [],
        composer: reactive.signal({ commandId: 'swarm.message.send', targetPageId: 'chat', detailParam: 'thread', supportsAttachments: true }),
        attachmentSources: reactive.signal([{ key: 'fs:files', plugin: 'fs', id: 'files', label: 'Files', description: '', icon: 'file', browse: true, upload: true, maxBytes: 1024, order: 1 }]),
        isPluginDisabled: () => false,
        getMentionCandidates: () => [],
        extraProviders: reactive.signal([]),
        uploadAttachment: async () => { throw new Error('unused'); },
        jumpToTarget: () => {},
        signal: ac.signal,
      });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const bar = host.querySelector('[data-part="bar"]');
      const stubBtn = host.querySelector('[data-part="attach"]');
      const stubOrder = Array.from(bar.children).map((c) => c.getAttribute('data-part') || c.tagName);
      const stubRect = stubBtn.getBoundingClientRect();
      const hadPickerBefore = Boolean(host.querySelector('[data-part="attach-picker"]'));
      stubBtn.click();
      const deadline = Date.now() + 4000;
      while (Date.now() < deadline && !host.querySelector('imp-popover[data-part="attach-picker"][open]')) {
        await new Promise((r) => setTimeout(r, 20));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const btnsAfter = host.querySelectorAll('[data-part="attach"]');
      const afterBtn = btnsAfter[0] ?? null;
      const afterRect = afterBtn ? afterBtn.getBoundingClientRect() : null;
      const picker = host.querySelector('[data-part="attach-picker"]');
      const res = {
        hadPickerBefore,
        stubOrder,
        btnCountAfter: btnsAfter.length,
        sameNode: afterBtn === stubBtn,
        dx: afterRect ? Math.abs(afterRect.left - stubRect.left) : -1,
        dy: afterRect ? Math.abs(afterRect.top - stubRect.top) : -1,
        pickerOpen: Boolean(picker?.open),
        pickerPlacement: picker?.getAttribute('placement') ?? null,
      };
      ac.abort();
      drafts.dispose();
      uiState.dispose();
      host.remove();
      return res;
    })()`)) as {
      hadPickerBefore: boolean;
      stubOrder: string[];
      btnCountAfter: number;
      sameNode: boolean;
      dx: number;
      dy: number;
      pickerOpen: boolean;
      pickerPlacement: string | null;
    };
    assert.equal(lazyUpgrade.hadPickerBefore, false, 'stub mounts without eager picker');
    assert.deepEqual(lazyUpgrade.stubOrder, ['target', 'attach', 'input', 'placeholder', 'actions']);
    assert.equal(lazyUpgrade.btnCountAfter, 1, '0 duplicate attach buttons after lazy upgrade');
    assert.equal(lazyUpgrade.sameNode, true, 'lazy upgrade adopts exact stub button');
    assert.ok(lazyUpgrade.dx <= 0.5 && lazyUpgrade.dy <= 0.5, `0 layout jump on upgrade: dx=${lazyUpgrade.dx}, dy=${lazyUpgrade.dy}`);
    assert.equal(lazyUpgrade.pickerOpen, true, 'wantAttachClick replayed to open picker');
    assert.equal(lazyUpgrade.pickerPlacement, 'top-start');

    assert.deepEqual(diffResidue(baseEsc, await captureResidue(cdp, undefined, undefined, '#workbench-omnibox [data-part="attach"]')), [], 'post-dialog zero residue');
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
  });

  it('10. direct-store StaticUiHost: preserves manifest fs:files across busy-boot/resync, merges dynamic Store nodes, honors plugin disable, and hides on empty manifest', async () => {
    assert.ok(CHROME, 'Chrome binary required');
    // Dedicated minimal StaticUiHost Direct-Store server so live SSE/SyncEngine + /api/mvp/plugins
    // + /stores/main/api/v1/{read,events} exercise the exact production StaticUiHost code path.
    let dsManifestSources: SourceDescriptor[] = [FS_SOURCE];
    let dsDisabledPlugins: string[] = [];
    let dsStoreNodes: Array<Record<string, unknown>> = [];
    let dsHeadSeq = 10;
    let dsFailAttachmentRead = false;
    let dsHoldAttachmentReads = false;
    const dsHeldAttachmentReads: Array<() => void> = [];
    let dsAttachmentReadCount = 0;
    let dsManifestFetchCount = 0;
    let dsSseConnectCount = 0;
    const dsSseClients = new Set<ServerResponse>();
    const dsErrors: string[] = [];

    const buildDsHtml = (initial: readonly SourceDescriptor[], disabled: readonly string[]): string => {
      const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
        .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
        .sort()
        .map((f) => `  <link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
        .join('\n');
      const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
        .filter((f) => f.endsWith('.css'))
        .sort()
        .map((f) => `  <link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
        .join('\n');
      const inlineMf = JSON.stringify({
        enabled: [],
        disabled,
        attachmentSources: initial,
      }).replace(/</g, '\\u003c');
      return `<!doctype html>
<html lang="en" data-theme="default" data-mode="dark" data-motion="reduce">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-static-shell" content="1">
  <title>Direct-Store Attachments Parity CDP</title>
  <link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
  <link rel="stylesheet" href="/repo/clients/web/dist/boot.css">
${compCss}
${wbCss}
  <script type="importmap">
  {
    "imports": {
      "@imp/theme": "/assets/ui/theme/index.js",
      "@imp/core/": "/assets/ui/core/",
      "@imp/components/": "/assets/ui/components/"
    }
  }
  </script>
  <script type="application/json" id="imp-mvp-plugins">${inlineMf}</script>
</head>
<body>
  <div id="app"></div>
  <script type="module">
    import { mountWorkbench, createMemoryUrlDriver } from '/repo/packages/workbench/ui/dist/index.js';
    window.__wb = mountWorkbench(document.getElementById('app'), {
      url: createMemoryUrlDriver(),
      initialPages: [{
        id: 'chat',
        plugin: 'swarm',
        title: 'Chat',
        icon: 'message-circle',
        nav: 'primary',
        navOrder: 10,
        defaultPriority: 10,
        layout: 'split',
        widget: 'swarm.feed',
        detailWidget: 'swarm.thread',
        detailParam: 'thread',
        params: ['channel', 'thread'],
        scopeParam: 'channel',
      }],
      initialPlugins: [{
        plugin: 'swarm',
        composer: {
          commandId: 'swarm.message.send',
          targetPageId: 'chat',
          detailParam: 'thread',
          supportsAttachments: true,
        },
        commands: [{
          id: 'swarm.message.send',
          title: 'Send',
          description: 'Send a message.',
          category: 'Chat',
          door: 'two-way',
          capabilities: [],
          expose: { omnibox: false },
          run: () => ({ ok: true }),
        }],
      }],
    });
  </script>
</body>
</html>`;
    };

    const dsServer = createServer(async (req, res) => {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = url.pathname;
      if (p === '/') {
        const html = Buffer.from(buildDsHtml(dsManifestSources, dsDisabledPlugins));
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(html.length) });
        res.end(html);
        return;
      }
      if (p.startsWith('/assets/ui/')) {
        const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
        const slash = rel.lastIndexOf('/');
        const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
        if (!abs || !abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          res.writeHead(404); res.end('not found'); return;
        }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p.startsWith('/repo/')) {
        const rel = decodeURIComponent(p.slice('/repo/'.length));
        const abs = resolve(REPO_ROOT, rel);
        if (!abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          res.writeHead(404); res.end('not found'); return;
        }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p === '/config.json') {
        sendJson(res, 200, { stores: [{ id: 'main', url: '/stores/main', label: 'Primary' }], default_store: 'main' });
        return;
      }
      if (p === '/api/mvp/plugins') {
        dsManifestFetchCount += 1;
        sendJson(res, 200, { enabled: [], disabled: dsDisabledPlugins, attachmentSources: dsManifestSources });
        return;
      }
      if (p === '/stores/main/api/hello' || p === '/api/hello') {
        sendJson(res, 200, { store_uid: 'ds-att-uid', schema_version: 1, head_seq: dsHeadSeq, events_floor_seq: 0 });
        return;
      }
      if (p === '/stores/main/api/v1/events') {
        dsSseConnectCount += 1;
        res.writeHead(200, {
          'content-type': 'text/event-stream',
          'cache-control': 'no-cache',
          connection: 'keep-alive',
        });
        // Simulate busy-boot ONLY on the first SSE connection: hello reports bootHelloSeq, then
        // immediate gap/resync reports head_seq = bootHelloSeq + 2 (matching live busy-Store
        // !isBootCatchup where ev.headSeq !== bootHelloSeq). On reconnect, emit matching head_seq
        // so SyncEngine settles in steady live mode.
        const helloSeq = dsHeadSeq;
        res.write(`event: hello\ndata: ${JSON.stringify({
          store_uid: 'ds-att-uid',
          schema_version: 1,
          head_seq: helloSeq,
          events_floor_seq: 0,
        })}\n\n`);
        if (dsSseConnectCount === 1) {
          dsHeadSeq = helloSeq + 2;
          res.write(`event: resync\ndata: ${JSON.stringify({
            store_uid: 'ds-att-uid',
            schema_version: 1,
            head_seq: dsHeadSeq,
            reason: 'gap_exceeded',
          })}\n\n`);
        }
        dsSseClients.add(res);
        req.on('close', () => dsSseClients.delete(res));
        return;
      }
      if (p === '/stores/main/api/v1/events_page' && req.method === 'GET') {
        sendJson(res, 200, { events: [], head_seq: dsHeadSeq, has_more: false });
        return;
      }
      if (p === '/stores/main/api/v1/table_revs' && req.method === 'POST') {
        res.writeHead(200, {
          'content-type': 'application/json',
          'x-imp-store-seq': String(dsHeadSeq),
        });
        res.end(JSON.stringify({ revs: {} }));
        return;
      }
      if (p === '/stores/main/api/v1/query' && req.method === 'POST') {
        res.writeHead(200, {
          'content-type': 'application/json',
          'x-imp-store-seq': String(dsHeadSeq),
        });
        res.end(JSON.stringify({ result: { items: [], nodes: [], has_more: false, next_cursor: null } }));
        return;
      }
      if (p === '/stores/main/api/v1/read' && req.method === 'POST') {
        const rawBody = await readBody(req);
        const parsed = JSON.parse(rawBody.toString('utf8') || '{}') as Record<string, unknown>;
        const readObj = (parsed['read'] && typeof parsed['read'] === 'object'
          ? (parsed['read'] as Record<string, unknown>)
          : parsed);
        const nodesReq = readObj['Nodes'] as { tags?: string[] } | undefined;
        if (nodesReq && Array.isArray(nodesReq.tags) && nodesReq.tags.includes('attachment_source')) {
          dsAttachmentReadCount += 1;
          if (dsHoldAttachmentReads) {
            await new Promise<void>((r) => dsHeldAttachmentReads.push(r));
          }
          if (dsFailAttachmentRead) {
            res.writeHead(503, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: 'temporary store failure' }));
            return;
          }
          res.writeHead(200, {
            'content-type': 'application/json',
            'x-imp-store-seq': String(dsHeadSeq),
          });
          res.end(JSON.stringify({ result: { Nodes: dsStoreNodes } }));
          return;
        }
        if (readObj['Snapshot'] && typeof readObj['Snapshot'] === 'object') {
          const reads = ((readObj['Snapshot'] as { reads?: unknown[] }).reads ?? []);
          const results = reads.map((r) => {
            if (r && typeof r === 'object' && 'Nodes' in r) return { Nodes: [] };
            if (r && typeof r === 'object' && 'Edges' in r) return { Edges: [] };
            if (r && typeof r === 'object' && 'Node' in r) return { Node: null };
            return { Nodes: [] };
          });
          res.writeHead(200, {
            'content-type': 'application/json',
            'x-imp-store-seq': String(dsHeadSeq),
          });
          res.end(JSON.stringify({ result: { Snapshot: { results } } }));
          return;
        }
        res.writeHead(200, {
          'content-type': 'application/json',
          'x-imp-store-seq': String(dsHeadSeq),
        });
        res.end(JSON.stringify({ result: { Nodes: [], Node: null, Edges: [] } }));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });

    await new Promise<void>((r) => dsServer.listen(0, '127.0.0.1', () => r()));
    const dsPort = (dsServer.address() as AddressInfo).port;
    const dsOrigin = `http://127.0.0.1:${dsPort}`;
    const dsSendSse = (event: string, data: unknown): void => {
      const frame = `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
      for (const c of dsSseClients) c.write(frame);
    };

    // Open a dedicated CDP target against dsServer so the main test tab stays untouched.
    const created = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const targetId = String(created['targetId']);
    const listResp = await fetch(`${cdpHttpOrigin}/json/list`);
    const targets = (await listResp.json()) as Array<{ id: string; webSocketDebuggerUrl?: string }>;
    const targetWs = targets.find((t) => t.id === targetId)?.webSocketDebuggerUrl;
    assert.ok(targetWs, 'expected dedicated CDP target websocket');
    const dsCdp = await openCdp(targetWs);
    await dsCdp.send('Page.enable');
    await dsCdp.send('Runtime.enable');
    dsCdp.on('Runtime.exceptionThrown', (p) => {
      dsErrors.push(JSON.stringify(p['exceptionDetails'] ?? p));
    });

    const dsEval = async (expression: string): Promise<unknown> => {
      const res = await dsCdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      if (res['exceptionDetails']) throw new Error(`DS eval failed: ${JSON.stringify(res['exceptionDetails'])}`);
      return (res['result'] as { value?: unknown } | undefined)?.value;
    };
    const dsWaitFor = async (expr: string, label: string, timeoutMs = 8000): Promise<void> => {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        if (await dsEval(`Boolean(${expr})`)) return;
        await new Promise((r) => setTimeout(r, 25));
      }
      const diag = await dsEval(`({
        wb: Boolean(window.__wb),
        hidden: document.querySelector('[data-part="attach"]')?.hidden ?? null,
        sources: window.__wb?.attachmentSources?.value ?? null,
        href: location.href,
      })`);
      throw new Error(`Timed out waiting for ${label}: ${JSON.stringify({ diag, dsErrors, dsManifestFetchCount, dsAttachmentReadCount, sseCount: dsSseClients.size })}`);
    };

    let dsStep = 'init';
    try {
      // (a) Busy-boot (headSeq !== bootHelloSeq) + explicit SSE resync with 0 Store attachment_source nodes:
      // fs:files from inline manifest MUST survive and attachBtn.hidden MUST stay false.
      dsStep = 'nav-a';
      await dsCdp.send('Page.navigate', { url: `${dsOrigin}/` });
      dsStep = 'mount-a';
      await dsWaitFor('Boolean(window.__wb && document.querySelector(\'[data-part="attach"]\'))', 'DS shell mounted');
      dsStep = 'busy-boot-read';
      await waitUntil(() => dsAttachmentReadCount >= 1, 'busy-boot triggered direct-store attachment_source read');
      await new Promise((r) => setTimeout(r, 120));
      assert.equal(await dsEval('document.querySelector(\'[data-part="attach"]\').hidden'), false, 'paperclip must stay visible after busy-boot direct-store resync with 0 Store nodes');
      const afterBusyBoot = (await dsEval('window.__wb.attachmentSources.value')) as Array<Record<string, unknown>>;
      assert.deepEqual(afterBusyBoot.map((s) => s['key']), ['fs:files']);
      assert.equal(afterBusyBoot[0]!['upload'], true, 'full manifest descriptor (upload:true) preserved');
      assert.equal(afterBusyBoot[0]!['description'], FS_SOURCE.description, 'full manifest description preserved');

      // Explicit subsequent SSE resync with 0 Store nodes keeps fs:files visible without extra /api/mvp/plugins fetch.
      dsStep = 'resync-a2';
      const mfBeforeResync = dsManifestFetchCount;
      const readsBeforeResync = dsAttachmentReadCount;
      dsHeadSeq += 5;
      dsSendSse('resync', { store_uid: 'ds-att-uid', schema_version: 1, head_seq: dsHeadSeq, reason: 'gap_exceeded' });
      await waitUntil(() => dsAttachmentReadCount > readsBeforeResync, 'subsequent SSE resync queried direct-store');
      await new Promise((r) => setTimeout(r, 100));
      assert.equal(await dsEval('document.querySelector(\'[data-part="attach"]\').hidden'), false, 'paperclip must stay visible after subsequent SSE resync');
      assert.equal(dsManifestFetchCount, mfBeforeResync, 'normal headSeq resync must not re-fetch /api/mvp/plugins');

      // (b) Dynamic Store attachment_source node added -> merged alongside fs:files without duplication;
      // overlapping fs:files Store node preserves manifest full descriptor fields; deleting Store node removes it cleanly.
      dsStep = 'merge-b';
      dsStoreNodes = [
        {
          id: 'att-src:notes:snippets',
          tags: ['attachment_source'],
          body: {
            plugin: 'notes',
            id: 'snippets',
            label: 'Snippets',
            description: 'Reusable snippets',
            icon: 'code',
            group: 'notes',
            browse: true,
            upload: false,
            order: 20,
          },
        },
        {
          id: 'att-src:fs:files',
          tags: ['attachment_source'],
          body: { plugin: 'fs', id: 'files', label: 'Files (Store minimal)' },
        },
      ];
      await dsEval('window.__wb.refreshAttachmentSources()');
      await dsWaitFor('window.__wb.attachmentSources.value.length === 2', 'merged manifest fs:files + Store notes:snippets');
      const merged = (await dsEval('window.__wb.attachmentSources.value')) as Array<Record<string, unknown>>;
      assert.deepEqual(merged.map((s) => s['key']), ['fs:files', 'notes:snippets'], 'deduped without duplicating fs:files');
      assert.equal(merged[0]!['upload'], true, 'manifest fs:files descriptor fields preserved when Store shares key');
      assert.equal(merged[0]!['description'], FS_SOURCE.description, 'manifest fs:files description preserved when Store shares key');
      assert.equal(merged[1]!['icon'], 'code', 'Store node icon preserved');
      assert.equal(merged[1]!['description'], 'Reusable snippets', 'Store node description preserved');

      // Transient error on fetchAttachmentSourcesDirect preserves last-known sources (both manifest & Store).
      dsStep = 'err-b';
      dsFailAttachmentRead = true;
      await dsEval('window.__wb.refreshAttachmentSources()');
      await new Promise((r) => setTimeout(r, 80));
      const afterError = (await dsEval('window.__wb.attachmentSources.value')) as Array<Record<string, unknown>>;
      assert.deepEqual(afterError.map((s) => s['key']), ['fs:files', 'notes:snippets'], 'transient error preserves last-known sources');
      dsFailAttachmentRead = false;

      // Deleting the Store attachment_source node removes notes:snippets while manifest fs:files stays visible.
      dsStep = 'delete-b';
      dsStoreNodes = [];
      await dsEval('window.__wb.refreshAttachmentSources()');
      await dsWaitFor('window.__wb.attachmentSources.value.length === 1', 'deleted Store node removed while fs:files stays');
      assert.deepEqual(
        await dsEval('window.__wb.attachmentSources.value.map((s) => s.key)'),
        ['fs:files'],
      );
      assert.equal(await dsEval('document.querySelector(\'[data-part="attach"]\').hidden'), false);

      // (c) Disabling `fs` in /api/mvp/plugins hides fs:files and subsequent direct-store resync does NOT un-disable `fs`.
      dsStep = 'disable-c';
      dsStoreNodes = [
        { id: 'att-src:fs:files', tags: ['attachment_source'], body: { plugin: 'fs', id: 'files', label: 'Files' } },
      ];
      dsManifestSources = [FS_SOURCE];
      dsDisabledPlugins = ['fs'];
      dsHeadSeq += 1;
      dsSendSse('store_event', {
        store_id: 'main',
        seq: dsHeadSeq,
        kind: 'plugin.group_toggled',
        actor: 'system',
        target: 'plugin:fs',
        payload: { group: 'fs', enabled: false },
        created_at: Date.now(),
      });
      await dsWaitFor(
        'document.querySelector(\'[data-part="attach"]\').hidden === true && window.__wb.attachmentSources.value.length === 0',
        'disabling fs via plugin event hides paperclip',
      );
      // Fire another resync while Store still has fs:files node -> disabled fs MUST NOT be resurrected!
      dsStep = 'resync-while-disabled-c';
      const readsBeforeDisabledResync = dsAttachmentReadCount;
      dsHeadSeq += 2;
      dsSendSse('resync', { store_uid: 'ds-att-uid', schema_version: 1, head_seq: dsHeadSeq, reason: 'gap_exceeded' });
      await waitUntil(() => dsAttachmentReadCount > readsBeforeDisabledResync, 'resync while fs disabled');
      await new Promise((r) => setTimeout(r, 100));
      assert.equal(await dsEval('document.querySelector(\'[data-part="attach"]\').hidden'), true, 'resync must NOT resurrect disabled fs plugin');
      assert.deepEqual(await dsEval('window.__wb.attachmentSources.value'), []);

      // Re-enable fs via plugin event -> manifest refresh un-disables fs and paperclip returns.
      dsStep = 'reenable-c';
      dsDisabledPlugins = [];
      dsManifestSources = [FS_SOURCE];
      dsStoreNodes = [];
      dsHeadSeq += 1;
      dsSendSse('store_event', {
        store_id: 'main',
        seq: dsHeadSeq,
        kind: 'plugin.group_toggled',
        actor: 'system',
        target: 'plugin:fs',
        payload: { group: 'fs', enabled: true },
        created_at: Date.now(),
      });
      await dsWaitFor('document.querySelector(\'[data-part="attach"]\').hidden === false', 're-enabling fs restores paperclip');

      // Out-of-order / stale response cancellation: hold an older refreshAttachmentSources(), run a newer one,
      // then release the older response -> newer state wins.
      dsStep = 'stale-seq';
      dsHoldAttachmentReads = true;
      dsStoreNodes = [{ id: 'att-src:stale:one', tags: ['attachment_source'], body: { plugin: 'stale', id: 'one', label: 'Stale' } }];
      const staleRefreshP = dsEval('window.__wb.refreshAttachmentSources()');
      await waitUntil(() => dsHeldAttachmentReads.length === 1, 'stale refresh held');
      dsHoldAttachmentReads = false;
      dsStoreNodes = [{ id: 'att-src:fresh:two', tags: ['attachment_source'], body: { plugin: 'fresh', id: 'two', label: 'Fresh' } }];
      await dsEval('window.__wb.refreshAttachmentSources()');
      await dsWaitFor('window.__wb.attachmentSources.value.some((s) => s.key === "fresh:two")', 'fresh refresh applied');
      dsHeldAttachmentReads.shift()!();
      await staleRefreshP;
      await new Promise((r) => setTimeout(r, 50));
      assert.deepEqual(
        await dsEval('window.__wb.attachmentSources.value.map((s) => s.key)'),
        ['fs:files', 'fresh:two'],
        'stale refreshAttachmentSources response must not overwrite newer result',
      );

      // (d) OSS / empty-manifest (attachmentSources: []) + 0 Store nodes keeps attachBtn.hidden === true.
      dsStep = 'empty-d';
      dsManifestSources = [];
      dsDisabledPlugins = [];
      dsStoreNodes = [];
      await dsCdp.send('Page.navigate', { url: `${dsOrigin}/?empty=1` });
      await dsWaitFor('location.search === "?empty=1" && Boolean(window.__wb && document.querySelector(\'[data-part="attach"]\'))', 'empty-manifest DS shell mounted');
      await new Promise((r) => setTimeout(r, 120));
      assert.equal(await dsEval('document.querySelector(\'[data-part="attach"]\').hidden'), true, 'empty manifest + 0 Store nodes keeps paperclip hidden');
      assert.deepEqual(await dsEval('window.__wb.attachmentSources.value'), []);

      // (e) Custom options.backend.fetchAttachmentSources override in Direct-Store mode still takes precedence.
      dsStep = 'override-e';
      const overrideRes = (await dsEval(`(async () => {
        const { mountWorkbench, createMemoryUrlDriver } = await import('/repo/packages/workbench/ui/dist/index.js');
        const host = document.createElement('div');
        document.body.appendChild(host);
        let overrideCalls = 0;
        const customSrc = {
          key: 'custom:pick',
          plugin: 'custom',
          id: 'pick',
          label: 'Custom Pick',
          icon: 'plus',
          browse: true,
          upload: false,
          maxBytes: 1024,
          order: 5,
        };
        const wb2 = mountWorkbench(host, {
          url: createMemoryUrlDriver(),
          connectEvents: false,
          loadPlugins: false,
          backend: {
            fetchAttachmentSources: async () => {
              overrideCalls += 1;
              return [customSrc];
            },
          },
        });
        await wb2.refreshAttachmentSources();
        const keys = wb2.attachmentSources.value.map((s) => s.key);
        wb2.destroy();
        host.remove();
        return { overrideCalls, keys };
      })()`)) as { overrideCalls: number; keys: string[] };
      assert.ok(overrideRes.overrideCalls >= 1, 'custom backend.fetchAttachmentSources invoked');
      assert.deepEqual(overrideRes.keys, ['custom:pick'], 'custom override populates attachmentSources');

      assert.deepEqual(dsErrors, [], `unexpected DS page errors: ${dsErrors.join('; ')}`);
    } catch (err) {
      throw new Error(`[step=${dsStep}] ${err instanceof Error ? err.message : String(err)} [diag: reads=${dsAttachmentReadCount}, mf=${dsManifestFetchCount}, sseConnects=${dsSseConnectCount}, sse=${dsSseClients.size}, dsErrors=${JSON.stringify(dsErrors)}]`);
    } finally {
      while (dsHeldAttachmentReads.length > 0) dsHeldAttachmentReads.shift()!();
      dsCdp.close();
      await cdp.send('Target.closeTarget', { targetId }).catch(() => {});
      for (const c of dsSseClients) c.end();
      await new Promise<void>((r) => dsServer.close(() => r()));
    }
  });
});
