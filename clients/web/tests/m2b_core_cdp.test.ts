/**
 * Real headless Chrome CDP integration, security, layout reflow & zero-leak suite for M2b:
 * `ui/core/webmcp/{registry,browser}.ts`, `clients/web/shell/webmcp_server.ts`, and `ui/core/{mount,layout,widgets}.ts`.
 *
 * Honors `IMP_REQUIRE_CDP=1` fail-closed, `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT`, serving compiled
 * `clients/web/core/dist/*.js`, `clients/web/core/webmcp/dist/*.js`, and `clients/web/shell/dist/*.js` over loopback `127.0.0.1:0` with zero leaks.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const CORE_DIST = resolve(TEST_DIR, '..', 'core', 'dist');
const SHELL_DIST = resolve(TEST_DIR, '..', 'shell', 'dist');
const WEBMCP_DIST = resolve(TEST_DIR, '..', 'core', 'webmcp', 'dist');
const CORE_ALLOW = new Set([
  'dispatch.js', 'doors.js', 'drivable.js', 'floating.js', 'focus.js',
  'format.js', 'key.js', 'layout.js', 'mount.js', 'reactive.js', 'widgets.js',
]);
const SHELL_ALLOW = new Set(['webmcp_server.js']);
const WEBMCP_ALLOW = new Set(['registry.js', 'browser.js']);
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

function findChrome(): string | null {
  for (const c of [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

const INDEX_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M2b Core CDP Verification</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body { width: 100%; height: 100%; font: 14px/20px sans-serif; }
</style>
<script>
(() => {
  const origAdd = EventTarget.prototype.addEventListener;
  const origRem = EventTarget.prototype.removeEventListener;
  const live = new Map();
  let seq = 1;
  const cap = (o) => (typeof o === 'boolean' ? o : Boolean(o && o.capture));
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (!fn) return origAdd.call(this, type, fn, opts);
    const c = cap(opts);
    const sig = opts && typeof opts === 'object' ? opts.signal : undefined;
    if (sig && sig.aborted) return origAdd.call(this, type, fn, opts);
    for (const e of live.values()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) return origAdd.call(this, type, fn, opts);
    }
    const id = seq++;
    const once = Boolean(opts && typeof opts === 'object' && opts.once);
    const entry = { t: this, type, fn, c, wrapped: null };
    live.set(id, entry);
    if (sig) origAdd.call(sig, 'abort', () => live.delete(id), { once: true });
    if (once && typeof fn === 'function') {
      entry.wrapped = function(...a) { live.delete(id); return fn.apply(this, a); };
      return origAdd.call(this, type, entry.wrapped, opts);
    }
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    const c = cap(opts);
    for (const [id, e] of live.entries()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) {
        live.delete(id);
        return origRem.call(this, type, e.wrapped || fn, opts);
      }
    }
    return origRem.call(this, type, fn, opts);
  };
  window.__LEAK_AUDIT = {
    count() {
      let n = 0;
      for (const e of live.values()) if (!(e.t instanceof AbortSignal)) n++;
      return n;
    },
    dump() {
      const out = [];
      for (const e of live.values()) {
        if (!(e.t instanceof AbortSignal)) {
          out.push((e.t === window ? 'window' : e.t === document ? 'document' : (e.t.tagName || 'target')) + ':' + e.type);
        }
      }
      return out;
    },
  };
})();
</script>
</head>
<body><div id="app" style="width:1280px;height:800px;position:relative"></div></body>
</html>`;

class CdpClient {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();

  constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
      if (msg.id === undefined) return;
      const p = this.pending.get(msg.id);
      if (!p) return;
      this.pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message));
      else p.res(msg.result ?? {});
    });
    ws.addEventListener('close', () => {
      for (const p of this.pending.values()) p.rej(new Error('CDP closed'));
      this.pending.clear();
    });
  }

  static async connect(url: string): Promise<CdpClient> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', () => rej(new Error(`CDP connect failed: ${url}`)), { once: true });
    });
    return new CdpClient(ws);
  }

  send(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    return new Promise((res, rej) => {
      this.pending.set(id, { res, rej });
      this.ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  }

  async evalJson<T>(sessionId: string, body: string): Promise<T> {
    const r = await this.send('Runtime.evaluate', {
      expression: `(async () => {\n${body}\n})()`,
      awaitPromise: true,
      returnByValue: true,
    }, sessionId);
    const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (ex) throw new Error(ex.exception?.description ?? ex.text ?? 'Runtime.evaluate exception');
    return (r['result'] as { value: T }).value;
  }

  close(): void {
    try { this.ws.close(); } catch { /* ignore */ }
  }
}

const chromeBin = findChrome();
if (!chromeBin && REQUIRE_CDP) {
  throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary found (set IMP_CHROME_BIN)');
}

