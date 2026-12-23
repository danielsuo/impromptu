// Fail-closed headless Chrome CDP verification for the Workbench Omnibox attachment paperclip,
// declarative plugin attachment-source picker, `speech2text` mic ordering invariant, multi-source
// & live plugin-lifecycle updates, local upload, inline error feedback, draft chip persistence on
// failed send / clearing on success, and mobile/foldable coarse-pointer viewports (375x812, 851x785).

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import {type AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent} from '../../../../ui/tests/craft_tier_a.ts';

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
  const compCss = readdirSync(resolve(REPO_ROOT, 'ui/components'))
    .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/ui/components/${f}">`)
    .join('\n');
  const wbCss = readdirSync(resolve(REPO_ROOT, 'plugins/workbench/ui'))
    .filter((f) => f.endsWith('.css'))
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/plugins/workbench/ui/${f}">`)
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
  <link rel="stylesheet" href="/repo/ui/dist/theme.css">
  <link rel="stylesheet" href="/repo/ui/dist/boot.css">
${compCss}
${wbCss}
  <link rel="stylesheet" href="/repo/plugins/speech2text/ui/speech2text.css">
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
    import { mountWorkbench, createMemoryUrlDriver } from '/repo/plugins/workbench/ui/dist/index.js';
    import { mountSpeech2Text } from '/repo/plugins/speech2text/ui/dist/index.js';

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
    });
    const s2t = mountSpeech2Text(wb);
    window.__wb = wb;
    window.__s2t = s2t;
    window.__ready = true;
  </script>
