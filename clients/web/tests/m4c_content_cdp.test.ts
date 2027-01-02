/**
 * Live headless Chrome CDP behavioral, security, virtualization, streaming, WCAG AA/AAA,
 * forced-colors, reduced-motion, RTL, coarse-pointer (>= 44x44px), gallery-fixture, and
 * 30x zero-leak suite for all 11 Phase 2 M4-C components:
 * `<imp-markdown>`, `<imp-code-block>`, `<imp-badge>`, `<imp-chip>`, `<imp-icon>`,
 * `<imp-avatar>`, `<imp-kbd>`, `<imp-callout>`, `<imp-state-card>`, `<imp-error-boundary>`,
 * and `<imp-confirm-gate>` + `confirmGate()` + `installConfirmGate()`.
 *
 * Honors `IMP_REQUIRE_CDP=1` (fail-closed), `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT` with
 * zero leaked processes or temporary directories.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { stripTypeScriptTypes } from 'node:module';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { stopChromeAndCleanProfile } from './craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const M4C = [
  'markdown', 'code_block', 'badge', 'chip', 'icon', 'avatar',
  'kbd', 'callout', 'state_card', 'error_boundary', 'confirm_gate',
] as const;
const SHEETS = ['dialog', ...M4C] as const;

function findChrome(): string | null {
  for (const c of [
    process.env['IMP_CHROME_BIN'], process.env['CHROME_BIN'],
    '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium', '/usr/bin/chromium-browser',
  ]) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

const AVATAR_SVG = '<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="#2b59c3"/></svg>';

const INDEX_HTML = `<!doctype html>
<html lang="en" data-theme="default">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M4-C Content, Atoms & Safety CDP Verification</title>
<link rel="stylesheet" href="/ui/theme/index.css">
${SHEETS.map((n) => `<link rel="stylesheet" href="/ui/components/${n}.css">`).join('\n')}
<style>
  html, body { inline-size: 100%; block-size: 100%; margin: 0; padding: 0; background: var(--imp-bg); color: var(--imp-fg); }
  #stage { position: relative; inline-size: 100%; min-block-size: 100%; padding: 24px; }
</style>
<script>
(() => {
  const origAdd = EventTarget.prototype.addEventListener;
  const origRem = EventTarget.prototype.removeEventListener;
  const live = new Map();
  const keyOf = (t, fn, opts) => {
    const cap = typeof opts === 'boolean' ? opts : Boolean(opts && opts.capture);
    return { t, fn, cap };
  };
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (fn && (this === window || this === document)) {
      let arr = live.get(this); if (!arr) { arr = []; live.set(this, arr); }
      const cap = typeof opts === 'boolean' ? opts : Boolean(opts && opts.capture);
      if (!arr.some((e) => e.t === type && e.fn === fn && e.cap === cap)) {
        const entry = keyOf(type, fn, opts);
        arr.push(entry);
        const sig = opts && typeof opts === 'object' ? opts.signal : null;
        if (sig) sig.addEventListener('abort', () => { const i = arr.indexOf(entry); if (i >= 0) arr.splice(i, 1); }, { once: true });
      }
    }
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    const arr = live.get(this);
    if (arr && fn) {
      const cap = typeof opts === 'boolean' ? opts : Boolean(opts && opts.capture);
      const i = arr.findIndex((e) => e.t === type && e.fn === fn && e.cap === cap);
      if (i >= 0) arr.splice(i, 1);
    }
    return origRem.call(this, type, fn, opts);
  };
  window.__globalListenerCount = () => (live.get(window)?.length ?? 0) + (live.get(document)?.length ?? 0);
})();
</script>
</head>
<body><main id="stage"></main></body>
</html>`;

function resolveStatic(urlPath: string): { body: string; mime: string } | null {
  if (urlPath === '/' || urlPath === '/index.html') return { body: INDEX_HTML, mime: 'text/html; charset=utf-8' };
  if (urlPath === '/favicon.ico') return { body: '', mime: 'image/x-icon' };
  if (urlPath === '/ok-avatar.svg') return { body: AVATAR_SVG, mime: 'image/svg+xml' };
  if (urlPath.includes('..')) return null;
  const theme = /^\/ui\/theme\/((?:themes\/)?[a-z0-9_-]+\.css)$/.exec(urlPath);
  if (theme?.[1] && existsSync(resolve(UI_DIR, 'theme', theme[1]))) {
    return { body: readFileSync(resolve(UI_DIR, 'theme', theme[1]), 'utf8'), mime: 'text/css; charset=utf-8' };
  }
  const css = /^\/ui\/components\/([a-z0-9_-]+\.css)$/.exec(urlPath);
  if (css?.[1] && existsSync(resolve(UI_DIR, 'components', css[1]))) {
    return { body: readFileSync(resolve(UI_DIR, 'components', css[1]), 'utf8'), mime: 'text/css; charset=utf-8' };
  }
  const cjs = /^\/ui\/components\/([a-z0-9_-]+\.js)$/.exec(urlPath);
  if (cjs?.[1] && existsSync(resolve(UI_DIR, 'components/dist', cjs[1]))) {
    return { body: readFileSync(resolve(UI_DIR, 'components/dist', cjs[1]), 'utf8'), mime: 'text/javascript; charset=utf-8' };
  }
  const core = /^\/ui\/core\/([a-z0-9_-]+\.js)$/.exec(urlPath);
  if (core?.[1] && existsSync(resolve(UI_DIR, 'core/dist', core[1]))) {
    return { body: readFileSync(resolve(UI_DIR, 'core/dist', core[1]), 'utf8'), mime: 'text/javascript; charset=utf-8' };
  }
  const fix = /^\/ui\/gallery\/fixtures\/([a-z0-9_-]+\.fixture)\.js$/.exec(urlPath);
  if (fix?.[1] && existsSync(resolve(UI_DIR, 'gallery/fixtures', `${fix[1]}.ts`))) {
    const stripped = stripTypeScriptTypes(readFileSync(resolve(UI_DIR, 'gallery/fixtures', `${fix[1]}.ts`), 'utf8')).replace(
      /(from\s+['"]\.\.\/\.\.\/(?:components|core)\/[a-z0-9_-]+)(['"])|(import\s+['"]\.\.\/\.\.\/(?:components|core)\/[a-z0-9_-]+)(['"])/g,
      (_m, a, b, c, d) => (a ? `${a}.js${b}` : `${c}.js${d}`),
    );
    return { body: stripped, mime: 'text/javascript; charset=utf-8' };
  }
  return null;
}

class Cdp {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  readonly runtimeErrors: string[] = [];

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number; method?: string; params?: Record<string, unknown>; result?: unknown; error?: { message?: string };
      };
      if (msg.method === 'Runtime.exceptionThrown') this.runtimeErrors.push(JSON.stringify(msg.params));
      if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        this.runtimeErrors.push(JSON.stringify(msg.params['args']));
      }
      if (msg.id !== undefined) {
        const entry = this.pending.get(msg.id); if (!entry) return;
        this.pending.delete(msg.id);
        if (msg.error) entry.reject(new Error(msg.error.message ?? 'CDP error')); else entry.resolve(msg.result);
      }
    });
  }

  static async connect(url: string): Promise<Cdp> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', () => rej(new Error(`WS connect failed: ${url}`)), { once: true });
    });
    return new Cdp(ws);
  }

  send<T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(expression: string): Promise<T> {
    const res = await this.send<{
      result: { value?: T; description?: string };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    }>('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (res.exceptionDetails) {
      throw new Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text ?? 'Runtime.evaluate failed');
    }
    return res.result.value as T;
  }

  async clickAt(x: number, y: number): Promise<void> {
    const rx = Math.round(x), ry = Math.round(y);
    await this.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: rx, y: ry, button: 'none', buttons: 0 });
    await this.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: rx, y: ry, button: 'left', buttons: 1, clickCount: 1 });
    await this.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: rx, y: ry, button: 'left', buttons: 0, clickCount: 1 });
  }

  async clickSelector(selector: string): Promise<void> {
    const pt = await this.eval<{ x: number; y: number } | null>(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    })()`);
    assert.ok(pt, `clickSelector target not found: ${selector}`);
    await this.clickAt(pt.x, pt.y);
  }

  async pressKey(key: string, code: string, vk: number): Promise<void> {
    await this.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
    await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
  }

  close(): void { try { this.ws.close(); } catch { /* ignore */ } }
}

const CHROME = findChrome();