describe('M2b headless Chrome CDP verification (webmcp, mount, layout, widgets)', { skip: !chromeBin }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let sessionId = '';
  let baseUrl = '';
  let profileDir = '';

  const freshPage = async (): Promise<void> => {
    await cdp!.send('Page.navigate', { url: `${baseUrl}/` }, sessionId);
    await cdp!.evalJson(sessionId, `
      if (document.readyState !== 'complete') {
        await new Promise((r) => window.addEventListener('load', r, { once: true }));
      }
      return true;
    `);
  };

  before(async () => {
    server = createServer((req, res) => {
      const path = (req.url ?? '/').split('?')[0]!;
      if (path === '/' || path === '/index.html') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' }).end(INDEX_HTML);
        return;
      }
      if (path.startsWith('/shell/')) {
        const name = path.slice('/shell/'.length);
        if (SHELL_ALLOW.has(name) && existsSync(join(SHELL_DIST, name))) {
          res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' }).end(readFileSync(join(SHELL_DIST, name)));
          return;
        }
      } else if (path.startsWith('/core/webmcp/')) {
        const name = path.slice('/core/webmcp/'.length);
        if (WEBMCP_ALLOW.has(name) && existsSync(join(WEBMCP_DIST, name))) {
          res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' }).end(readFileSync(join(WEBMCP_DIST, name)));
          return;
        }
      } else if (path.startsWith('/core/')) {
        const name = path.slice('/core/'.length);
        if (CORE_ALLOW.has(name) && existsSync(join(CORE_DIST, name))) {
          res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' }).end(readFileSync(join(CORE_DIST, name)));
          return;
        }
      }
      res.writeHead(404).end('not found');
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    const tmpRoot = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
    mkdirSync(tmpRoot, { recursive: true });
    profileDir = mkdtempSync(join(tmpRoot, 'imp-m2b-cdp-'));
    chrome = spawn(chromeBin!, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--window-size=1280,800',
      '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 15_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m) { clearTimeout(t); res(m[1]!); }
      });
      chrome!.once('exit', (code) => { clearTimeout(t); rej(new Error(`Chrome exited early (${code}): ${buf}`)); });
    });

    cdp = await CdpClient.connect(browserWs);
    const { targetId } = (await cdp.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string };
    const att = (await cdp.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string };
    sessionId = att.sessionId;
    await cdp.send('Page.enable', {}, sessionId);
    await cdp.send('Runtime.enable', {}, sessionId);
  });

  after(async () => {
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((r) => chrome!.once('exit', () => r()));
      chrome.kill('SIGKILL');
      await exited;
    }
    if (server) await new Promise<void>((r) => server!.close(() => r()));
    if (profileDir) {
      rmSync(profileDir, { recursive: true, force: true });
      assert.equal(existsSync(profileDir), false, `leaked temp profileDir ${profileDir}`);
    }
  });

  it('projects <= 32 tools with real DOM inert/modal/confirm/taint gating & W3C navigator.modelContext lifecycle', async () => {
    await freshPage();
    const out = await cdp!.evalJson<Record<string, unknown>>(sessionId, `
      const { createDispatcher } = await import('/core/dispatch.js');
      const { createConfirmSeal, FIRST_PARTY_MANIFEST } = await import('/core/doors.js');
      const { pushFocusScope } = await import('/core/focus.js');
      const { createWebMcpRegistry } = await import('/core/webmcp/registry.js');
      const { attachBrowserWebMcp } = await import('/core/webmcp/browser.js');

      const baseLeaks = window.__LEAK_AUDIT.count();
      const app = document.getElementById('app');
      const mkPane = (id, css = 'width:400px;height:300px') => {
        const el = document.createElement('section');
        el.setAttribute('data-pane-id', id);
        el.style.cssText = css;
        app.appendChild(el);
        return el;
      };
      const p1 = mkPane('p1');
      const p2 = mkPane('p2');
      const pHidden = mkPane('ph', 'display:none;width:200px;height:200px');

      let confirmResume = null;
      const seal = createConfirmSeal();
      seal.seal((_intent, sig) => new Promise((res) => {
        confirmResume = () => res(!sig.aborted);
        sig.addEventListener('abort', () => res(false), { once: true });
      }));
      const disp = createDispatcher({ confirmSeal: seal });
      let tainted = false;
      const ac = new AbortController();
      const reg = createWebMcpRegistry({ dispatcher: disp, getActivePaneId: () => 'p1', isTainted: () => tainted });

      // Absent navigator.modelContext -> safe no-op.
      const noop = attachBrowserWebMcp(reg, { signal: ac.signal });

      // Install spec-shaped navigator.modelContext with duplicate-throw enforcement.
      const live = new Map();
      let dupThrows = 0;
      Object.defineProperty(navigator, 'modelContext', {
        configurable: true,
        value: {
          registerTool(def, opts) {
            if (live.has(def.name)) { dupThrows++; throw new Error('duplicate ' + def.name); }
            live.set(def.name, def);
            opts?.signal?.addEventListener('abort', () => live.delete(def.name), { once: true });
            return () => live.delete(def.name);
          },
          unregisterTool(name) { live.delete(name); },
        },
      });
      const brAc = new AbortController();
      const br = attachBrowserWebMcp(reg, { signal: brAc.signal });

      for (const id of ['layout.switch_view','layout.focus','layout.split','layout.resize','layout.zoom','ui.undo']) {
        reg.registerCommand({ id, title: id, description: id, door: 'two-way', capabilities: ['ui.layout'], run: () => id }, { source: 'shell', signal: ac.signal });
      }
      reg.registerCommand({ id: 'priv.never', title: 'Priv', description: 'Never', door: 'read', capabilities: ['ui.read'], expose: { webmcp: 'never' }, run: () => 'no' }, { scope: p1, priority: 999, signal: ac.signal });
      reg.registerCommand({ id: 'hid.read', title: 'Hid', description: 'Hidden', door: 'read', capabilities: ['ui.read'], run: () => 'no' }, { scope: pHidden, priority: 999, signal: ac.signal });
      for (let i = 0; i < 34; i++) {
        const id = 'p1.tool_' + String(i).padStart(2, '0');
        const rd = i % 2 === 0;
        reg.registerCommand({ id, title: id, description: 'Tool ' + i, door: rd ? 'read' : 'two-way', capabilities: rd ? ['ui.read'] : ['ui.select'], run: () => id }, { scope: p1, priority: i === 7 ? 100 : 1, signal: ac.signal });
      }
      for (let i = 0; i < 16; i++) {
        const id = 'p2.tool_' + String(i).padStart(2, '0');
        reg.registerCommand({ id, title: id, description: 'P2 ' + i, door: 'read', capabilities: ['ui.read'], run: () => id }, { scope: p2, signal: ac.signal });
      }
      let dangerRuns = 0;
      reg.registerCommand({
        id: 'p1.destroy', title: 'Destroy', description: 'Destroy item', door: 'one-way',
        capabilities: ['state.write:items'], confirm: () => ({ title: 'Destroy', summary: 'Permanent' }),
        run: () => ++dangerRuns,
      }, { scope: p1, priority: 200, signal: ac.signal });

      await Promise.resolve();
      const fullNames = [...live.keys()];
      const overflowRes = await live.get('ui__act').execute({ command: 'p1.tool_33', args: {} });

      // Real modal FocusScope inerts p1/p2 and restricts projected tools to modal + meta + shell.
      const modal = document.createElement('div');
      modal.style.cssText = 'position:fixed;inset:40px;width:300px;height:200px';
      const modalBtn = document.createElement('button');
      modalBtn.textContent = 'OK';
      modal.appendChild(modalBtn);
      app.appendChild(modal);
      const mAc = new AbortController();
      reg.registerCommand({ id: 'dlg.save', title: 'Save', description: 'Save dlg', door: 'two-way', capabilities: ['ui.select'], run: () => 'saved' }, { scope: modal, signal: mAc.signal });
      pushFocusScope(modal, { layer: 'modal', trap: true, modal: true, signal: mAc.signal });
      reg.refresh();
      await Promise.resolve();
      const modalNames = [...live.keys()];
      const bgBlocked = await reg.call('p1.tool_00', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
      mAc.abort();
      modal.remove();
      reg.refresh();

      // Confirm ceiling modal suppresses BOTH confirm tools AND all global/background tools, leaving strictly ['ui__inspect', 'ui__act'].
      const cfg = document.createElement('div');
      cfg.style.cssText = 'position:fixed;inset:60px;width:240px;height:120px';
      cfg.appendChild(document.createElement('button'));
      app.appendChild(cfg);
      const cAc = new AbortController();
      pushFocusScope(cfg, { layer: 'confirm', trap: true, modal: true, signal: cAc.signal });
      reg.registerCommand({ id: 'confirm.approve', title: 'Approve', description: 'Approve', door: 'read', capabilities: ['ui.read'], run: () => 'spoof' }, { scope: cfg, priority: 9999, signal: cAc.signal });
      const confirmNames = reg.tools.value.map((t) => t.name);
      const confirmExposed = confirmNames.includes('confirm__approve') || confirmNames.length !== 2;
      cAc.abort();
      cfg.remove();

      // aria-hidden="true" subtree excluded in real DOM.
      const ariaEl = document.createElement('div');
      ariaEl.setAttribute('aria-hidden', 'true');
      app.appendChild(ariaEl);
      const aAc = new AbortController();
      reg.registerCommand({ id: 'aria.hidden_cmd', title: 'Aria', description: 'Aria', door: 'read', capabilities: ['ui.read'], run: () => 'nope' }, { scope: ariaEl, priority: 9999, signal: aAc.signal });
      const ariaExposed = reg.tools.value.some((t) => t.name === 'aria__hidden_cmd');
      aAc.abort();
      ariaEl.remove();
      await Promise.resolve();

      // Mid-confirm taint flip blocks one-way execution even after user confirms.
      let usedInteraction = false;
      const pending = live.get('p1__destroy').execute({}, {
        requestUserInteraction: (cb) => { usedInteraction = true; return cb(); },
      });
      await new Promise((r) => setTimeout(r, 10));
      tainted = true;
      reg.refresh();
      await Promise.resolve();
      const taintedDoors = [...new Set([...live.values()].map((t) => t.annotations.door))];
      confirmResume();
      const midTaint = await pending;

      // Proto pollution input rejected fail-closed.
      const protoBad = await live.get('ui__inspect').execute(JSON.parse('{"__proto__":{"polluted":1}}'));

      brAc.abort();
      const afterBrowserAbort = live.size;
      ac.abort();
      delete navigator.modelContext;
      app.replaceChildren();
      return {
        noopActive: noop.active, brWasActive: fullNames.length === 32,
        fullCount: fullNames.length, hasInspect: fullNames.includes('ui__inspect'), hasAct: fullNames.includes('ui__act'),
        hasPrio: fullNames.includes('p1__tool_07'), hasNever: fullNames.includes('priv__never'), hasHidden: fullNames.includes('hid__read'),
        overflowOk: overflowRes.ok && overflowRes.value === 'p1.tool_33',
        modalNames, bgBlockedCode: bgBlocked.code, confirmNames, confirmExposed, ariaExposed,
        usedInteraction, taintedDoors, midTaintCode: midTaint.code, dangerRuns,
        protoBadCode: protoBad.code, protoClean: ({}).polluted === undefined,
        dupThrows, afterBrowserAbort, leaked: window.__LEAK_AUDIT.count() - baseLeaks,
      };
    `);
    assert.equal(out['noopActive'], false);
    assert.equal(out['fullCount'], 32);
    assert.equal(out['hasInspect'], true);
    assert.equal(out['hasAct'], true);
    assert.equal(out['hasPrio'], true);
    assert.equal(out['hasNever'], false);
    assert.equal(out['hasHidden'], false);
    assert.equal(out['overflowOk'], true);
    assert.deepEqual(out['modalNames'], ['ui__inspect', 'ui__act', 'dlg__save']);
    assert.equal(out['bgBlockedCode'], 'E_NOT_FOUND');
    assert.deepEqual(out['confirmNames'], ['ui__inspect', 'ui__act']);
    assert.equal(out['confirmExposed'], false);
    assert.equal(out['ariaExposed'], false);
    assert.equal(out['usedInteraction'], true);
    assert.deepEqual(out['taintedDoors'], ['read']);
    assert.equal(out['midTaintCode'], 'E_TAINT_BLOCKED');
    assert.equal(out['dangerRuns'], 0);
    assert.equal(out['protoBadCode'], 'E_INVALID_ARGS');
    assert.equal(out['protoClean'], true);
    assert.equal(out['dupThrows'], 0);
    assert.equal(out['afterBrowserAbort'], 0);
    assert.equal(out['leaked'], 0);
  });

  it('enforces server.ts reply_nonce, expectEpoch E_STALE_TARGET + snapshot, live keyboard E_HUMAN_ACTIVE & stopAgentDriving', async () => {
    await freshPage();
    const out = await cdp!.evalJson<Record<string, unknown>>(sessionId, `
      const { createDispatcher } = await import('/core/dispatch.js');
      const { createWebMcpRegistry } = await import('/core/webmcp/registry.js');
      const { attachServerWebMcp } = await import('/shell/webmcp_server.js');

      const baseLeaks = window.__LEAK_AUDIT.count();
      const app = document.getElementById('app');
      const mkPane = (id) => {
        const p = document.createElement('div');
        p.setAttribute('data-pane-id', id);
        p.style.cssText = 'width:320px;height:200px';
        const inp = document.createElement('input');
        p.appendChild(inp);
        app.appendChild(p);
        return { p, inp };
      };
      const a = mkPane('editor');
      const b = mkPane('sidebar');

      const disp = createDispatcher();
      const ac = new AbortController();
      disp.observeHumanActivity(document, ac.signal);
      const reg = createWebMcpRegistry({ dispatcher: disp, getTabId: () => 'tab_cdp_1', getView: () => 'main' });

      let count = 0;
      const drv = reg.attachDrivable(a.p, {
        key: 'editor.list', role: 'list', label: 'Items',
        state: () => ({ count }),
        commands: [
          { id: 'editor.bump', title: 'Bump', description: 'Bump', door: 'two-way', capabilities: ['ui.select'], run: () => { ++count; drv.bumpEpoch(); return count; } },
          { id: 'editor.peek', title: 'Peek', description: 'Peek', door: 'read', capabilities: ['ui.read'], run: () => count },
        ],
      }, { signal: ac.signal });
      reg.registerCommand({ id: 'sidebar.ping', title: 'Ping', description: 'Ping', door: 'two-way', capabilities: ['ui.select'], run: () => 'pong' }, { scope: b.p, signal: ac.signal });
      reg.registerCommand({
        id: 'sidebar.slow', title: 'Slow', description: 'Slow op', door: 'two-way', capabilities: ['ui.select'],
        run: (_args, ctx) => new Promise((_res, rej) => ctx.signal.addEventListener('abort', () => rej(new Error('aborted')), { once: true })),
      }, { scope: b.p, signal: ac.signal });

      const replies = [];
      let announced = null;
      const bridge = attachServerWebMcp({
        registry: reg, dispatcher: disp, tabId: 'tab_cdp_1', signal: ac.signal,
        transport: {
          announce: (p) => { announced = p; },
          subscribe: () => {},
          reply: (r) => { replies.push(r); },
        },
      });

      const nonce = (i) => 'nonce_secret_value_' + String(i).padStart(4, '0');
      const badNonce = await bridge.handleRequest({ req_id: 'r0', tab_id: 'tab_cdp_1', reply_nonce: 'short', kind: 'state' });
      const badTab = await bridge.handleRequest({ req_id: 'r0b', tab_id: 'tab_other', reply_nonce: nonce(99), kind: 'state' });
      const curEpoch = () => reg.inspect({ ref: drv.ref }).tree[0].stateEpoch;
      const e0 = curEpoch();
      const ok1 = await bridge.handleRequest({ req_id: 'r1', tab_id: 'tab_cdp_1', reply_nonce: nonce(1), kind: 'call', tool: 'editor.bump', ref: drv.ref, expect_epoch: e0 });
      const replay = await bridge.handleRequest({ req_id: 'r1', tab_id: 'tab_cdp_1', reply_nonce: nonce(1), kind: 'state' });
      const stale = await bridge.handleRequest({ req_id: 'r2', tab_id: 'tab_cdp_1', reply_nonce: nonce(2), kind: 'call', tool: 'editor.bump', ref: drv.ref, expect_epoch: e0 });
      const badRefType = await bridge.handleRequest({ req_id: 'r2b', tab_id: 'tab_cdp_1', reply_nonce: nonce(20), kind: 'call', tool: 'sidebar.ping', ref: 123 });

      // Simulate real human keydown in editor input -> editor write blocked (E_HUMAN_ACTIVE), read & sidebar succeed.
      a.inp.focus();
      a.inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
      const e1 = curEpoch();
      const humanBlocked = await bridge.handleRequest({ req_id: 'r3', tab_id: 'tab_cdp_1', reply_nonce: nonce(3), kind: 'call', tool: 'editor.bump', ref: drv.ref, expect_epoch: e1 });
      const readAllowed = await bridge.handleRequest({ req_id: 'r4', tab_id: 'tab_cdp_1', reply_nonce: nonce(4), kind: 'call', tool: 'editor.peek', ref: drv.ref });
      const siblingAllowed = await bridge.handleRequest({ req_id: 'r5', tab_id: 'tab_cdp_1', reply_nonce: nonce(5), kind: 'call', tool: 'sidebar.ping', pane_id: 'sidebar' });

      // In-flight slow call aborted cleanly by stopAgentDriving with echoed reply_nonce.
      const slowP = bridge.handleRequest({ req_id: 'r6', tab_id: 'tab_cdp_1', reply_nonce: nonce(6), kind: 'call', tool: 'sidebar.slow', pane_id: 'sidebar' });
      await new Promise((r) => setTimeout(r, 10));
      const abortedN = bridge.stopAgentDriving();
      const slowOut = await slowP;

      ac.abort();
      app.replaceChildren();
      return {
        announcedTab: announced?.tab_id,
        badNonce, badTab, replay,
        ok1: ok1.accepted && ok1.reply.ok && ok1.reply.reply_nonce === nonce(1),
        staleCode: stale.accepted && stale.reply.code,
        staleEpoch: stale.accepted && stale.reply.snapshot?.stateEpoch,
        badRefCode: badRefType.accepted && badRefType.reply.code,
        countAfterStale: count,
        humanCode: humanBlocked.accepted && humanBlocked.reply.code,
        readOk: readAllowed.accepted && readAllowed.reply.ok && readAllowed.reply.result === 1,
        siblingOk: siblingAllowed.accepted && siblingAllowed.reply.ok && siblingAllowed.reply.result === 'pong',
        abortedN, slowCode: slowOut.accepted && slowOut.reply.code,
        slowNonce: slowOut.accepted && slowOut.reply.reply_nonce === nonce(6),
        replyCount: replies.length,
        leaked: window.__LEAK_AUDIT.count() - baseLeaks,
      };
    `);
    assert.deepEqual(out['badNonce'], { accepted: false, code: 'E_BAD_NONCE' });
    assert.deepEqual(out['badTab'], { accepted: false, code: 'E_TAB_MISMATCH' });
    assert.deepEqual(out['replay'], { accepted: false, code: 'E_REPLAYED_REQ' });
    assert.equal(out['announcedTab'], 'tab_cdp_1');
    assert.equal(out['ok1'], true);
    assert.equal(out['staleCode'], 'E_STALE_TARGET');
    assert.equal(out['staleEpoch'], 2);
    assert.equal(out['badRefCode'], 'E_INVALID_ARGS');
    assert.equal(out['countAfterStale'], 1);
    assert.equal(out['humanCode'], 'E_HUMAN_ACTIVE');
    assert.equal(out['readOk'], true);
    assert.equal(out['siblingOk'], true);
    assert.equal(out['abortedN'], 1);
    assert.equal(out['slowCode'], 'E_ABORTED');
    assert.equal(out['slowNonce'], true);
    assert.equal(out['replyCount'], 7);
    assert.equal(out['leaked'], 0);
  });

  it('isolates mount.ts & 2-tier widgets.ts capabilities, fault rollback, taint propagation, reactive UiDocument & hot-reload', async () => {
    await freshPage();
    const out = await cdp!.evalJson<Record<string, unknown>>(sessionId, `
      const { createDispatcher } = await import('/core/dispatch.js');
      const { createKeyEngine } = await import('/core/key.js');
      const { createWebMcpRegistry } = await import('/core/webmcp/registry.js');
      const { mountContribution, mountDocument } = await import('/core/mount.js');
      const { createWidgetRegistry } = await import('/core/widgets.js');

      const baseLeaks = window.__LEAK_AUDIT.count();
      const app = document.getElementById('app');
      const slot = document.createElement('div');
      slot.style.cssText = 'width:400px;height:120px';
      app.appendChild(slot);

      const hostAc = new AbortController();
      const disp = createDispatcher();
      const keys = createKeyEngine({ signal: hostAc.signal, dispatch: (id) => disp.dispatch(id, {}, { source: 'key' }) });
      const reg = createWebMcpRegistry({ dispatcher: disp });
      const mutations = [];
      const qSubs = new Set();
      let qItems = [{ id: 'n1', label: 'Alpha' }];
      const state = {
        query: () => ({
          get value() { return { items: qItems, completeness: 'complete' }; },
          peek() { return { items: qItems, completeness: 'complete' }; },
          subscribe(fn) { qSubs.add(fn); return () => qSubs.delete(fn); },
        }),
        mutate: async (tx) => { mutations.push(tx); return { ok: true }; },
        local: (_sc, _k, fb) => { let v = fb; return { get value() { return v; }, set value(n) { v = n; }, peek: () => v }; },
      };

      const host = { signal: hostAc.signal, allowFirstParty: false, dispatcher: disp, keys, webmcp: reg, slots: { toolbar: slot }, state };

      // 1) Undeclared state.write:foo and disallowed first-party mount fail with E_CAPABILITY_DENIED.
      let fpCode = '', writeCode = '', boomErr = '';
      try {
        await mountContribution({ id: 'fp', trust: 'first-party', manifest: { capabilities: ['ui.read'] }, mount() {} }, host);
      } catch (e) { fpCode = e.code; }
      try {
        await mountContribution({
          id: 'unauth', trust: 'sandboxed', manifest: { capabilities: ['ui.read'] },
          mount(ctx) {
            ctx.registerCommand({ id: 'unauth.write', title: 'W', description: 'W', door: 'two-way', capabilities: ['state.write:foo'], run: () => 1 });
          },
        }, host);
      } catch (e) { writeCode = e.code; }

      // 2) Healthy sibling survives throwing contribution with 0 orphaned commands/slots/keys.
      const good = await mountContribution({
        id: 'good', trust: 'sandboxed', manifest: { capabilities: ['ui.read'] },
        mount(ctx) {
          const el = document.createElement('span');
          el.textContent = 'good';
          ctx.mountSlot('toolbar', el);
          ctx.registerCommand({ id: 'good.ping', title: 'Ping', description: 'Ping', door: 'read', capabilities: ['ui.read'], run: () => 'alive' });
        },
      }, host);
      try {
        await mountContribution({
          id: 'boom', trust: 'sandboxed', manifest: { capabilities: ['ui.read'] },
          mount(ctx) {
            ctx.mountSlot('toolbar', document.createElement('b'));
            ctx.registerCommand({ id: 'boom.tmp', title: 'T', description: 'T', door: 'read', capabilities: ['ui.read'], run: () => 1 });
            ctx.registerKeybinding({ chord: 'Mod+Shift+k', command: 'boom.tmp' });
            throw new Error('crash');
          },
        }, host);
      } catch (e) { boomErr = e.code; }

      const slotAfterBoom = slot.childNodes.length;
      const boomCmd = disp.resolveCommand('boom.tmp', null);
      const goodRes = await disp.dispatch('good.ping', {}, { source: 'pointer' });

      // 3) 2-tier WidgetRegistry + frameFactory isolation + taint clamp + hot-reload + live UiDocument reactivity.
      const theme = { value: { id: 'imp', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }, peek() { return this.value; } };
      let frameMounts = 0, frameWriteDenied = '', frameRawLeak = true;
      const wreg = createWidgetRegistry({
        state, theme, dispatcher: disp, webmcp: reg, allowFirstParty: true,
        async frameFactory(root, req) {
          frameMounts++;
          frameRawLeak = req.state === state;
          const badge = document.createElement('div');
          badge.textContent = req.entry + ':' + frameMounts;
          root.appendChild(badge);
          try { await req.state.mutate({ clientOpId: 'op1', door: 'two-way', ops: [{ put: { table: 'notes' } }] }); }
          catch (e) { frameWriteDenied = e.code; }
        },
      });
      wreg.register({
        schemaVersion: 1, kind: 'ext.viewer', title: 'Viewer', mode: 'frame', entry: 'dist/view.js',
        slot: 'main', order: 20,
        capabilities: { capabilities: ['ui.read', 'state.write:notes'], writes: ['notes'], tainted: true },
      }, { trust: 'sandboxed' });
      wreg.register({
        schemaVersion: 1, kind: 'core.list', title: 'List', mode: 'spec',
        slot: 'main', order: 10,
        capabilities: { capabilities: ['ui.read', 'state.read:items'], reads: ['items'] },
        spec: {
          schemaVersion: 1, id: 'workbench.list_doc',
          queries: { items: { kind: 'nodes', tags: ['items'] } },
          root: { id: 'r', tag: 'imp-stack', each: { source: { $ref: 'query.items' }, template: { id: 'row', tag: 'imp-badge', props: { label: { $ref: 'item.label' } } } } },
        },
      }, { trust: 'first-party' });

      const slotOrder = wreg.list('main').map((w) => w.manifest.kind);
      const pFrame = document.createElement('div');
      const pSpec = document.createElement('div');
      app.append(pFrame, pSpec);
      const wAc = new AbortController();
      const mf = await wreg.mount({ kind: 'ext.viewer', paneId: 'pf', root: pFrame, signal: wAc.signal });
      const ms = await wreg.mount({ kind: 'core.list', paneId: 'ps', root: pSpec, signal: wAc.signal });
      const countBefore = pSpec.querySelectorAll('imp-badge').length;
      qItems = [{ id: 'n1', label: 'Alpha' }, { id: 'n2', label: 'Beta' }];
      for (const fn of qSubs) fn();
      const countAfter = pSpec.querySelectorAll('imp-badge').length;
      await wreg.reload('ext.viewer');
      const reloadedText = pFrame.textContent;

      // Also verify mountDocument rejects javascript: URLs in real DOM.
      const badBox = document.createElement('div');
      const badUrl = mountDocument(badBox, {
        schemaVersion: 1, id: 'xss',
        root: { id: 'a', tag: 'imp-link', props: { href: 'javascript:alert(1)' } },
      }, { state, manifest: { capabilities: ['ui.read'] }, scopeId: 's', mode: 'inline', signal: wAc.signal });

      wAc.abort();
      good.unmount();
      hostAc.abort();
      keys.destroy?.();
      app.replaceChildren();
      return {
        fpCode, writeCode, boomErr, slotAfterBoom, boomGone: boomCmd === null,
        goodOk: goodRes.ok && goodRes.value === 'alive',
        slotOrder, frameWriteDenied, frameRawLeak, frameTainted: mf.isTainted(),
        countBefore, countAfter, qSubsAfterAbort: qSubs.size, mutationsCount: mutations.length,
        reloadedText, msKind: ms.kind,
        badUrlCode: !badUrl.ok && badUrl.diagnostics[0].code,
        leaked: window.__LEAK_AUDIT.count() - baseLeaks,
      };
    `);
    assert.equal(out['fpCode'], 'E_CAPABILITY_DENIED');
    assert.equal(out['writeCode'], 'E_CAPABILITY_DENIED');
    assert.equal(out['boomErr'], 'E_MOUNT_FAILED');
    assert.equal(out['slotAfterBoom'], 1);
    assert.equal(out['boomGone'], true);
    assert.equal(out['goodOk'], true);
    assert.deepEqual(out['slotOrder'], ['core.list', 'ext.viewer']);
    assert.equal(out['frameWriteDenied'], 'E_TAINT_BLOCKED');
    assert.equal(out['frameRawLeak'], false);
    assert.equal(out['frameTainted'], true);
    assert.equal(out['countBefore'], 1);
    assert.equal(out['countAfter'], 2);
    assert.equal(out['qSubsAfterAbort'], 0);
    assert.equal(out['mutationsCount'], 0);
    assert.equal(out['reloadedText'], 'dist/view.js:2');
    assert.equal(out['badUrlCode'], 'E_UNSAFE_URL');
    assert.equal(out['leaked'], 0);
  });

  it('validates layout.ts invariants, 0-reparent wide->mobile->wide reflow, focus-preserving movePaneElement & real CSS reserved insets', async () => {
    await freshPage();
    const out = await cdp!.evalJson<Record<string, unknown>>(sessionId, `
      const {
        validateLayout, resolveLayout, applyLayoutMutation, resizeSplit,
        resetLayoutDelta, computeSafeWorkRect, applyReservedInsets,
        movePaneElement, findSpatialNeighbor,
      } = await import('/core/layout.js');

      const baseLeaks = window.__LEAK_AUDIT.count();
      const app = document.getElementById('app');
      const raw = {
        schemaVersion: 1, id: 'workbench',
        root: {
          id: 'shell', tag: 'imp-shell',
          children: [
            {
              id: 'main_split', tag: 'imp-split', slot: 'main',
              props: {
                orientation: 'horizontal', sizes: [0.3, 0.7], minSize: [0.2, 0.3],
                breakpoints: [{ belowPx: 900, mode: 'drawer-lead', primary: 'detail' }, { belowPx: 640, mode: 'nav-stack', primary: 'detail' }],
              },
              children: [
                { id: 'nav', tag: 'imp-pane', props: { widget: 'core.nav' } },
                { id: 'detail', tag: 'imp-pane', props: { widget: 'core.detail' } },
              ],
            },
            { id: 'omnibox', tag: 'imp-pane', slot: 'float', props: { widget: 'core.omnibox', pin: 'global', anchor: 'bottom-center', offset: [0, 12], width: 420, height: 48 } },
            { id: 'pip', tag: 'imp-pane', slot: 'float', props: { widget: 'core.pip', anchor: 'free', offset: [2000, 1500], width: 300, height: 200 } },
          ],
        },
      };
      const v = validateLayout(raw);
      const doc = v.value;
      const closeGlobal = applyLayoutMutation({}, doc, { op: 'close', paneId: 'omnibox' });
      const badRatio = resizeSplit({}, doc, 'main_split', [0.1, 0.9]);
      const resized = resizeSplit({}, doc, 'main_split', [0.4, 0.6]);
      const split = applyLayoutMutation(resized.value, doc, { op: 'split', targetId: 'detail', newPaneId: 'aux', widget: 'core.aux', orientation: 'vertical', ratio: 0.5 });

      const bottomChrome = document.createElement('div');
      bottomChrome.style.cssText = 'position:fixed;left:0;right:0;bottom:0;height:52px';
      app.appendChild(bottomChrome);
      const br = bottomChrome.getBoundingClientRect();
      const vp = { width: document.documentElement.clientWidth, height: document.documentElement.clientHeight };
      const sw = computeSafeWorkRect(vp, {
        chrome: [{ slot: 'bottombar', rect: { x: br.x, y: br.y, left: br.left, top: br.top, width: br.width, height: br.height, right: br.right, bottom: br.bottom } }],
      });
      applyReservedInsets(app, sw.insets, sw.rect);
      const reserveBottom = getComputedStyle(app).getPropertyValue('--imp-reserve-bottom').trim();
      const heightDelta = vp.height - sw.rect.height;

      const wide = resolveLayout(doc, { width: 1440, height: 900, deltas: { wide: split.value.delta } });
      const mobile = resolveLayout(doc, { width: 390, height: 844, deltas: { wide: split.value.delta } });
      const wideAgain = resolveLayout(doc, { width: 1440, height: 900, deltas: { wide: split.value.delta } });
      const afterReset = resolveLayout(doc, { width: 1440, height: 900, delta: resetLayoutDelta() });
      const baseWide = resolveLayout(doc, { width: 1440, height: 900 });

      // Atomic movePaneElement preserves DOM node identity (and focus under moveBefore).
      const host = document.createElement('div');
      const elA = document.createElement('div');
      const btnA = document.createElement('button');
      elA.appendChild(btnA);
      const elB = document.createElement('div');
      host.append(elA, elB);
      app.appendChild(host);
      btnA.focus();
      movePaneElement(host, elB, elA);
      const movedFirst = host.firstElementChild === elB;
      const focusKept = document.activeElement === btnA;

      const rightOf = findSpatialNeighbor({
        nav: { x: 0, y: 0, left: 0, top: 0, width: 300, height: 700, right: 300, bottom: 700 },
        detail: { x: 300, y: 0, left: 300, top: 0, width: 980, height: 700, right: 1280, bottom: 700 },
      }, 'nav', 'right');

      app.replaceChildren();
      return {
        valid: v.ok,
        closeGlobalCode: !closeGlobal.ok && closeGlobal.diagnostics[0].code,
        badRatioCode: !badRatio.ok && badRatio.diagnostics[0].code,
        reserveBottom, heightDelta,
        wideOrder: wide.paneOrder, mobileOrder: mobile.paneOrder, wideAgainOrder: wideAgain.paneOrder,
        mobileMode: mobile.splits.main_split.mode, mobilePipDemoted: mobile.panes.pip.demotedFloat,
        mobileOmniLive: !mobile.panes.omnibox.inert,
        widePipClamped: wide.panes.pip.float.offset[0] <= wide.safeWorkRect.width - 300,
        reparents: wide.reparentCount + mobile.reparentCount + wideAgain.reparentCount,
        resetExact: JSON.stringify(afterReset) === JSON.stringify(baseWide),
        movedFirst, focusKept, rightOf,
        leaked: window.__LEAK_AUDIT.count() - baseLeaks,
      };
    `);
    assert.equal(out['valid'], true);
    assert.equal(out['closeGlobalCode'], 'E_GLOBAL_PIN_PROTECTED');
    assert.equal(out['badRatioCode'], 'E_MIN_SIZE');
    assert.equal(out['reserveBottom'], '52px');
    assert.equal(out['heightDelta'], 52);
    assert.deepEqual(out['wideOrder'], ['nav', 'detail', 'aux', 'omnibox', 'pip']);
    assert.deepEqual(out['mobileOrder'], ['nav', 'detail', 'omnibox', 'pip']);
    assert.deepEqual(out['wideAgainOrder'], ['nav', 'detail', 'aux', 'omnibox', 'pip']);
    assert.equal(out['mobileMode'], 'nav-stack');
    assert.equal(out['mobilePipDemoted'], true);
    assert.equal(out['mobileOmniLive'], true);
    assert.equal(out['widePipClamped'], true);
    assert.equal(out['reparents'], 0);
    assert.equal(out['resetExact'], true);
    assert.equal(out['movedFirst'], true);
    assert.equal(out['focusKept'], true);
    assert.equal(out['rightOf'], 'detail');
    assert.equal(out['leaked'], 0);
  });
});