</body>
</html>`;
}

describe('plugins/workbench/ui — omnibox attachment paperclip & source picker (CDP)', { skip: SKIP_REASON }, () => {
  let server: Server;
  let baseUrl = '';
  let chrome: ChildProcess;
  let cdp: CdpSession;
  let tmpDir = '';
  let activeSources: SourceDescriptor[] = [];
  let disabledPlugins: string[] = [];
  let failNextReply = false;
  let blobSeq = 0;
  let sseSeq = 0;
  const replies: Array<Record<string, unknown>> = [];
  const sseClients = new Set<ServerResponse>();
  const pageErrors: string[] = [];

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
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, maxTouchPoints: mobile ? 5 : 0 });
    await evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
  }

  async function pressKey(key: string): Promise<void> {
    const vkMap: Record<string, number> = {
      ArrowDown: 40,
      ArrowUp: 38,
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
        const rel = decodeURIComponent(p.slice('/assets/'.length));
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
          store_uid: 'cdp-store-1',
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
      if (p === '/api/attachments/sources') {
        sendJson(res, 200, { ok: true, sources: activeSources });
        return;
      }
      if (p === '/api/attachments/sources/fs/files/items' && req.method === 'GET') {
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
        if (entry.source === 'network' && (u.includes('/api/attachments/') || u.includes('/api/reply'))) return;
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

  it('1. hides paperclip with 0 sources and enforces [leading] [paperclip] [mic] [send] ordering', async () => {
    const hiddenWithZero = (await evalJs(`(() => {
      const btn = document.querySelector('[data-part="attach"]');
      return { hidden: btn.hidden, width: btn.getBoundingClientRect().width };
    })()`)) as { hidden: boolean; width: number };
    assert.equal(hiddenWithZero.hidden, true);
    assert.equal(hiddenWithZero.width, 0);

    // Enable fs:files live via real store_event `plugin.group_toggled` frame.
    activeSources = [FS_SOURCE];
    await emitStoreEvent('plugin.group_toggled', { group: 'fs', enabled: true });
    await waitFor('!document.querySelector(\'[data-part="attach"]\').hidden', 'paperclip visible after SSE');

    const withMic = (await evalJs(`(() => {
      const a = document.querySelector('[data-part="attach"]');
      const m = document.querySelector('[data-part="mic"]');
      const s = document.querySelector('[data-part="send"]');
      const inp = document.querySelector('imp-omnibox [data-part="input"]');
      const rect = (el) => {
        const r = el.getBoundingClientRect();
        return { left: r.left, right: r.right, width: r.width, height: r.height };
      };
      return {
        label: a.getAttribute('aria-label'),
        ariaHaspopup: a.getAttribute('aria-haspopup'),
        domOrder: Array.from(s.parentElement.children).map((c) => c.getAttribute('data-part') || c.tagName),
        attach: rect(a),
        mic: rect(m),
        send: rect(s),
        input: rect(inp),
      };
    })()`)) as {
      label: string | null;
      ariaHaspopup: string | null;
      domOrder: string[];
      attach: { left: number; right: number; width: number; height: number };
      mic: { left: number; right: number; width: number; height: number };
      send: { left: number; right: number; width: number; height: number };
      input: { right: number; width: number };
    };

    assert.ok(withMic.label && withMic.label.length > 0, 'accessible aria-label required');
    assert.ok(withMic.ariaHaspopup, 'aria-haspopup required');
    const ai = withMic.domOrder.indexOf('attach');
    const mi = withMic.domOrder.indexOf('mic');
    const si = withMic.domOrder.indexOf('send');
    assert.ok(ai >= 0 && ai < mi && mi < si, `unexpected DOM order: ${JSON.stringify(withMic.domOrder)}`);
    assert.ok(withMic.attach.right <= withMic.mic.left + 0.5, `attach overlaps mic: ${JSON.stringify(withMic)}`);
    assert.ok(withMic.mic.right <= withMic.send.left + 0.5, `mic overlaps send: ${JSON.stringify(withMic)}`);
    assert.ok(withMic.input.right <= withMic.attach.left + 0.5, `input overlaps attach: ${JSON.stringify(withMic)}`);

    // Even if mic is re-inserted before attach, MutationObserver snaps attach back left of mic.
    await evalJs(`(() => {
      const a = document.querySelector('[data-part="attach"]');
      const m = document.querySelector('[data-part="mic"]');
      a.parentElement.insertBefore(m, a);
    })()`);
    await waitFor(
      'document.querySelector(\'[data-part="attach"]\').nextElementSibling === document.querySelector(\'[data-part="mic"]\')',
      'attach re-anchored left of mic',
    );

    // When mic is hidden/disabled, paperclip sits strictly left of Send.
    const withoutMic = (await evalJs(`(() => {
      const m = document.querySelector('[data-part="mic"]');
      m.hidden = true;
      const a = document.querySelector('[data-part="attach"]').getBoundingClientRect();
      const s = document.querySelector('[data-part="send"]').getBoundingClientRect();
      m.hidden = false;
      return { attachRight: a.right, sendLeft: s.left };
    })()`)) as { attachRight: number; sendLeft: number };
    assert.ok(withoutMic.attachRight <= withoutMic.sendLeft + 0.5);
    await maybeShot('attach_851x785_closed.png');
  });

  it('2. single source opens directly, supports browse/search/keyboard/inline-error/upload, and preserves chips on failed send', async () => {
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor(
      'document.querySelector(\'[data-part="attach-picker"]\')?.dataset.view === "source" && document.querySelectorAll(\'[data-part="attach-item"]\').length === 4',
      'single-source direct open with 4 items',
    );
    const header = (await evalJs(`(() => ({
      title: document.querySelector('[data-part="attach-title"]').textContent.trim(),
      backHidden: document.querySelector('[data-part="attach-back"]').hidden,
      focusedSearch: document.activeElement === document.querySelector('[data-part="attach-search"]'),
    }))()`)) as { title: string; backHidden: boolean; focusedSearch: boolean };
    assert.equal(header.title, 'Files');
    assert.equal(header.backHidden, true);
    assert.equal(header.focusedSearch, true);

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

    // Re-open if attach closed picker, then attach long file & test local upload.
    if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean) {
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor(`document.querySelector('[data-item-id="${LONG_FILENAME}"]') !== null`, 'reopen picker');
    }
    await evalJs(`document.querySelector('[data-item-id="${LONG_FILENAME}"]').click()`);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 2', 'long file chip');

    // Local device upload via hidden <input type="file"> (one valid file + one blocked .env).
    if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean) {
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('!document.querySelector(\'[data-part="attach-picker"]\').hidden', 'reopen for upload');
    }
    const localFile = join(tmpDir, 'device_note.txt');
    writeFileSync(localFile, 'uploaded from device');
    const docNode = (await cdp.send('DOM.getDocument')) as { root: { nodeId: number } };
    const inputNode = (await cdp.send('DOM.querySelector', {
      nodeId: docNode.root.nodeId,
      selector: '[data-part="attach-file-input"]',
    })) as { nodeId: number };
    await cdp.send('DOM.setFileInputFiles', { nodeId: inputNode.nodeId, files: [localFile] });
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 3', 'uploaded chip');

    // Blocked .env upload surfaces inline error.
    if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean) {
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('!document.querySelector(\'[data-part="attach-picker"]\').hidden', 'reopen for .env upload');
    }
    const envFile = join(tmpDir, '.env');
    writeFileSync(envFile, 'SECRET=1');
    await cdp.send('DOM.setFileInputFiles', { nodeId: inputNode.nodeId, files: [envFile] });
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

    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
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

    // Open Files, confirm Back button works, then re-enter Files.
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

    // Re-open, then disable notes too -> picker closes and paperclip hides cleanly.
    if ((await evalJs('document.querySelector(\'[data-part="attach-picker"]\').hidden')) as boolean) {
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('!document.querySelector(\'[data-part="attach-picker"]\').hidden', 'reopen Snippets');
    }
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

  it('4. enforces >=44px coarse-pointer hit targets and zero overflow on 375x812 and 851x785', async () => {
    // Attach the long-named file too so chips are stress-tested on both viewports.
    await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
    await waitFor('document.querySelector(\'[data-source-key="fs:files"]\') !== null', 'menu open');
    await evalJs('document.querySelector(\'[data-source-key="fs:files"]\').click()');
    await waitFor(`document.querySelector('[data-item-id="${LONG_FILENAME}"]') !== null`, 'files loaded');
    await evalJs(`document.querySelector('[data-item-id="${LONG_FILENAME}"]').click()`);
    await waitFor('document.querySelectorAll(\'[data-part="attachment-chip"]\').length === 2', '2 chips for layout test');

    for (const vp of [
      { width: 375, height: 812, dpr: 2, tag: '375x812' },
      { width: 851, height: 785, dpr: 2.44, tag: '851x785' },
    ]) {
      await setViewport(vp.width, vp.height, vp.dpr, true);

      // Closed state.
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
        return {
          scrollW: document.documentElement.scrollWidth,
          innerW: window.innerWidth,
          attach: box(document.querySelector('[data-part="attach"]')),
          mic: box(document.querySelector('[data-part="mic"]')),
          send: box(document.querySelector('[data-part="send"]')),
          input: box(document.querySelector('imp-omnibox [data-part="input"]')),
          chipMaxRight: Math.max(0, ...chips.map((c) => c.getBoundingClientRect().right)),
        };
      })()`)) as {
        scrollW: number;
        innerW: number;
        attach: { w: number; h: number; l: number; r: number };
        mic: { w: number; h: number; l: number; r: number };
        send: { w: number; h: number; l: number; r: number };
        input: { w: number; r: number };
        chipMaxRight: number;
      };

      assert.ok(closed.scrollW <= closed.innerW, `${vp.tag} closed overflow: ${closed.scrollW} > ${closed.innerW}`);
      assert.ok(closed.attach.w >= 44 && closed.attach.h >= 44, `${vp.tag} attach <44px: ${JSON.stringify(closed.attach)}`);
      assert.ok(closed.mic.w >= 44 && closed.mic.h >= 44, `${vp.tag} mic <44px: ${JSON.stringify(closed.mic)}`);
      assert.ok(closed.send.w >= 44 && closed.send.h >= 44, `${vp.tag} send <44px: ${JSON.stringify(closed.send)}`);
      assert.ok(closed.attach.r <= closed.mic.l + 0.5, `${vp.tag} attach overlaps mic`);
      assert.ok(closed.mic.r <= closed.send.l + 0.5, `${vp.tag} mic overlaps send`);
      assert.ok(closed.input.w >= 100 && closed.input.r <= closed.attach.l + 0.5, `${vp.tag} input clipped: ${JSON.stringify(closed)}`);
      assert.ok(closed.chipMaxRight <= closed.innerW + 0.5, `${vp.tag} chip overflows: ${closed.chipMaxRight} > ${closed.innerW}`);

      // Open 2-source menu, then 1-source browser.
      await evalJs('document.querySelector(\'[data-part="attach"]\').click()');
      await waitFor('!document.querySelector(\'[data-part="attach-picker"]\').hidden', `${vp.tag} open menu`);
      for (const state of ['menu', 'files'] as const) {
        if (state === 'files') {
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
        await maybeShot(`attach_${vp.tag}_${state}.png`);
      }
    }
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
  });
});