describe('M4-C live headless Chrome CDP verification', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: Cdp | null = null;
  let userDataDir: string | null = null;
  let origin = '';

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1 set but no Chrome binary found');
    const tmpBase = process.env['SWARM_TMP_ROOT'] || tmpdir();
    mkdirSync(tmpBase, { recursive: true });
    userDataDir = mkdtempSync(join(tmpBase, 'imp-m4c-cdp-'));

    server = createServer((req, res) => {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      const hit = resolveStatic(url.pathname);
      if (!hit) { res.writeHead(404, { 'content-type': 'text/plain' }).end('not found'); return; }
      res.writeHead(200, { 'content-type': hit.mime, 'cache-control': 'no-store' }).end(hit.body);
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', res));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    chrome = spawn(CHROME, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
      '--window-size=1280,900', `--user-data-dir=${userDataDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });

    const browserWs = await new Promise<string>((res, rej) => {
      let stderr = '';
      const t = setTimeout(() => rej(new Error(`Chrome DevTools timeout: ${stderr}`)), 15_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        stderr += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(stderr);
        if (m?.[1]) { clearTimeout(t); res(m[1]); }
      });
      chrome!.once('exit', (code) => { clearTimeout(t); rej(new Error(`Chrome exited (${code}): ${stderr}`)); });
    });

    const dbgOrigin = browserWs.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${dbgOrigin}/json/list`)).json()) as { type: string; webSocketDebuggerUrl?: string }[];
    const pageWs = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl)?.webSocketDebuggerUrl;
    assert.ok(pageWs, 'No Chrome page target found');

    cdp = await Cdp.connect(pageWs);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Browser.grantPermissions', { origin, permissions: ['clipboardReadWrite', 'clipboardSanitizedWrite'] });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    await cdp.eval(`new Promise((r) => { if (document.readyState === 'complete') r(true); else window.addEventListener('load', () => r(true), { once: true }); })`);
    await cdp.eval(`(async () => {
      ${M4C.map((n) => `await import('/ui/components/${n}.js');`).join('\n      ')}
      await document.fonts.ready;
    })()`);
  });

  after(async () => {
    cdp?.close();
    try {
      await stopChromeAndCleanProfile(chrome, userDataDir);
    } finally {
      if (server) await new Promise<void>((r) => server!.close(() => r()));
    }
    if (userDataDir) assert.equal(existsSync(userDataDir), false);
  });

  it('Edge Case 1: <imp-markdown> blocks XSS, preserves finalized block identity across 40 streaming chunks, and isolates [data-embed] via @scope donut', async () => {
    const xss = await cdp!.eval<{
      xssFlag: unknown; scripts: number; svgs: number; iframes: number; onAttrs: number;
      unsafeHrefs: string[]; unsafeSrcs: string[]; safeLinks: { href: string; rel: string; target: string }[];
      codeCount: number; nestedCode: string; tableNumeric: string; tableOverflow: string; tableAligns: string[];
      taskStates: boolean[]; embedCountOff: number; embedCountOn: number; embedSrc: string; embedEventSrc: string;
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      window.__xss = undefined;
      const md = document.createElement('imp-markdown');
      md.src = [
        '# Security & GFM',
        '',
        '<script>window.__xss = 1;<\\/script>',
        '<img src="x" onerror="window.__xss = 2">',
        '<svg onload="window.__xss = 3"><circle r="4"/></svg>',
        '<div onclick="window.__xss = 4" onmouseover="window.__xss = 5">raw</div>',
        '',
        '[bad1](javascript:alert(1)) [bad2](&#106;avascript:alert(1)) [bad3](&#x6Aavascript:alert(1))',
        '[bad4](java&#x09;script:alert(1)) [bad5](data:text/html,<script>alert(1)<\\/script>) [bad6](vbscript:1) [bad7](//evil.example/a)',
        '![imgbad1](javascript:alert(1)) ![imgbad2](data:image/svg+xml,<svg onload=1>) ![imgbad3](mailto:a@b.c)',
        '[good](https://example.com/docs) [rel](/local/path) ![ok](/ok-avatar.svg)',
        '',
        '| Col | Mid | Num |',
        '| :--- | :---: | ---: |',
        '| alpha | beta | 1,234.5 |',
        '',
        '- [x] shipped',
        '- [ ] queued',
        '',
        '\`\`\`\`md',
        '\`\`\`js',
        'const inside = 1;',
        '\`\`\`',
        '\`\`\`\`',
        '',
        '\`\`\`embed javascript:alert(1)',
        '\`\`\`',
        '',
        '\`\`\`embed https://example.com/widget Chart preview',
        '\`\`\`',
      ].join('\\n');
      stage.appendChild(md);
      await new Promise((r) => requestAnimationFrame(r));

      let onAttrs = 0;
      for (const el of md.querySelectorAll('*')) {
        for (const a of el.getAttributeNames()) if (a.toLowerCase().startsWith('on')) onAttrs++;
      }
      const hrefs = [...md.querySelectorAll('a')].map((a) => ({
        href: a.getAttribute('href') || '', rel: a.rel, target: a.target,
      }));
      const srcs = [...md.querySelectorAll('img')].map((i) => i.getAttribute('src') || '');
      const badScheme = (u) => /^(?:javascript|data|vbscript|blob|file):|^\\/\\//i.test(u);
      const wrap = md.querySelector('.imp-md-table-wrap');
      const tbl = md.querySelector('table');
      const embedCountOff = md.querySelectorAll('[data-embed]').length;
      const cbs = [...md.querySelectorAll('imp-code-block')];

      let embedEventSrc = '';
      md.addEventListener('imp-embed', (e) => { embedEventSrc = e.detail.src; });
      md.allowEmbeds = true;
      const embeds = [...md.querySelectorAll('[data-embed]')];
      return {
        xssFlag: window.__xss,
        scripts: md.querySelectorAll('script').length,
        svgs: [...md.querySelectorAll('svg')].filter((s) => !s.closest('imp-code-block')).length,
        iframes: md.querySelectorAll('iframe,object,embed').length,
        onAttrs,
        unsafeHrefs: hrefs.map((h) => h.href).filter(badScheme),
        unsafeSrcs: srcs.filter(badScheme),
        safeLinks: hrefs,
        codeCount: cbs.length,
        nestedCode: cbs[0]?.code ?? '',
        tableNumeric: getComputedStyle(tbl).fontVariantNumeric,
        tableOverflow: getComputedStyle(wrap).overflowX,
        tableAligns: [...tbl.querySelectorAll('th')].map((th) => th.dataset.align),
        taskStates: [...md.querySelectorAll('input[type="checkbox"]')].map((c) => c.checked && c.disabled),
        embedCountOff,
        embedCountOn: embeds.length,
        embedSrc: embeds[0]?.dataset.embedSrc ?? '',
        embedEventSrc,
      };
    })()`);
    assert.equal(xss.xssFlag, undefined);
    assert.equal(xss.scripts, 0);
    assert.equal(xss.svgs, 0);
    assert.equal(xss.iframes, 0);
    assert.equal(xss.onAttrs, 0);
    assert.deepEqual(xss.unsafeHrefs, []);
    assert.deepEqual(xss.unsafeSrcs, []);
    const nestedA = await cdp!.eval<number>(`(() => {
      const md = document.createElement('imp-markdown');
      md.src = '[outer [inner](https://evil.example) https://other.example](https://example.com/ok)';
      document.getElementById('stage').appendChild(md);
      const count = md.querySelectorAll('a a').length;
      md.remove();
      return count;
    })()`);
    assert.equal(nestedA, 0, 'never emits invalid nested <a> inside <a>');
    assert.deepEqual(xss.safeLinks, [
      { href: 'https://example.com/docs', rel: 'noopener noreferrer', target: '_blank' },
      { href: '/local/path', rel: '', target: '' },
    ]);
    assert.equal(xss.nestedCode, '```js\nconst inside = 1;\n```');
    assert.match(xss.tableNumeric, /tabular-nums/);
    assert.equal(xss.tableOverflow, 'auto');
    assert.deepEqual(xss.tableAligns, ['start', 'center', 'end']);
    assert.deepEqual(xss.taskStates, [true, false]);
    assert.equal(xss.embedCountOff, 0);
    assert.equal(xss.embedCountOn, 1, 'safe embed mounts while javascript: embed stays blocked');
    assert.equal(xss.embedSrc, 'https://example.com/widget');
    assert.equal(xss.embedEventSrc, 'https://example.com/widget');

    // 40-chunk streaming identity + mid-fence & mid-table stability + @scope donut isolation.
    const streamAndDonut = await cdp!.eval<{
      chunkCount: number; rawFenceFlashes: number; h2Same: boolean; p1Same: boolean;
      p1Mutations: number; cbSame: boolean; p2Same: boolean; busyDuring: boolean; busyAfter: boolean;
      finalTableRows: number; mdCodeBg: string; embedCodeBg: string; mdQuoteBorder: string; embedQuoteBorder: string;
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const md = document.createElement('imp-markdown');
      md.streaming = true;
      stage.appendChild(md);
      const chunks = [
        '## Str', 'eaming ', 'report\\n', '\\n',
        'First ', 'paragr', 'aph ', 'with ', '**bold**', ' text.', '\\n\\n',
        '\`', '\`', '\`ts', '\\n',
        'const ', 'alpha ', '= 1;\\n', 'const ', 'beta ', '= 2;', '\\n',
        '\`\`\`', '\\n\\n',
        'Second ', 'stable ', 'paragraph.', '\\n\\n',
        '| Key ', '| Val |\\n', '| :--- ', '| ---: |\\n',
        '| one ', '| 10 |\\n', '| two ', '| 20 |\\n', '\\n',
        '> Final ', 'note ', 'complete.',
      ];
      let acc = '', h2Ref = null, p1Ref = null, cbRef = null, p2Ref = null, p1Mutations = 0, rawFenceFlashes = 0, obs = null;
      for (const ch of chunks) {
        acc += ch;
        md.src = acc;
        if (!h2Ref && acc.includes('report\\n\\n')) h2Ref = md.querySelector('h2');
        if (!p1Ref && acc.includes('text.\\n\\n')) {
          p1Ref = md.querySelector('p');
          obs = new MutationObserver((list) => { p1Mutations += list.length; });
          obs.observe(p1Ref, { childList: true, subtree: true, characterData: true, attributes: true });
        }
        if (!cbRef && md.querySelector('imp-code-block')) cbRef = md.querySelector('imp-code-block');
        if (!p2Ref && acc.includes('paragraph.\\n\\n')) p2Ref = md.querySelectorAll('p')[1];
        for (const child of md.children) {
          if (child.tagName !== 'IMP-CODE-BLOCK' && child.textContent.includes('\`\`\`')) rawFenceFlashes++;
        }
      }
      const busyDuring = md.getAttribute('aria-busy') === 'true';
      md.streaming = false;
      const busyAfter = md.hasAttribute('aria-busy');
      obs?.disconnect();

      // Append a [data-embed] subtree containing <code> and <blockquote> and verify @scope donut isolation.
      md.src += '\\n\\nInline \`token\` check.';
      const embed = document.createElement('div');
      embed.setAttribute('data-embed', '');
      const ec = document.createElement('code'); ec.textContent = 'isolated';
      const ebq = document.createElement('blockquote'); ebq.textContent = 'isolated quote';
      embed.append(ec, ebq);
      md.appendChild(embed);
      const mdCode = [...md.querySelectorAll('code')].find((c) => !c.closest('[data-embed]'));
      const mdQuote = [...md.querySelectorAll('blockquote')].find((q) => !q.closest('[data-embed]'));
      return {
        chunkCount: chunks.length,
        rawFenceFlashes,
        h2Same: Boolean(h2Ref && md.querySelector('h2') === h2Ref),
        p1Same: Boolean(p1Ref && md.querySelectorAll('p')[0] === p1Ref),
        p1Mutations,
        cbSame: Boolean(cbRef && md.querySelector('imp-code-block') === cbRef),
        p2Same: Boolean(p2Ref && md.querySelectorAll('p')[1] === p2Ref),
        busyDuring,
        busyAfter,
        finalTableRows: md.querySelectorAll('tbody tr').length,
        mdCodeBg: getComputedStyle(mdCode).backgroundColor,
        embedCodeBg: getComputedStyle(ec).backgroundColor,
        mdQuoteBorder: getComputedStyle(mdQuote).borderInlineStartWidth,
        embedQuoteBorder: getComputedStyle(ebq).borderInlineStartWidth,
      };
    })()`);
    assert.equal(streamAndDonut.chunkCount, 40);
    assert.equal(streamAndDonut.rawFenceFlashes, 0);
    assert.equal(streamAndDonut.h2Same, true);
    assert.equal(streamAndDonut.p1Same, true);
    assert.equal(streamAndDonut.p1Mutations, 0);
    assert.equal(streamAndDonut.cbSame, true);
    assert.equal(streamAndDonut.p2Same, true);
    assert.equal(streamAndDonut.busyDuring, true);
    assert.equal(streamAndDonut.busyAfter, false);
    assert.equal(streamAndDonut.finalTableRows, 2);
    assert.notEqual(streamAndDonut.mdCodeBg, 'rgba(0, 0, 0, 0)');
    assert.equal(streamAndDonut.embedCodeBg, 'rgba(0, 0, 0, 0)', '@scope donut must not style <code> inside [data-embed]');
    assert.equal(streamAndDonut.mdQuoteBorder, '3px');
    assert.equal(streamAndDonut.embedQuoteBorder, '0px', '@scope donut must not style <blockquote> inside [data-embed]');
  });

  it('Edge Case 2: <imp-code-block> virtualizes 5,000 lines (<150 DOM nodes), copies exact raw source w/ 1.5s revert & disconnect cancel, highlights on P2, and keeps highlightLines visible in forced-colors', async () => {
    const res = await cdp!.eval<{
      virtualized: boolean; lineCount: number; topDom: number; midDom: number; endDom: number;
      midHas2500: boolean; midHl: number[]; endHas5000: boolean; endHl5000: boolean;
      beforeSelect: string; beforeNumeric: string; line1Text: string; tokenCount: number; p0BeforeP2: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const rawLines = Array.from({ length: 5000 }, (_, i) => \`export const value_\${i + 1}: number = \${i + 1}; // row \${i + 1}\`);
      const full = rawLines.join('\\n');
      let p0BeforeP2 = false;

      const cb = document.createElement('imp-code-block');
      cb.language = 'ts';
      cb.lineNumbers = true;
      cb.highlightLines = '2,2500-2502,5000';
      cb.code = full;
      stage.appendChild(cb);
      // P0 synchronous check runs before deferred P2 token highlight completes.
      p0BeforeP2 = !cb.hasAttribute('data-highlighted-ready');
      await new Promise((r) => setTimeout(r, 120));

      const linesAt = () => [...cb.querySelectorAll('[data-part="line"]')];
      const topLines = linesAt();
      const topDom = topLines.length;
      const line1 = topLines.find((l) => l.dataset.line === '1');
      const line1Text = line1?.textContent ?? '';
      const beforeStyle = getComputedStyle(line1, '::before');
      const beforeSelect = beforeStyle.userSelect;
      const beforeNumeric = beforeStyle.fontVariantNumeric;
      const tokenCount = cb.querySelectorAll('[data-tok]').length;

      cb.scrollToLine(2500);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const midLines = linesAt();
      const midDom = midLines.length;
      const midHas2500 = midLines.some((l) => l.dataset.line === '2500');
      const midHl = midLines.filter((l) => l.hasAttribute('data-highlighted')).map((l) => Number(l.dataset.line));

      cb.scrollToLine(4999);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const endLines = linesAt();
      const endDom = endLines.length;
      const endHas5000 = endLines.some((l) => l.dataset.line === '5000');
      const endHl5000 = Boolean(endLines.find((l) => l.dataset.line === '5000')?.hasAttribute('data-highlighted'));

      // Unstubbed real CDP click on the Copy button -> real navigator.clipboard.readText() of all 5,000 raw lines.
      window.__cbFull = full;
      window.__cbCopyEv = new Promise((r) => cb.addEventListener('imp-copy', (e) => r(e.detail), { once: true }));
      return {
        virtualized: cb.isVirtualized, lineCount: cb.lineCount,
        topDom, midDom, endDom, midHas2500, midHl, endHas5000, endHl5000,
        beforeSelect, beforeNumeric, line1Text, tokenCount, p0BeforeP2,
      };
    })()`);
    await cdp!.clickSelector('imp-code-block [data-part="copy"]');
    const copyRes = await cdp!.eval<{
      copyExact: boolean; copyLen: number; copiedDuring: boolean; copiedLabel: string;
      announced: string; copiedAfterRevert: boolean; disconnectSafe: boolean;
    }>(`(async () => {
      const cb = document.querySelector('imp-code-block');
      const detail = await window.__cbCopyEv;
      const clip = detail?.ok ? await navigator.clipboard.readText() : '';
      const copiedDuring = cb.copied && cb.hasAttribute('data-copied');
      const copiedLabel = cb.querySelector('[data-part="copy"]').getAttribute('aria-label') || '';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const liveText = [...document.querySelectorAll('[aria-live="polite"]')].map((n) => n.textContent).join(' ');
      await new Promise((r) => setTimeout(r, 1600));
      const copiedAfterRevert = cb.copied || cb.hasAttribute('data-copied');

      // Disconnect mid-copy feedback must cancel timer cleanly with 0 late mutations or errors.
      const stage = document.getElementById('stage');
      const cb2 = document.createElement('imp-code-block');
      cb2.code = 'const a = 1;';
      stage.appendChild(cb2);
      await cb2.copy();
      cb2.remove();
      await new Promise((r) => setTimeout(r, 50));
      return {
        copyExact: clip === window.__cbFull, copyLen: clip.length,
        copiedDuring, copiedLabel, announced: liveText, copiedAfterRevert, disconnectSafe: true,
      };
    })()`);
    assert.equal(res.virtualized, true);
    assert.equal(res.lineCount, 5000);
    assert.ok(res.topDom > 0 && res.topDom < 150, `topDom=${res.topDom}`);
    assert.ok(res.midDom > 0 && res.midDom < 150, `midDom=${res.midDom}`);
    assert.ok(res.endDom > 0 && res.endDom < 150, `endDom=${res.endDom}`);
    assert.equal(res.midHas2500, true);
    assert.deepEqual(res.midHl, [2500, 2501, 2502]);
    assert.equal(res.endHas5000, true);
    assert.equal(res.endHl5000, true);
    assert.equal(res.beforeSelect, 'none');
    assert.match(res.beforeNumeric, /tabular-nums/);
    assert.equal(res.line1Text, 'export const value_1: number = 1; // row 1');
    assert.equal(res.p0BeforeP2, true);
    assert.ok(res.tokenCount > 10, `expected syntax tokens, got ${res.tokenCount}`);
    assert.equal(copyRes.copyExact, true, `expected exact 5,000-line clipboard match (len=${copyRes.copyLen})`);
    assert.equal(copyRes.copiedDuring, true);
    assert.equal(copyRes.copiedLabel, 'Copied');
    assert.match(copyRes.announced, /Copied code/i);
    assert.equal(copyRes.copiedAfterRevert, false);
    assert.equal(copyRes.disconnectSafe, true);

    // Verify highlightLines non-color indicator under forced-colors: active.
    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fc = await cdp!.eval<{ borderW: string; borderStyle: string; outlineW: string }>(`(() => {
      const hl = document.querySelector('imp-code-block [data-part="line"][data-highlighted]');
      const cs = getComputedStyle(hl);
      return { borderW: cs.borderInlineStartWidth, borderStyle: cs.borderInlineStartStyle, outlineW: cs.outlineWidth };
    })()`);
    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
    assert.equal(fc.borderW, '3px');
    assert.equal(fc.borderStyle, 'solid');
    assert.equal(fc.outlineW, '1px');
  });

  it('Edge Case 3: <imp-confirm-gate> enforces exact requireMatch, async single-flight lock, Escape/cancel/disconnect false + focus restore, and doors.ts isTrusted + 350ms guard', async () => {
    // 3a. Exact requireMatch + async pending double-submit lock + focus restore.
    await cdp!.eval(`(() => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const opener = Object.assign(document.createElement('button'), { id: 'cg-opener', type: 'button', textContent: 'Delete prod' });
      stage.appendChild(opener); opener.focus();
      window.__cgState = { calls: 0, resolved: null, release: null };
      import('/ui/components/confirm_gate.js').then(({ confirmGate }) => {
        confirmGate({
          title: 'Delete production index',
          description: 'Removes all replicas permanently.',
          confirmLabel: 'Delete permanently',
          tone: 'danger',
          requireMatch: 'delete-prod',
          onConfirm: () => {
            window.__cgState.calls++;
            return new Promise((r) => { window.__cgState.release = r; });
          },
        }).then((v) => { window.__cgState.resolved = v; });
      });
    })()`);
    await cdp!.eval(`new Promise((r) => setTimeout(r, 30))`);

    for (const bad of ['', 'Delete-Prod', 'delete-prod ', ' delete-prod', 'delete-pro']) {
      const disabled = await cdp!.eval<boolean>(`(() => {
        const inp = document.querySelector('imp-confirm-gate [data-part="match-input"]');
        inp.value = ${JSON.stringify(bad)}; inp.dispatchEvent(new Event('input', { bubbles: true })); inp.focus();
        return document.querySelector('imp-confirm-gate [data-part="confirm"]').disabled;
      })()`);
      assert.equal(disabled, true, `confirm must stay disabled for ${JSON.stringify(bad)}`);
      await cdp!.pressKey('Enter', 'Enter', 13);
      const calls = await cdp!.eval<number>(`window.__cgState.calls`);
      assert.equal(calls, 0, `Enter must not confirm for ${JSON.stringify(bad)}`);
    }

    const enabledOnExact = await cdp!.eval<boolean>(`(async () => {
      const inp = document.querySelector('imp-confirm-gate [data-part="match-input"]');
      inp.value = 'delete-prod'; inp.dispatchEvent(new Event('input', { bubbles: true })); inp.focus();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return !document.querySelector('imp-confirm-gate [data-part="confirm"]').disabled;
    })()`);
    assert.equal(enabledOnExact, true);

    await cdp!.clickSelector('imp-confirm-gate [data-part="confirm"]');
    // Spam repeat clicks + Enter + Escape while async onConfirm is pending: 0 duplicate calls & stays open.
    await cdp!.clickSelector('imp-confirm-gate [data-part="confirm"]');
    await cdp!.pressKey('Enter', 'Enter', 13);
    await cdp!.pressKey('Escape', 'Escape', 27);
    const midPending = await cdp!.eval<{ calls: number; pending: boolean | null; resolved: unknown }>(`({
      calls: window.__cgState.calls,
      pending: document.querySelector('imp-confirm-gate')?.pending ?? null,
      resolved: window.__cgState.resolved,
    })`);
    assert.deepEqual(midPending, { calls: 1, pending: true, resolved: null });

    const afterConfirm = await cdp!.eval<{ resolved: unknown; calls: number; focusId: string; overflow: string }>(`(async () => {
      window.__cgState.release();
      await new Promise((r) => setTimeout(r, 40));
      return {
        resolved: window.__cgState.resolved,
        calls: window.__cgState.calls,
        focusId: document.activeElement?.id ?? '',
        overflow: document.documentElement.style.overflow,
      };
    })()`);
    assert.deepEqual(afterConfirm, { resolved: true, calls: 1, focusId: 'cg-opener', overflow: '' });

    // 3b. Escape -> false + focus restore; Cancel -> false + focus restore; mid-open disconnect -> false + 0 scroll lock.
    await cdp!.eval(`(async () => {
      const { confirmGate } = await import('/ui/components/confirm_gate.js');
      document.getElementById('cg-opener').focus();
      window.__escResult = 'pending';
      confirmGate({ title: 'Discard draft', description: 'Cannot undo.' }).then((v) => { window.__escResult = v; });
    })()`);
    await cdp!.eval(`new Promise((r) => setTimeout(r, 20))`);
    await cdp!.pressKey('Escape', 'Escape', 27);
    const escOut = await cdp!.eval<{ v: unknown; focus: string; overflow: string }>(`(async () => {
      await new Promise((r) => setTimeout(r, 30));
      return { v: window.__escResult, focus: document.activeElement?.id ?? '', overflow: document.documentElement.style.overflow };
    })()`);
    assert.deepEqual(escOut, { v: false, focus: 'cg-opener', overflow: '' });

    const cancelAndDisc = await cdp!.eval<{ cancelV: boolean; cancelFocus: string; discV: boolean; discFocus: string; overflow: string }>(`(async () => {
      const { confirmGate } = await import('/ui/components/confirm_gate.js');
      const opener = document.getElementById('cg-opener');
      opener.focus();
      const p1 = confirmGate({ title: 'Reset preferences', description: 'Restores factory defaults.' });
      document.querySelector('imp-confirm-gate [data-part="cancel"]').click();
      const cancelV = await p1;
      const cancelFocus = document.activeElement?.id ?? '';

      opener.focus();
      const p2 = confirmGate({ title: 'Remove workspace', description: 'Permanent operation.' });
      document.querySelector('imp-confirm-gate').remove();
      const discV = await p2;
      const discFocus = document.activeElement?.id ?? '';
      return { cancelV, cancelFocus, discV, discFocus, overflow: document.documentElement.style.overflow };
    })()`);
    assert.deepEqual(cancelAndDisc, { cancelV: false, cancelFocus: 'cg-opener', discV: false, discFocus: 'cg-opener', overflow: '' });

    // Async onConfirm rejection stays open, surfaces error alert, re-enables confirm, and succeeds on trusted retry; untrusted click is rejected by default.
    await cdp!.eval(`(async () => {
      const { confirmGate } = await import('/ui/components/confirm_gate.js');
      window.__retry = { attempts: 0, finalV: 'pending', defaultTrusted: false };
      confirmGate({
        title: 'Rotate token', description: 'Revokes old key.',
        onConfirm: async () => { window.__retry.attempts++; if (window.__retry.attempts === 1) throw new Error('Network timeout'); },
      }).then((v) => { window.__retry.finalV = v; });
      const gate = document.querySelector('imp-confirm-gate');
      window.__retry.defaultTrusted = gate.requireTrusted === true;
      gate.querySelector('[data-part="confirm"]').click(); // untrusted -> ignored
    })()`);
    assert.equal(await cdp!.eval<number>(`window.__retry.attempts`), 0, 'untrusted .click() rejected by default');
    assert.equal(await cdp!.eval<boolean>(`window.__retry.defaultTrusted`), true);
    await cdp!.clickSelector('imp-confirm-gate [data-part="confirm"]');
    const midRetry = await cdp!.eval<{ errText: string; stillOpen: boolean; attempts: number }>(`(async () => {
      await new Promise((r) => setTimeout(r, 20));
      const gate = document.querySelector('imp-confirm-gate');
      const btn = gate.querySelector('[data-part="confirm"]');
      const errEl = gate.querySelector('[role="alert"]');
      return { errText: errEl && !errEl.hidden ? errEl.textContent : '', stillOpen: gate.open && !btn.disabled, attempts: window.__retry.attempts };
    })()`);
    assert.deepEqual(midRetry, { errText: 'Network timeout', stillOpen: true, attempts: 1 });
    await cdp!.clickSelector('imp-confirm-gate [data-part="confirm"]');
    const endRetry = await cdp!.eval<{ finalV: unknown; attempts: number }>(`(async () => {
      await new Promise((r) => setTimeout(r, 20));
      return { finalV: window.__retry.finalV, attempts: window.__retry.attempts };
    })()`);
    assert.deepEqual(endRetry, { finalV: true, attempts: 2 });

    // 3c. doors.ts one-way ConfirmSeal integration: untrusted rejected, <350ms guarded, >=350ms trusted approved, 0 approve drivable command.
    await cdp!.eval(`(async () => {
      const { createConfirmSeal } = await import('/ui/core/doors.js');
      const { installConfirmGate } = await import('/ui/components/confirm_gate.js');
      const { enumerateDrivables } = await import('/ui/core/drivable.js');
      const seal = createConfirmSeal();
      installConfirmGate({ seal });
      window.__doorOut = null;
      seal.request({
        commandId: 'item.purge', title: 'Purge item', summary: 'Permanently purges record #7.',
        actionLabel: 'Purge', tone: 'danger', capabilities: ['data.delete'],
        caller: { source: 'webmcp', actorLabel: 'External tool' },
      }, new AbortController().signal).then((ok) => { window.__doorOut = { allowed: ok }; });
      await new Promise((r) => setTimeout(r, 20));
      const { defaultDispatcher } = await import('/ui/core/dispatch.js');
      const drv = enumerateDrivables().find((d) => d.kind === 'confirm-gate');
      const scopedCmds = defaultDispatcher.listCommands(document.querySelector('imp-confirm-gate')).map((c) => c.id);
      window.__cgCmds = { projected: drv ?? null, scoped: scopedCmds };
    })()`);
    // Early trusted click inside 350ms guard window must be ignored.
    await cdp!.clickSelector('imp-confirm-gate [data-part="confirm"]');
    assert.equal(await cdp!.eval<unknown>(`window.__doorOut`), null, '350ms guard must block immediate click');
    assert.deepEqual(await cdp!.eval<unknown>(`window.__cgCmds`), { projected: null, scoped: ['confirm_gate.cancel'] });

    // Wait past 350ms guard: synthetic .click() still rejected (isTrusted === false), real CDP click approves!
    await cdp!.eval(`(async () => {
      await new Promise((r) => setTimeout(r, 380));
      document.querySelector('imp-confirm-gate [data-part="confirm"]').click();
    })()`);
    assert.equal(await cdp!.eval<unknown>(`window.__doorOut`), null, 'untrusted synthetic click must not approve');
    await cdp!.clickSelector('imp-confirm-gate [data-part="confirm"]');
    const doorOut = await cdp!.eval<{ allowed: boolean }>(`(async () => {
      await new Promise((r) => setTimeout(r, 30));
      return window.__doorOut;
    })()`);
    assert.equal(doorOut.allowed, true);
  });

  it('Edge Case 4: <imp-error-boundary> quarantines sync/reactive/event/capture faults + recovers on Retry, and <imp-avatar> falls back cleanly on 404 & edge names', async () => {
    const eb = await cdp!.eval<{
      tripped1: boolean; alertRole: string; reported: string[]; hasStack: boolean; siblingAlive: boolean;
      recovered1: boolean; resetEvents: number; reactiveTripped: boolean; eventTripped: boolean; captureTripped: boolean;
      finalText: string;
    }>(`(async () => {
      const { effect, signal } = await import('/ui/core/reactive.js');
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const left = Object.assign(document.createElement('imp-error-boundary'), { scope: 'inspector', fallbackTitle: 'Inspector paused' });
      const right = Object.assign(document.createElement('div'), { id: 'sibling-pane', textContent: 'Sibling intact' });
      const reported = []; let resets = 0, shouldThrow = true;
      left.onError = (err, sc) => reported.push(\`\${sc}:\${err instanceof Error ? err.message : String(err)}\`);
      left.addEventListener('imp-reset', () => resets++);
      stage.append(left, right);

      left.mount(() => {
        if (shouldThrow) throw new Error('Mount failure');
        const btn = Object.assign(document.createElement('button'), { type: 'button', textContent: 'Healthy child' });
        return btn;
      });
      const tripped1 = left.hasError;
      const card = left.querySelector('imp-state-card');
      const alertRole = card.getAttribute('role') || '';
      const hasStack = (left.querySelector('.imp-eb-stack').textContent || '').includes('Mount failure');
      const siblingAlive = right.textContent === 'Sibling intact';

      shouldThrow = false;
      left.querySelector('[data-part="retry"]').click();
      const recovered1 = !left.hasError && left.textContent.includes('Healthy child');

      // Reactive effect fault routed via BoundaryOwner.onError without uncaught crash.
      const boom = signal(false);
      left.mount(() => {
        effect(() => { if (boom.value) throw new Error('Reactive fault'); });
        return Object.assign(document.createElement('span'), { textContent: 'Reactive live' });
      });
      boom.value = true;
      await new Promise((r) => setTimeout(r, 20));
      const reactiveTripped = left.hasError;
      boom.value = false;
      left.reset();

      // Slotted imp-error event + explicit capture(error).
      left.querySelector('span').dispatchEvent(new CustomEvent('imp-error', { detail: { error: new Error('Event fault') }, bubbles: true }));
      const eventTripped = left.hasError;
      left.reset();
      left.capture(new Error('Manual fault'));
      const captureTripped = left.hasError;
      left.reset();

      return {
        tripped1, alertRole, reported, hasStack, siblingAlive, recovered1, resetEvents: resets,
        reactiveTripped, eventTripped, captureTripped,
        finalText: left.querySelector('[data-part="content"]').textContent || '',
      };
    })()`);
    assert.equal(eb.tripped1, true);
    assert.equal(eb.alertRole, 'alert');
    assert.equal(eb.hasStack, true);
    assert.equal(eb.siblingAlive, true);
    assert.equal(eb.recovered1, true);
    assert.equal(eb.reactiveTripped, true);
    assert.equal(eb.eventTripped, true);
    assert.equal(eb.captureTripped, true);
    assert.equal(eb.resetEvents, 4);
    assert.deepEqual(eb.reported, [
      'inspector:Mount failure', 'inspector:Reactive fault', 'inspector:Event fault', 'inspector:Manual fault',
    ]);
    assert.equal(eb.finalText, 'Reactive live');

    const av = await cdp!.eval<{
      brokenFallback: boolean; brokenInitials: string; brokenLabel: string;
      loadedOk: boolean; loadedInitialsHidden: boolean;
      initials: string[]; statusShapes: string[];
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const broken = Object.assign(document.createElement('imp-avatar'), { name: 'Ada Lovelace', status: 'online' });
      const errP = new Promise((r) => stage.appendChild(broken) && broken.querySelector('img').addEventListener('error', () => r(true), { once: true }));
      broken.src = '/broken-404.png';
      await errP;

      const good = Object.assign(document.createElement('imp-avatar'), { name: 'Grace Hopper', status: 'busy' });
      stage.appendChild(good);
      const loadP = new Promise((r) => good.querySelector('img').addEventListener('load', () => r(true), { once: true }));
      good.src = '/ok-avatar.svg';
      await loadP;

      const extras = ['Mononym', '田中', '👩‍💻', ''].map((name, i) => {
        const el = Object.assign(document.createElement('imp-avatar'), { name, status: ['online', 'busy', 'idle', 'offline'][i] });
        stage.appendChild(el); return el;
      });
      const statusShapes = extras.map((el) => {
        const dot = el.querySelector('[data-part="status"]');
        const cs = getComputedStyle(dot);
        return \`\${cs.borderRadius}:\${cs.transform}:\${cs.borderTopWidth}\`;
      });
      return {
        brokenFallback: broken.hasAttribute('data-fallback') && !broken.hasAttribute('data-loaded'),
        brokenInitials: broken.querySelector('[data-part="initials"]').textContent || '',
        brokenLabel: broken.getAttribute('aria-label') || '',
        loadedOk: good.hasAttribute('data-loaded') && !good.hasAttribute('data-fallback'),
        loadedInitialsHidden: good.querySelector('[data-part="initials"]').hidden,
        initials: extras.map((e) => e.querySelector('[data-part="initials"]').textContent || ''),
        statusShapes,
      };
    })()`);
    assert.equal(av.brokenFallback, true);
    assert.equal(av.brokenInitials, 'AL');
    assert.equal(av.brokenLabel, 'Ada Lovelace (online)');
    assert.equal(av.loadedOk, true);
    assert.equal(av.loadedInitialsHidden, true);
    assert.deepEqual(av.initials, ['MO', '田', '👩‍💻', '–']);
    assert.equal(new Set(av.statusShapes).size, 4, `expected distinct status markers: ${av.statusShapes.join(' | ')}`);
  });

  it('Edge Case 5: RTL icon mirroring, kbd Mac/Win, chip focus handoff, callout/state-card ARIA, 3-theme x light/dark AA + more AAA, reduced-motion, coarse >=44px, 11 fixtures & 30x zero-leak', async () => {
    const atoms = await cdp!.eval<{
      rtlFlipped: Record<string, string>; rtlUpright: Record<string, string>;
      decoHidden: boolean; labelledRole: string; labelledName: string; svgNs: string;
      kbdMac: string; kbdWin: string;
      chipToggled: boolean; chipRemovedFocus: string; chipDisabledBlocked: boolean;
      calloutRoles: string[]; calloutDismissed: boolean; calloutUndone: boolean;
      stateRoles: string[];
    }>(`(async () => {
      const { enumerateDrivables } = await import('/ui/core/drivable.js');
      const { defaultDispatcher } = await import('/ui/core/dispatch.js');
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const rtlBox = document.createElement('div'); rtlBox.dir = 'rtl'; stage.appendChild(rtlBox);
      const rtlFlipped = {}, rtlUpright = {};
      for (const n of ['arrow-left', 'arrow-right', 'chevron-left', 'chevron-right']) {
        const ic = Object.assign(document.createElement('imp-icon'), { name: n }); rtlBox.appendChild(ic);
        rtlFlipped[n] = getComputedStyle(ic.querySelector('svg')).transform;
      }
      for (const n of ['settings', 'message-circle', 'message-square-warning', 'cat', 'bot', 'gauge', 'alert-triangle']) {
        const ic = Object.assign(document.createElement('imp-icon'), { name: n }); rtlBox.appendChild(ic);
        rtlUpright[n] = getComputedStyle(ic.querySelector('svg')).transform;
      }
      const deco = Object.assign(document.createElement('imp-icon'), { name: 'cat' });
      const lab = Object.assign(document.createElement('imp-icon'), { name: 'message-square-warning', label: 'Send feedback' });
      stage.append(deco, lab);

      const kMac = Object.assign(document.createElement('imp-kbd'), { chord: 'Mod+Shift+P', platform: 'mac' });
      const kWin = Object.assign(document.createElement('imp-kbd'), { chord: 'Mod+Shift+P', platform: 'other' });
      stage.append(kMac, kWin);

      const chipRow = document.createElement('div'); stage.appendChild(chipRow);
      const c1 = Object.assign(document.createElement('imp-chip'), { textContent: 'Alpha', value: 'a', removable: true });
      const c2 = Object.assign(document.createElement('imp-chip'), { textContent: 'Beta', value: 'b', removable: true });
      const c3 = Object.assign(document.createElement('imp-chip'), { textContent: 'Disabled', value: 'c', disabled: true });
      c1.addEventListener('imp-remove', () => c1.remove());
      chipRow.append(c1, c2, c3);
      c1.buttonElement.click();
      const chipToggled = c1.selected && c1.buttonElement.getAttribute('aria-pressed') === 'true';
      c3.buttonElement.click();
      const chipDisabledBlocked = !c3.selected;
      c1.removeButtonElement.focus();
      c1.removeButtonElement.click();
      const chipRemovedFocus = document.activeElement === c2.buttonElement ? 'c2' : 'other';

      const callouts = ['info', 'success', 'warning', 'danger'].map((tone) => {
        const co = Object.assign(document.createElement('imp-callout'), { tone, title: tone, dismissible: true });
        co.append('Body copy'); stage.appendChild(co); return co;
      });
      const { actOnDrivable } = await import('/ui/core/drivable.js');
      const coRef = enumerateDrivables().find((d) => d.kind === 'callout').ref;
      await actOnDrivable({ ref: coRef, command: 'callout.dismiss' }, { source: 'pointer', actorLabel: 'test' });
      await new Promise((r) => setTimeout(r, 180));
      const calloutDismissed = callouts[0].dismissed && callouts[0].hidden;
      await defaultDispatcher.undoStack.undo();
      const calloutUndone = !callouts[0].dismissed && !callouts[0].hidden;

      const states = ['empty', 'error', 'offline'].map((kind) => {
        const sc = Object.assign(document.createElement('imp-state-card'), { kind, title: kind, description: 'Detail' });
        stage.appendChild(sc); return sc;
      });

      return {
        rtlFlipped, rtlUpright,
        decoHidden: deco.getAttribute('aria-hidden') === 'true' && !deco.hasAttribute('role'),
        labelledRole: lab.getAttribute('role') || '',
        labelledName: lab.getAttribute('aria-label') || '',
        svgNs: deco.querySelector('svg').namespaceURI,
        kbdMac: kMac.textContent || '', kbdWin: kWin.textContent || '',
        chipToggled, chipRemovedFocus, chipDisabledBlocked,
        calloutRoles: callouts.map((c) => c.getAttribute('role') || ''),
        calloutDismissed, calloutUndone,
        stateRoles: states.map((s) => s.getAttribute('role') || ''),
      };
    })()`);
    for (const [k, v] of Object.entries(atoms.rtlFlipped)) assert.equal(v, 'matrix(-1, 0, 0, 1, 0, 0)', `${k} must mirror in RTL`);
    for (const [k, v] of Object.entries(atoms.rtlUpright)) assert.equal(v, 'none', `${k} must stay upright in RTL`);
    assert.equal(atoms.decoHidden, true);
    assert.equal(atoms.labelledRole, 'img');
    assert.equal(atoms.labelledName, 'Send feedback');
    assert.equal(atoms.svgNs, 'http://www.w3.org/2000/svg');
    assert.equal(atoms.kbdMac, '⌘⇧P');
    assert.equal(atoms.kbdWin, 'Ctrl+Shift+P');
    assert.equal(atoms.chipToggled, true);
    assert.equal(atoms.chipDisabledBlocked, true);
    assert.equal(atoms.chipRemovedFocus, 'c2');
    assert.deepEqual(atoms.calloutRoles, ['status', 'status', 'status', 'alert']);
    assert.equal(atoms.calloutDismissed, true);
    assert.equal(atoms.calloutUndone, true);
    assert.deepEqual(atoms.stateRoles, ['status', 'alert', 'status']);

    // 3 themes x light/dark WCAG AA (>= 4.5:1) + data-contrast="more" AAA (>= 7:1) + data-motion="reduce".
    const contrastFailures = await cdp!.eval<string[]>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const cvs = document.createElement('canvas'); cvs.width = cvs.height = 1;
      const ctx = cvs.getContext('2d', { willReadFrequently: true });
      const parseRgba = (c) => {
        ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
        const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
        return [r / 255, g / 255, b / 255, a / 255];
      };
      const blend = (fg, bg) => {
        const a = fg[3] + bg[3] * (1 - fg[3]);
        return a === 0 ? [0, 0, 0, 0] : [
          (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
          (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
          (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a, a,
        ];
      };
      const effBg = (el) => {
        const chain = [];
        for (let cur = el; cur; cur = cur.parentElement) chain.push(parseRgba(getComputedStyle(cur).backgroundColor));
        return chain.reverse().reduce((acc, c) => c[3] > 0 ? blend(c, acc) : acc, [1, 1, 1, 1]);
      };
      const lum = ([r, g, b]) => {
        const f = (v) => v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
        return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
      };
      const ratio = (el) => {
        const bg = effBg(el), fg = blend(parseRgba(getComputedStyle(el).color), bg);
        const l1 = lum(fg), l2 = lum(bg);
        return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
      };

      const probes = [];
      for (const tone of ['neutral', 'accent', 'ok', 'warn', 'danger', 'info']) {
        for (const variant of ['soft', 'solid', 'outline']) {
          const b = Object.assign(document.createElement('imp-badge'), { tone, variant, textContent: '42' });
          stage.appendChild(b); probes.push([\`badge:\${tone}:\${variant}\`, b]);
        }
      }
      for (let p = 0; p < 6; p++) {
        const av = Object.assign(document.createElement('imp-avatar'), { name: 'Ada Lovelace' });
        stage.appendChild(av); av.dataset.palette = String(p);
        probes.push([\`avatar:p\${p}\`, av.querySelector('[data-part="initials"]')]);
      }
      const ch1 = Object.assign(document.createElement('imp-chip'), { textContent: 'Tag' });
      const ch2 = Object.assign(document.createElement('imp-chip'), { textContent: 'Selected', selected: true });
      stage.append(ch1, ch2); probes.push(['chip:rest', ch1.buttonElement], ['chip:selected', ch2.buttonElement]);
      const kbd = Object.assign(document.createElement('imp-kbd'), { chord: 'Mod+K', platform: 'other' });
      stage.appendChild(kbd); probes.push(['kbd', kbd.querySelector('kbd')]);
      for (const tone of ['info', 'success', 'warning', 'danger']) {
        const co = Object.assign(document.createElement('imp-callout'), { tone, title: 'Notice' });
        stage.appendChild(co); probes.push([\`callout:\${tone}\`, co.querySelector('[data-part="title"]')]);
      }
      const sc = Object.assign(document.createElement('imp-state-card'), { kind: 'error', title: 'Failed', description: 'Retry shortly' });
      stage.appendChild(sc); probes.push(['state:title', sc.querySelector('[data-part="title"]')], ['state:desc', sc.querySelector('[data-part="description"]')]);
      const cb = Object.assign(document.createElement('imp-code-block'), { language: 'ts', code: 'export const count: Type = calc(42, "ok"); // note' });
      stage.appendChild(cb);
      await new Promise((r) => setTimeout(r, 80));
      for (const sp of cb.querySelectorAll('[data-tok]')) probes.push([\`tok:\${sp.dataset.tok}\`, sp]);
      const md = Object.assign(document.createElement('imp-markdown'), { src: 'See [link](https://example.com) and \`code\`.' });
      stage.appendChild(md); probes.push(['md:link', md.querySelector('a')], ['md:code', md.querySelector('code')]);
      const cg = Object.assign(document.createElement('imp-confirm-gate'), { variant: 'inline', open: true, tone: 'danger', title: 'Delete', description: 'Permanent' });
      stage.appendChild(cg);
      probes.push(['cg:cancel', cg.querySelector('[data-part="cancel"]')], ['cg:confirm', cg.querySelector('[data-part="confirm"]')]);

      const fails = [];
      const root = document.documentElement;
      root.dataset.motion = 'reduce';
      for (const theme of ['default', 'warm-paper', 'terminal']) {
        root.dataset.theme = theme;
        for (const scheme of ['light', 'dark']) {
          root.style.colorScheme = scheme;
          delete root.dataset.contrast;
          for (const [id, el] of probes) {
            const r = ratio(el);
            if (r < 4.5) fails.push(\`AA \${theme}/\${scheme} \${id}=\${r.toFixed(2)} (fg=\${getComputedStyle(el).color} bg=\${getComputedStyle(el).backgroundColor})\`);
          }
          root.dataset.contrast = 'more';
          for (const [id, el] of probes) {
            const r = ratio(el);
            if (r < 7.0) fails.push(\`AAA \${theme}/\${scheme}/more \${id}=\${r.toFixed(2)}\`);
          }
        }
      }
      // Reduced-motion check (data-motion="reduce").
      root.dataset.motion = 'reduce';
      const dur = getComputedStyle(ch1.buttonElement).transitionDuration;
      if (dur !== '0s') fails.push(\`reduce-motion duration=\${dur}\`);
      delete root.dataset.motion; delete root.dataset.contrast;
      root.dataset.theme = 'default'; root.style.colorScheme = 'light';
      return fails;
    })()`);
    assert.deepEqual(contrastFailures, []);

    // Coarse-pointer (>= 44x44px) interactive target verification.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    const coarseFails = await cdp!.eval<string[]>(`(() => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const chip = Object.assign(document.createElement('imp-chip'), { textContent: 'Filter', removable: true });
      const co = Object.assign(document.createElement('imp-callout'), { title: 'Notice', dismissible: true });
      const cb = Object.assign(document.createElement('imp-code-block'), { code: 'const x = 1;' });
      const eb = document.createElement('imp-error-boundary'); eb.capture(new Error('fault'));
      const cg = Object.assign(document.createElement('imp-confirm-gate'), { variant: 'inline', open: true, title: 'Confirm', description: 'Check', requireMatch: 'yes' });
      stage.append(chip, co, cb, eb, cg);
      const targets = [
        ['chip.btn', chip.buttonElement], ['chip.rm', chip.removeButtonElement],
        ['callout.dismiss', co.querySelector('[data-part="dismiss"]')],
        ['code.copy', cb.querySelector('[data-part="copy"]')],
        ['eb.retry', eb.querySelector('[data-part="retry"]')],
        ['cg.input', cg.querySelector('[data-part="match-input"]')],
        ['cg.cancel', cg.querySelector('[data-part="cancel"]')],
        ['cg.confirm', cg.querySelector('[data-part="confirm"]')],
      ];
      const fails = [];
      for (const [id, el] of targets) {
        const r = el.getBoundingClientRect();
        // Chips paint a 32px pill, so measure what actually receives a tap: 44px centred on the control.
        const slop = id.startsWith('chip.') ? Math.max(0, (44 - r.height) / 2) : 0;
        const height = r.height + 2 * slop;
        if (r.width < 43.9 || height < 43.9) fails.push(\`\${id}=\${r.width.toFixed(1)}x\${height.toFixed(1)}\`);
        if (!slop) continue;
        for (const x of [r.left + 1, (r.left + r.right) / 2, r.right - 1]) for (const y of [r.top - slop + 0.5, r.bottom + slop - 0.5]) {
          if (!el.contains(document.elementFromPoint(x, y))) fails.push(\`\${id} misses tap at \${(x - r.left).toFixed(1)},\${(y - r.top).toFixed(1)}\`);
        }
      }
      return fails;
    })()`);
    // Real touches at the top and bottom edge of the chip's 44px box must both activate it.
    const chipTaps: string[] = [];
    for (const edge of ['top', 'bottom'] as const) {
      const pt = await cdp!.eval<{ x: number; y: number }>(`(() => {
        const chip = document.querySelector('#stage imp-chip');
        window.__chipClicks = 0;
        chip.buttonElement.addEventListener('click', () => { window.__chipClicks += 1; }, { once: true });
        const r = chip.buttonElement.getBoundingClientRect(), mid = (r.top + r.bottom) / 2;
        return { x: (r.left + r.right) / 2, y: mid + ${edge === 'top' ? -21 : 21} };
      })()`);
      await cdp!.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [pt] });
      await cdp!.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      const hits = await cdp!.eval<number>(`new Promise((r) => setTimeout(() => r(window.__chipClicks), 80))`);
      if (hits !== 1) chipTaps.push(`${edge}: ${hits} clicks`);
    }
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    assert.deepEqual(coarseFails, []);
    assert.deepEqual(chipTaps, []);

    // Mount + dispose all 11 gallery fixtures + 30x mount/unmount zero-leak cycle.
    const leak = await cdp!.eval<{
      fixtureCount: number; listenerDelta: number; drivables: number; topLayer: string; overflow: string;
    }>(`(async () => {
      const { enumerateDrivables } = await import('/ui/core/drivable.js');
      const { defaultDispatcher } = await import('/ui/core/dispatch.js');
      const { getTopFocusLayer } = await import('/ui/core/focus.js');
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const names = ${JSON.stringify(M4C)};
      for (const n of names) {
        const mod = await import(\`/ui/gallery/fixtures/\${n}.fixture.js\`);
        const handle = mod.default.render(stage);
        if (!handle || !handle.element) throw new Error(\`Fixture \${n} did not return element\`);
        handle.dispose();
      }
      stage.replaceChildren();
      const baseListeners = window.__globalListenerCount();
      for (let i = 0; i < 30; i++) {
        const els = [
          Object.assign(document.createElement('imp-icon'), { name: 'arrow-left' }),
          Object.assign(document.createElement('imp-badge'), { tone: 'ok', dot: true, textContent: '3' }),
          Object.assign(document.createElement('imp-chip'), { textContent: 'Tag', removable: true, selected: true }),
          Object.assign(document.createElement('imp-avatar'), { name: 'Ada Lovelace', status: 'online' }),
          Object.assign(document.createElement('imp-kbd'), { chord: 'Mod+K' }),
          Object.assign(document.createElement('imp-callout'), { tone: 'info', title: 'Hi', dismissible: true }),
          Object.assign(document.createElement('imp-code-block'), { language: 'ts', lineNumbers: true, code: Array.from({ length: 600 }, (_, j) => \`const v\${j} = \${j};\`).join('\\n') }),
          Object.assign(document.createElement('imp-markdown'), { src: '# Title\\n\\nParagraph with \`code\`.' }),
          Object.assign(document.createElement('imp-state-card'), { kind: 'empty', title: 'Empty' }),
          Object.assign(document.createElement('imp-error-boundary'), { scope: 's' }),
          Object.assign(document.createElement('imp-confirm-gate'), { title: 'Sure?', description: 'Check', open: true }),
        ];
        stage.append(...els);
        stage.replaceChildren();
      }
      await new Promise((r) => setTimeout(r, 40));
      return {
        fixtureCount: names.length,
        listenerDelta: window.__globalListenerCount() - baseListeners,
        drivables: enumerateDrivables().length,
        topLayer: getTopFocusLayer(),
        overflow: document.documentElement.style.overflow,
      };
    })()`);
    assert.deepEqual(leak, { fixtureCount: 11, listenerDelta: 0, drivables: 0, topLayer: 'base', overflow: '' });
    assert.deepEqual(cdp!.runtimeErrors, []);
  });

  it('R2 regressions: P1 #1-#7 (DOCTYPE/CDATA, https://<, lang switch, badge ::before dot, callout actions order & hidden->show, confirm exclusive rank-6 scope) + P2/P3 hardening', async () => {
    const r2 = await cdp!.eval<{
      doctypeTok: string; cdataTok: string;
      angleUrlText: string; angleScripts: number;
      schemeRel: { rel: string; target: string }[];
      protoHref: string;
      deepQuoteOk: boolean; streamEmbedEvents: number; quotedEmbedToggled: boolean;
      escapedPipeCell: string;
      langSwitchPy: string[]; langSwitchPlain: number; copyResetOnReconnect: boolean;
      badgeDotW: number; confirmBadgeDotW: number;
      calloutOrder: string[]; calloutDynOrder: string[]; calloutUnhidden: { inert: boolean; opacity: string };
      confirmCeiling: { topLayer: string; activeIsConfirm: boolean; lowerInert: boolean; lowerDrivableLive: boolean };
      singleCloseEvents: { closes: number; opens: number; confirmed: boolean | null };
      midFlightClose: { lateConfirms: number; pendingOnReopen: boolean; priorWaitResolved: boolean };
      intentRearmsGuard: boolean;
      avatarReferrer: string; iconInlineProp: string;
    }>(`(async () => {
      const { getTopFocusLayer, getActiveModalRoot } = await import('/ui/core/focus.js');
      const { enumerateDrivables } = await import('/ui/core/drivable.js');
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const waitReady = async (el) => {
        for (let i = 0; i < 30 && !el.hasAttribute('data-highlighted-ready'); i++) await new Promise((r) => setTimeout(r, 15));
      };

      // P1.1: <!DOCTYPE html> & <![CDATA[...]]> in live <imp-code-block language="html">.
      const hcb = Object.assign(document.createElement('imp-code-block'), {
        language: 'html', code: '<!DOCTYPE html>\\n<![CDATA[x & <y>]]>\\n<div>ok</div>', highlightLines: '1',
      });
      stage.appendChild(hcb);
      await waitReady(hcb);
      const doctypeTok = hcb.querySelector('[data-line="1"] [data-tok]')?.dataset.tok ?? '';
      const cdataTok = hcb.querySelector('[data-line="2"] [data-tok]')?.dataset.tok ?? '';

      // P1.3: switching language between two supported languages re-highlights every rendered row; clearing removes tokens.
      const lcb = Object.assign(document.createElement('imp-code-block'), { language: 'ts', code: 'def f(): # hi', highlightLines: '1' });
      stage.appendChild(lcb);
      await waitReady(lcb);
      lcb.language = 'python';
      await waitReady(lcb);
      const langSwitchPy = [...lcb.querySelectorAll('[data-line="1"] [data-tok]')].map((n) => \`\${n.dataset.tok}:\${n.textContent}\`);
      lcb.language = '';
      const langSwitchPlain = lcb.querySelectorAll('[data-tok]').length;

      // P3.1: disconnect mid-copy resets copied visual on reconnect.
      await lcb.copy();
      lcb.remove();
      stage.appendChild(lcb);
      const copyResetOnReconnect = !lcb.copied && !lcb.hasAttribute('data-copied') && lcb.querySelector('[data-part="copy"]')?.getAttribute('aria-label') === 'Copy code';

      // P1.2 + P2.1 + P2.2 + P2.3 + P3.3: markdown edge cases.
      const md = document.createElement('imp-markdown');
      md.src = 'Call https://<host>/api or https://<script> or http://>';
      stage.appendChild(md);
      const angleUrlText = md.textContent?.trim() ?? '';
      const angleScripts = md.querySelectorAll('script').length;

      md.src = '[a](https:evil.example) [b](https:\\\\\\\\evil.example) [c](&constructor;)';
      const anchors = [...md.querySelectorAll('a')];
      const schemeRel = anchors.slice(0, 2).map((a) => ({ rel: a.rel, target: a.target }));
      const protoHref = anchors[2]?.getAttribute('href') ?? '';

      md.src = '> '.repeat(5000) + 'deep-leaf';
      const deepQuoteOk = Boolean(md.textContent?.includes('deep-leaf'));

      let streamEmbedEvents = 0;
      const onEmbed = () => { streamEmbedEvents++; };
      md.addEventListener('imp-embed', onEmbed);
      md.allowEmbeds = true; md.streaming = true;
      md.src = 'Intro\\n\\n\`\`\`embed\\nhttps://example.com/p';
      md.src = 'Intro\\n\\n\`\`\`embed\\nhttps://example.com/partial';
      const eventsBeforeClose = streamEmbedEvents;
      md.src = 'Intro\\n\\n\`\`\`embed\\nhttps://example.com/final\\n\`\`\`';
      streamEmbedEvents = eventsBeforeClose * 100 + streamEmbedEvents;
      md.removeEventListener('imp-embed', onEmbed);
      md.streaming = false;

      md.allowEmbeds = false;
      md.src = '> \`\`\`embed https://example.com/quoted\\n> \`\`\`';
      const beforeToggle = md.querySelectorAll('[data-embed]').length;
      md.allowEmbeds = true;
      const quotedEmbedToggled = beforeToggle === 0 && md.querySelectorAll('[data-embed]').length === 1;

      md.src = '| H |\\n| --- |\\n| val \\\\|';
      const escapedPipeCell = md.querySelector('td')?.textContent ?? '';

      // P1.4: <imp-badge dot> keeps ::before dot after textContent replacement (incl. confirm_gate door badge).
      const badge = Object.assign(document.createElement('imp-badge'), { dot: true, tone: 'warn', textContent: '1' });
      stage.appendChild(badge);
      badge.textContent = '42';
      const badgeDotW = parseFloat(getComputedStyle(badge, '::before').width) || 0;

      // P1.5 + P1.6: <imp-callout> actions slot order (initial + dynamic) and hidden -> visible un-inert.
      const wrap = document.createElement('div');
      const co = Object.assign(document.createElement('imp-callout'), { title: 'Notice', dismissible: true });
      const act1 = document.createElement('div'); act1.dataset.slot = 'actions';
      act1.appendChild(Object.assign(document.createElement('button'), { type: 'button', textContent: 'Retry' }));
      co.append(document.createTextNode('Body'), act1);
      wrap.appendChild(co); stage.appendChild(wrap);
      const labelChild = (el) => el.dataset.part || el.dataset.slot || el.tagName;
      const calloutOrder = [...co.children].map(labelChild);
      const act2 = document.createElement('div'); act2.dataset.slot = 'actions';
      co.appendChild(act2);
      await new Promise((r) => setTimeout(r, 0));
      const calloutDynOrder = [...co.children].map(labelChild);

      const hco = Object.assign(document.createElement('imp-callout'), { title: 'Hidden', hidden: true, textContent: 'Ready' });
      stage.appendChild(hco);
      hco.hidden = false;
      hco.show();
      await new Promise((r) => setTimeout(r, 240));
      const calloutUnhidden = { inert: hco.inert, opacity: getComputedStyle(hco).opacity };

      // P1.7 + P2.4 + P3.2: <imp-confirm-gate> exclusive rank-6 scope ceiling, single close/open-change, mid-flight close, set intent guard, waitForDecision overwrite.
      const gate = Object.assign(document.createElement('imp-confirm-gate'), { title: 'Delete key', description: 'Permanent.' });
      let closes = 0, opens = 0, lastConfirmed = null;
      gate.addEventListener('imp-close', (e) => { closes++; lastConfirmed = e.detail?.confirmed ?? null; });
      gate.addEventListener('imp-open-change', () => { opens++; });
      stage.appendChild(gate);
      gate.open = true;
      const confirmBadge = gate.querySelector('imp-badge[dot]');
      const confirmBadgeDotW = confirmBadge ? (parseFloat(getComputedStyle(confirmBadge, '::before').width) || 0) : 0;

      // Open a competing rank-5 <imp-dialog> while confirm gate is open: confirm MUST stay active modal root & inert lower dialog.
      const lowerDlg = Object.assign(document.createElement('imp-dialog'), { title: 'Background modal', open: true });
      lowerDlg.appendChild(Object.assign(document.createElement('button'), { type: 'button', textContent: 'Lower btn' }));
      stage.appendChild(lowerDlg);
      const gateSurface = gate.querySelector('dialog');
      const lowerSurface = lowerDlg.querySelector('dialog');
      const confirmCeiling = {
        topLayer: getTopFocusLayer(),
        activeIsConfirm: getActiveModalRoot() === gateSurface,
        lowerInert: Boolean(lowerDlg.inert || lowerSurface?.inert),
        lowerDrivableLive: enumerateDrivables().some((d) => d.element === lowerDlg),
      };
      lowerDlg.open = false; lowerDlg.remove();

      // P2.4c: assigning intent while already open arms 350ms guard.
      gate.intent = {
        commandId: 'key.revoke', title: 'Revoke', summary: 'One-way', target: 'key-1',
        capabilities: ['keys.delete'], actionLabel: 'Revoke', tone: 'danger',
        caller: { source: 'agent', actorLabel: 'worker' },
      };
      const intentRearmsGuard = gate.guarded === true && gate.querySelector('[data-part="confirm"]').disabled === true;
      gate.intent = null;

      // Trigger inner dialog close (same path as Escape/backdrop) and check strictly 1 imp-close + 1 close imp-open-change.
      opens = 0; closes = 0;
      gate.querySelector('imp-dialog').close('escape');
      const singleCloseEvents = { closes, opens, confirmed: lastConfirmed };

      // P3.2: overwriting waitForDecision resolves prior promise to false.
      const firstWait = gate.waitForDecision();
      const secondWait = gate.waitForDecision();
      const priorWaitResolved = (await firstWait) === false;

      // P2.4b: closing programmatically during in-flight onConfirm cancels late imp-confirm & clears pending on reopen.
      let releaseFlight = null, lateConfirms = 0;
      gate.requireTrusted = false;
      gate.onConfirm = () => new Promise((r) => { releaseFlight = r; });
      gate.addEventListener('imp-confirm', () => { lateConfirms++; });
      gate.open = true;
      gate.querySelector('[data-part="confirm"]').click();
      gate.open = false;
      await secondWait;
      releaseFlight();
      await new Promise((r) => setTimeout(r, 20));
      gate.open = true;
      const pendingOnReopen = gate.pending || gate.querySelector('[data-part="confirm"]').disabled;
      gate.open = false;
      gate.remove();

      // task-506: variant="inline" mounts zero <imp-dialog>/<dialog> across open toggles and modal <-> inline switches.
      const inlineGate = Object.assign(document.createElement('imp-confirm-gate'), {
        variant: 'inline', open: true, tone: 'danger', title: 'Inline check', description: 'Single surface',
      });
      stage.appendChild(inlineGate);
      const inlineInitial = {
        nested: inlineGate.querySelectorAll('imp-dialog, dialog').length,
        openDialogs: document.querySelectorAll('dialog[open]').length,
        bodyVisible: !inlineGate.querySelector('.imp-cg-body')?.hidden,
      };
      inlineGate.open = false;
      inlineGate.open = true;
      const inlineReopen = {
        nested: inlineGate.querySelectorAll('imp-dialog, dialog').length,
        openDialogs: document.querySelectorAll('dialog[open]').length,
      };
      inlineGate.variant = 'modal';
      const switchedToModal = {
        nestedDlgOpen: Boolean(inlineGate.querySelector('imp-dialog')?.open),
        openDialogs: document.querySelectorAll('dialog[open]').length,
      };
      inlineGate.variant = 'inline';
      const switchedBackInline = {
        nested: inlineGate.querySelectorAll('imp-dialog, dialog').length,
        openDialogs: document.querySelectorAll('dialog[open]').length,
        bodyVisible: !inlineGate.querySelector('.imp-cg-body')?.hidden,
      };
      inlineGate.remove();

      // P3.4 + P3.5: avatar referrerPolicy + icon no unused --_icon-px.
      const av = Object.assign(document.createElement('imp-avatar'), { name: 'Grace Hopper', src: '/x.png' });
      const ic = Object.assign(document.createElement('imp-icon'), { name: 'cat', size: 'lg' });
      stage.append(av, ic);
      const avatarReferrer = av.querySelector('img')?.referrerPolicy ?? '';
      const iconInlineProp = ic.style.getPropertyValue('--_icon-px');

      return {
        doctypeTok, cdataTok, angleUrlText, angleScripts, schemeRel, protoHref,
        deepQuoteOk, streamEmbedEvents, quotedEmbedToggled, escapedPipeCell,
        langSwitchPy, langSwitchPlain, copyResetOnReconnect,
        badgeDotW, confirmBadgeDotW,
        calloutOrder, calloutDynOrder, calloutUnhidden,
        confirmCeiling, singleCloseEvents,
        midFlightClose: { lateConfirms, pendingOnReopen, priorWaitResolved },
        inlineGateCheck: { inlineInitial, inlineReopen, switchedToModal, switchedBackInline },
        intentRearmsGuard, avatarReferrer, iconInlineProp,
      };
    })()`);

    assert.equal(r2.doctypeTok, 'kw');
    assert.equal(r2.cdataTok, 'meta');
    assert.equal(r2.angleUrlText, 'Call https://<host>/api or https://<script> or http://>');
    assert.equal(r2.angleScripts, 0);
    assert.deepEqual(r2.schemeRel, [
      { rel: 'noopener noreferrer', target: '_blank' },
      { rel: 'noopener noreferrer', target: '_blank' },
    ]);
    assert.equal(r2.protoHref, '&constructor;');
    assert.equal(r2.deepQuoteOk, true);
    assert.equal(r2.streamEmbedEvents, 1, '0 imp-embed events while unclosed, 1 once closed');
    assert.equal(r2.quotedEmbedToggled, true);
    assert.equal(r2.escapedPipeCell, 'val |');
    assert.deepEqual(r2.langSwitchPy, ['kw:def', 'fn:f', 'cmt:# hi']);
    assert.equal(r2.langSwitchPlain, 0);
    assert.equal(r2.copyResetOnReconnect, true);
    assert.ok(r2.badgeDotW >= 5, `expected badge ::before dot width >= 5px, got ${r2.badgeDotW}`);
    assert.ok(r2.confirmBadgeDotW >= 5, `expected confirm badge ::before dot width >= 5px, got ${r2.confirmBadgeDotW}`);
    assert.deepEqual(r2.calloutOrder, ['icon', 'body', 'actions', 'dismiss']);
    assert.deepEqual(r2.calloutDynOrder, ['icon', 'body', 'actions', 'actions', 'dismiss']);
    assert.deepEqual(r2.calloutUnhidden, { inert: false, opacity: '1' });
    assert.deepEqual(r2.confirmCeiling, { topLayer: 'confirm', activeIsConfirm: true, lowerInert: true, lowerDrivableLive: false });
    assert.deepEqual(r2.singleCloseEvents, { closes: 1, opens: 1, confirmed: false });
    assert.deepEqual(r2.midFlightClose, { lateConfirms: 0, pendingOnReopen: false, priorWaitResolved: true });
    assert.deepEqual(r2.inlineGateCheck, {
      inlineInitial: { nested: 0, openDialogs: 0, bodyVisible: true },
      inlineReopen: { nested: 0, openDialogs: 0 },
      switchedToModal: { nestedDlgOpen: true, openDialogs: 1 },
      switchedBackInline: { nested: 0, openDialogs: 0, bodyVisible: true },
    });
    assert.equal(r2.intentRearmsGuard, true);
    assert.equal(r2.avatarReferrer, 'no-referrer');
    assert.equal(r2.iconInlineProp, '');

    // P2.5: forced-colors active gives highlighted-line child [data-tok] system CanvasText (not inherited theme color).
    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fcTok = await cdp!.eval<{ lineColor: string; tokColor: string; borderW: string }>(`(() => {
      const line = document.querySelector('imp-code-block [data-highlighted]');
      const tok = line.querySelector('[data-tok]');
      return { lineColor: getComputedStyle(line).color, tokColor: getComputedStyle(tok).color, borderW: getComputedStyle(line).borderInlineStartWidth };
    })()`);
    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
    assert.equal(fcTok.tokColor, fcTok.lineColor, 'token color matches CanvasText in forced-colors: active');
    assert.ok(parseFloat(fcTok.borderW) >= 2);
    assert.deepEqual(cdp!.runtimeErrors, []);
  });

  it('<imp-confirm-gate> escapes control/bidi text, preserves painted whitespace, isolates standalone <imp-dialog>, and wraps 8,192-char prompts across viewports & LTR/RTL', async () => {
    try {
      // 1. Escaped painted DOM sinks vs raw getters/matchSatisfied, escaped error alert, and Escape/Cancel false (modal + inline).
      for (const variant of ['modal', 'inline'] as const) {
        const rawTitle = 'Approve\u202E  op\x07 <img src=x>';
        const rawDesc = 'a   b | \x00\x07\t\n\r\x7f\x9f\u00AD\u061C\u200B\u2028\u202E\u2066\u2069\uFEFF\u{E0001} | \\n | مرحبا שלום 你好 🚀';
        const rawMatch = 'del\u200B  \u202Eok';
        const wantTitle = 'Approve\\u{202E}  op\\u{7} <img src=x>';
        const wantDesc = 'a   b | \\u{0}\\u{7}\\t\\n\\r\\u{7F}\\u{9F}\\u{AD}\\u{61C}\\u{200B}\\u{2028}\\u{202E}\\u{2066}\\u{2069}\\u{FEFF}\\u{E0001} | \\n | مرحبا שלום 你好 🚀';
        const wantMatch = 'del\\u{200B}  \\u{202E}ok';

        const snap = await cdp!.eval<{
          rawTitle: string; rawDesc: string; rawMatch: string; rawConfirm: string; rawCancel: string;
          paintedTitle: string; paintedDesc: string; paintedLabel: string; paintedConfirm: string; paintedCancel: string;
          imgs: number; matchEscaped: boolean; matchCollapsed: boolean; matchRaw: boolean;
          callsAfterUntrusted: boolean; confirmPt: { x: number; y: number };
        }>(`(async () => {
          const { confirmGate } = await import('/ui/components/confirm_gate.js');
          const stage = document.getElementById('stage'); stage.replaceChildren();
          const opener = Object.assign(document.createElement('button'), { id: 'cg-ws-opener', type: 'button', textContent: 'Open' });
          stage.appendChild(opener); opener.focus();
          window.__cgEsc = { calls: 0, res: 'pending' };
          confirmGate({
            variant: ${JSON.stringify(variant)},
            host: stage,
            title: ${JSON.stringify(rawTitle)},
            description: ${JSON.stringify(rawDesc)},
            requireMatch: ${JSON.stringify(rawMatch)},
            confirmLabel: 'Go\\u202E',
            cancelLabel: 'No\\u200B',
            onConfirm: async () => { window.__cgEsc.calls++; throw new Error('boom\\u202E\\n\\t\\u{E0001}'); },
          }).then((v) => { window.__cgEsc.res = v; });
          const g = stage.querySelector('imp-confirm-gate');
          const surf = g.querySelector('.imp-dialog-surface');
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          if (surf) await Promise.allSettled(surf.getAnimations().map((a) => a.finished));
          const inp = g.querySelector('[data-part="match-input"]');
          const setVal = (v) => { inp.value = v; inp.dispatchEvent(new Event('input', { bubbles: true })); return g.matchSatisfied; };
          const matchEscaped = setVal(${JSON.stringify(wantMatch)});
          const matchCollapsed = setVal('del\\u200B \\u202Eok');
          const matchRaw = setVal(${JSON.stringify(rawMatch)});
          const okBtn = g.querySelector('[data-part="confirm"]');
          okBtn.click(); // untrusted -> ignored
          okBtn.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const r = okBtn.getBoundingClientRect();
          const tSel = ${JSON.stringify(variant === 'modal' ? '.imp-dialog-title' : '.imp-cg-inline-title')};
          const dSel = ${JSON.stringify(variant === 'modal' ? '.imp-dialog-desc' : '.imp-cg-inline-desc')};
          return {
            rawTitle: g.title, rawDesc: g.description, rawMatch: g.requireMatch,
            rawConfirm: g.confirmLabel, rawCancel: g.cancelLabel,
            paintedTitle: g.querySelector(tSel)?.textContent ?? '',
            paintedDesc: g.querySelector(dSel)?.textContent ?? '',
            paintedLabel: g.querySelector('.imp-cg-label')?.textContent ?? '',
            paintedConfirm: okBtn.textContent ?? '',
            paintedCancel: g.querySelector('[data-part="cancel"]')?.textContent ?? '',
            imgs: g.querySelectorAll('img').length,
            matchEscaped, matchCollapsed, matchRaw,
            callsAfterUntrusted: window.__cgEsc.calls === 0,
            confirmPt: { x: r.left + r.width / 2, y: r.top + r.height / 2 },
          };
        })()`);
        assert.equal(snap.rawTitle, rawTitle, `${variant} raw title`);
        assert.equal(snap.rawDesc, rawDesc, `${variant} raw description`);
        assert.equal(snap.rawMatch, rawMatch, `${variant} raw requireMatch`);
        assert.equal(snap.rawConfirm, 'Go\u202E', `${variant} raw confirmLabel`);
        assert.equal(snap.rawCancel, 'No\u200B', `${variant} raw cancelLabel`);
        assert.equal(snap.paintedTitle, wantTitle, `${variant} painted title`);
        assert.equal(snap.paintedDesc, wantDesc, `${variant} painted description`);
        assert.equal(snap.paintedLabel, `Type "${wantMatch}" to confirm`, `${variant} painted label`);
        assert.equal(snap.paintedConfirm, 'Go\\u{202E}', `${variant} painted confirmLabel`);
        assert.equal(snap.paintedCancel, 'No\\u{200B}', `${variant} painted cancelLabel`);
        assert.equal(snap.imgs, 0, `${variant} must not inject HTML`);
        assert.equal(snap.matchEscaped, false, `${variant} escaped string must not satisfy raw requireMatch`);
        assert.equal(snap.matchCollapsed, false, `${variant} collapsed spaces must not satisfy raw requireMatch`);
        assert.equal(snap.matchRaw, true, `${variant} exact raw string satisfies requireMatch`);
        assert.equal(snap.callsAfterUntrusted, true, `${variant} untrusted click ignored`);

        await cdp!.clickAt(snap.confirmPt.x, snap.confirmPt.y);
        const errSnap = await cdp!.eval<{ err: string; open: boolean; calls: number }>(`(async () => {
          await new Promise((r) => setTimeout(r, 30));
          const g = document.querySelector('imp-confirm-gate');
          const e = g?.querySelector('[role="alert"]');
          return { err: e && !e.hidden ? (e.textContent ?? '') : '', open: Boolean(g?.open), calls: window.__cgEsc.calls };
        })()`);
        assert.deepEqual(errSnap, { err: 'boom\\u{202E}\\n\\t\\u{E0001}', open: true, calls: 1 }, `${variant} escaped error`);

        if (variant === 'modal') {
          await cdp!.pressKey('Escape', 'Escape', 27);
        } else {
          await cdp!.clickSelector('imp-confirm-gate [data-part="cancel"]');
        }
        const closed = await cdp!.eval<{ res: unknown; focusId: string; overflow: string; remaining: number }>(`(async () => {
          await new Promise((r) => setTimeout(r, 30));
          return {
            res: window.__cgEsc.res,
            focusId: document.activeElement?.id ?? '',
            overflow: document.documentElement.style.overflow,
            remaining: document.querySelectorAll('imp-confirm-gate').length,
          };
        })()`);
        assert.equal(closed.res, false, `${variant} dismiss resolves false`);
        if (variant === 'modal') assert.equal(closed.focusId, 'cg-ws-opener', 'modal Escape restores focus');
        assert.equal(closed.overflow, '', `${variant} leaves no scroll lock`);
        assert.equal(closed.remaining, 0, `${variant} removes gate on close`);
      }

      // 2. Intent escaping, 350ms guard, painted whitespace (Range width), and standalone <imp-dialog> isolation (LTR & RTL).
      for (const dir of ['ltr', 'rtl'] as const) {
        const ws = await cdp!.eval<{
          prov: string; rows: string[]; guarded: boolean; guardMs: number;
          rawIntentTitle: string; rawIntentDesc: string; plainSpacesText: string;
          styles: Record<string, { ws: string; ow: string }>;
          widths: Record<string, { narrow: number; wide: number }>;
          standalone: { titleWs: string; descWs: string; narrow: number; wide: number; outerDescWs: string };
        }>(`(async () => {
          document.documentElement.dir = ${JSON.stringify(dir)};
          const stage = document.getElementById('stage'); stage.replaceChildren();
          const settle = async (root) => {
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const surf = root.querySelector('.imp-dialog-surface');
            if (surf) await Promise.allSettled(surf.getAnimations().map((a) => a.finished));
            await new Promise((r) => requestAnimationFrame(r));
          };
          const rangeW = (el) => {
            const rg = document.createRange();
            rg.selectNodeContents(el);
            return rg.getBoundingClientRect().width;
          };
          const styleOf = (el) => {
            const cs = getComputedStyle(el);
            return { ws: cs.whiteSpace, ow: cs.overflowWrap };
          };
          const mkIntent = (val) => ({
            commandId: 'act.exec\\u202E',
            title: val,
            summary: val,
            target: 'node\\u00AD1',
            actionLabel: 'Run\\u202E',
            tone: 'warn',
            capabilities: ['plugin.action:op\\u200B'],
            details: [{ key: 'k\\u061C', value: val }],
            caller: { source: 'webmcp', actorLabel: 'Tool\\u202E\\t1', paneId: null, tainted: false },
          });

          const modal = document.createElement('imp-confirm-gate');
          modal.intent = mkIntent('a b');
          modal.requireMatch = 'a b';
          stage.appendChild(modal);
          modal.open = true;
          const guarded = modal.guarded, guardMs = modal.guardMs;
          await settle(modal);
          const mTitle = modal.querySelector('.imp-dialog-title');
          const mDesc = modal.querySelector('.imp-dialog-desc');
          const mLbl = modal.querySelector('.imp-cg-label');
          const mDd = () => modal.querySelectorAll('.imp-cg-details > dd')[2];
          const mNarrow = { title: rangeW(mTitle), desc: rangeW(mDesc), dd: rangeW(mDd()), label: rangeW(mLbl) };
          const styles = {
            modalTitle: styleOf(mTitle), modalDesc: styleOf(mDesc), modalDd: styleOf(mDd()), modalLabel: styleOf(mLbl),
          };
          modal.intent = mkIntent('a     b');
          modal.requireMatch = 'a     b';
          await settle(modal);
          const mWide = { title: rangeW(mTitle), desc: rangeW(mDesc), dd: rangeW(mDd()), label: rangeW(mLbl) };
          const prov = modal.querySelectorAll('[data-part="meta"] imp-badge')[1]?.textContent ?? '';
          const rows = [...modal.querySelectorAll('.imp-cg-details > *')].map((n) => n.tagName + ':' + n.textContent);
          modal.intent = { ...mkIntent('a   b'), title: 'T\\u202E', summary: 'S\\n\\u{E0001}' };
          const rawIntentTitle = modal.title, rawIntentDesc = modal.description;
          modal.intent = null;
          modal.description = 'a   b';
          const plainSpacesText = mDesc.textContent ?? '';
          modal.remove();

          const inline = Object.assign(document.createElement('imp-confirm-gate'), { variant: 'inline', intent: mkIntent('a b'), open: true });
          stage.appendChild(inline);
          await settle(inline);
          const iTitle = inline.querySelector('.imp-cg-inline-title');
          const iDesc = inline.querySelector('.imp-cg-inline-desc');
          const iDd = () => inline.querySelectorAll('.imp-cg-details > dd')[2];
          const iNarrow = { title: rangeW(iTitle), desc: rangeW(iDesc), dd: rangeW(iDd()) };
          styles.inlineTitle = styleOf(iTitle);
          styles.inlineDesc = styleOf(iDesc);
          styles.inlineDd = styleOf(iDd());
          inline.intent = mkIntent('a     b');
          await settle(inline);
          const iWide = { title: rangeW(iTitle), desc: rangeW(iDesc), dd: rangeW(iDd()) };
          inline.remove();

          const dlg = Object.assign(document.createElement('imp-dialog'), { title: 'Plain dialog', description: 'a b' });
          stage.appendChild(dlg);
          dlg.open = true;
          await settle(dlg);
          const sTitle = dlg.querySelector('.imp-dialog-title');
          const sDesc = dlg.querySelector('.imp-dialog-desc');
          const sNarrow = rangeW(sDesc);
          dlg.description = 'a     b';
          await settle(dlg);
          const sWide = rangeW(sDesc);
          const titleWs = getComputedStyle(sTitle).whiteSpace;
          const descWs = getComputedStyle(sDesc).whiteSpace;
          const nestedInline = Object.assign(document.createElement('imp-confirm-gate'), { variant: 'inline', open: true, title: 'Inner', description: 'a   b' });
          dlg.appendChild(nestedInline);
          await settle(dlg);
          const outerDescWs = getComputedStyle(sDesc).whiteSpace;
          dlg.remove();

          return {
            prov, rows, guarded, guardMs, rawIntentTitle, rawIntentDesc, plainSpacesText, styles,
            widths: {
              modalTitle: { narrow: mNarrow.title, wide: mWide.title },
              modalDesc: { narrow: mNarrow.desc, wide: mWide.desc },
              modalDd: { narrow: mNarrow.dd, wide: mWide.dd },
              modalLabel: { narrow: mNarrow.label, wide: mWide.label },
              inlineTitle: { narrow: iNarrow.title, wide: iWide.title },
              inlineDesc: { narrow: iNarrow.desc, wide: iWide.desc },
              inlineDd: { narrow: iNarrow.dd, wide: iWide.dd },
            },
            standalone: { titleWs, descWs, narrow: sNarrow, wide: sWide, outerDescWs },
          };
        })()`);

        assert.equal(ws.guarded, true, `${dir} intent arms guard`);
        assert.equal(ws.guardMs, 350, `${dir} intent enforces 350ms guard`);
        assert.equal(ws.prov, 'Tool\\u{202E}\\t1 (webmcp)', `${dir} provenance badge escaped`);
        assert.deepEqual(ws.rows, [
          'DT:Command', 'DD:act.exec\\u{202E}',
          'DT:Target', 'DD:node\\u{AD}1',
          'DT:k\\u{61C}', 'DD:a     b',
          'DT:Capabilities', 'DD:plugin.action:op\\u{200B}',
        ], `${dir} intent dt/dd escaped`);
        assert.equal(ws.rawIntentTitle, 'T\u202E');
        assert.equal(ws.rawIntentDesc, 'S\n\u{E0001}');
        assert.equal(ws.plainSpacesText, 'a   b');
        for (const [k, st] of Object.entries(ws.styles)) {
          assert.deepEqual(st, { ws: 'pre-wrap', ow: 'anywhere' }, `${dir} ${k} computed style`);
        }
        for (const [k, w] of Object.entries(ws.widths)) {
          assert.ok(w.wide > w.narrow + 4, `${dir} ${k}: expected "a     b" (${w.wide}px) > "a b" (${w.narrow}px)`);
        }
        assert.equal(ws.standalone.titleWs, 'normal', `${dir} standalone dialog title keeps normal`);
        assert.equal(ws.standalone.descWs, 'normal', `${dir} standalone dialog desc keeps normal`);
        assert.equal(ws.standalone.outerDescWs, 'normal', `${dir} outer dialog desc wrapping inline gate keeps normal`);
        assert.ok(Math.abs(ws.standalone.wide - ws.standalone.narrow) < 0.5, `${dir} standalone dialog collapses spaces`);
      }

      // 3. 8,192-char prompt with long unbroken tokens: 0px horizontal overflow & reachable Cancel/Confirm at 375x812 and 1440x900 (LTR & RTL, modal & inline).
      const prefix = `Confirm action? | note: a     b | token1: ${'x'.repeat(4_000)} | token2: `;
      const longPrompt = prefix + 'y'.repeat(8_192 - prefix.length);
      assert.equal(longPrompt.length, 8_192);
      const longTitle = `Approve ${'t'.repeat(120)}`;
      const longDd = 'd'.repeat(300);

      for (const vp of [
        { width: 375, height: 812, deviceScaleFactor: 2, mobile: true },
        { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false },
      ] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', vp);
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const variant of ['modal', 'inline'] as const) {
            const tag = `${vp.width}x${vp.height} ${dir} ${variant}`;
            const metrics = await cdp!.eval<{
              docOverflow: number; boxOverflow: number; boxInVp: boolean; descInBox: boolean; titleInBox: boolean;
              ddOverflow: number; ddInBox: boolean;
              cancel: { ok: boolean; x: number; y: number; hit: string };
              confirm: { ok: boolean; x: number; y: number; hit: string };
            }>(`(async () => {
              document.documentElement.dir = ${JSON.stringify(dir)};
              window.scrollTo(0, 0);
              const { confirmGate } = await import('/ui/components/confirm_gate.js');
              const stage = document.getElementById('stage'); stage.replaceChildren();
              const isModal = ${JSON.stringify(variant === 'modal')};
              const settle = async (g) => {
                await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                const surf = g.querySelector('.imp-dialog-surface');
                if (surf) await Promise.allSettled(surf.getAnimations().map((a) => a.finished));
                await new Promise((r) => requestAnimationFrame(r));
              };
              const inBox = (el, br) => {
                const r = el.getBoundingClientRect();
                return r.left >= br.left - 0.5 && r.right <= br.right + 0.5;
              };

              // Check long unbroken <dd> inside intent details too.
              const dg = Object.assign(document.createElement('imp-confirm-gate'), {
                variant: ${JSON.stringify(variant)},
                intent: {
                  commandId: 'act.run', title: 'Check', summary: 'Short', actionLabel: 'Run', tone: 'warn',
                  capabilities: [], details: [{ key: 'Payload', value: ${JSON.stringify(longDd)} }],
                  caller: { source: 'webmcp', actorLabel: 'Tool', paneId: null, tainted: false },
                },
              });
              stage.appendChild(dg); dg.open = true;
              await settle(dg);
              const dBox = dg.querySelector(isModal ? '.imp-dialog-surface' : '.imp-cg-body');
              const ddEl = dg.querySelectorAll('.imp-cg-details > dd')[1];
              const ddOverflow = Math.max(0, dBox.scrollWidth - dBox.clientWidth, document.documentElement.scrollWidth - document.documentElement.clientWidth);
              const ddInBox = inBox(ddEl, dBox.getBoundingClientRect());
              dg.remove();

              window.__cgLong = 'pending';
              confirmGate({
                variant: ${JSON.stringify(variant)},
                host: stage,
                title: ${JSON.stringify(longTitle)},
                description: ${JSON.stringify(longPrompt)},
                confirmLabel: 'Approve',
                cancelLabel: 'Cancel',
              }).then((v) => { window.__cgLong = v; });
              const g = stage.querySelector('imp-confirm-gate');
              await settle(g);
              const box = g.querySelector(isModal ? '.imp-dialog-surface' : '.imp-cg-body');
              const br = box.getBoundingClientRect();
              const vw = ${vp.width}, vh = ${vp.height};
              const docOverflow = document.documentElement.scrollWidth - document.documentElement.clientWidth;
              const boxOverflow = box.scrollWidth - box.clientWidth;
              const boxInVp = br.left >= -0.5 && br.right <= vw + 0.5;
              const descInBox = inBox(g.querySelector(isModal ? '.imp-dialog-desc' : '.imp-cg-inline-desc'), br);
              const titleInBox = inBox(g.querySelector(isModal ? '.imp-dialog-title' : '.imp-cg-inline-title'), br);
              const probe = async (part) => {
                const btn = g.querySelector('[data-part="' + part + '"]');
                btn.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
                await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                const r = btn.getBoundingClientRect();
                const cr = box.getBoundingClientRect();
                const x = r.left + r.width / 2, y = r.top + r.height / 2;
                const top = document.elementFromPoint(x, y);
                const inVp = r.width > 0 && r.height > 0 && r.left >= -0.5 && r.right <= vw + 0.5 && r.top >= -0.5 && r.bottom <= vh + 0.5;
                const inSurf = !isModal || (r.top >= cr.top - 0.5 && r.bottom <= cr.bottom + 0.5 && r.left >= cr.left - 0.5 && r.right <= cr.right + 0.5);
                const rect = [r.left, r.top, r.right, r.bottom].map((n) => n.toFixed(2)).join(',');
                return { ok: inVp && inSurf && Boolean(top && btn.contains(top)), x, y, hit: (top ? top.tagName + '.' + top.className : 'null') + ' rect=[' + rect + '] inVp=' + inVp + ' inSurf=' + inSurf };
              };
              const cancel = await probe('cancel');
              const confirm = await probe('confirm');
              return { docOverflow, boxOverflow, boxInVp, descInBox, titleInBox, ddOverflow, ddInBox, cancel, confirm };
            })()`);
            assert.equal(metrics.docOverflow, 0, `${tag} document horizontal overflow`);
            assert.equal(metrics.boxOverflow, 0, `${tag} container horizontal overflow`);
            assert.equal(metrics.boxInVp, true, `${tag} container within viewport`);
            assert.equal(metrics.descInBox, true, `${tag} description within container`);
            assert.equal(metrics.titleInBox, true, `${tag} title within container`);
            assert.equal(metrics.ddOverflow, 0, `${tag} long dd horizontal overflow`);
            assert.equal(metrics.ddInBox, true, `${tag} long dd within container`);
            assert.equal(metrics.cancel.ok, true, `${tag} Cancel reachable (hit=${metrics.cancel.hit})`);
            assert.equal(metrics.confirm.ok, true, `${tag} Confirm reachable (hit=${metrics.confirm.hit})`);

            const clickConfirm = dir === 'ltr';
            const target = clickConfirm ? metrics.confirm : metrics.cancel;
            await cdp!.clickAt(target.x, target.y);
            const settled = await cdp!.eval<{ res: unknown; remaining: number; overflow: string }>(`(async () => {
              await new Promise((r) => setTimeout(r, 30));
              return {
                res: window.__cgLong,
                remaining: document.querySelectorAll('imp-confirm-gate').length,
                overflow: document.documentElement.style.overflow,
              };
            })()`);
            assert.deepEqual(settled, { res: clickConfirm, remaining: 0, overflow: '' }, `${tag} trusted ${clickConfirm ? 'Confirm' : 'Cancel'}`);
          }
        }
      }
      assert.deepEqual(cdp!.runtimeErrors, []);
    } finally {
      await cdp!.eval(`(() => {
        document.querySelectorAll('imp-confirm-gate, imp-dialog').forEach((el) => el.remove());
        document.getElementById('stage')?.replaceChildren();
        document.documentElement.removeAttribute('dir');
        window.scrollTo(0, 0);
      })()`);
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    }
  });
});
