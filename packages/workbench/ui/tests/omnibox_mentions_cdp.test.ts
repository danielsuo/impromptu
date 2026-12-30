// Headless Chrome CDP regression test for omnibox `@` mention deduplication, principal ID
// normalization, canonical icons (`bot` agent, `inbox` role, `user` human), grouped `Roles`
// separation, exact/prefix-first ranking, selection + `extractMentions()`, and empty states
// when `workbench.omnibox.mentions` and `swarm.omnibox.mentions` (plus extra sync/async `@`
// providers) are mounted simultaneously (task-6341).

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer, type Server} from 'node:http';
import type {AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent} from '../../../../clients/web/tests/craft_tier_a.ts';

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

interface OptionRowSnapshot {
  readonly id: string;
  readonly label: string;
  readonly desc: string;
  readonly icon: string;
  readonly iconMissing: boolean;
  readonly group: string;
  readonly cat: string;
}

interface PopupSnapshot {
  readonly open: boolean;
  readonly headers: readonly string[];
  readonly rows: readonly OptionRowSnapshot[];
  readonly emptyVisible: boolean;
  readonly emptyText: string;
  readonly hiddenBelowPx: number;
}

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI_DIR = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI_DIR, '../../..');
const UI_DIR = resolve(REPO_ROOT, 'clients', 'web');
const SWARM_DIST_DIR = resolve(REPO_ROOT, 'packages/swarm/ui/dist');
const WB_DIST_DIR = resolve(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_BIN = findChromeBin();
const SHOT_DIR = process.env['IMP_MENTION_SHOT_DIR']?.trim() || '';
const SKIP_REASON = !CHROME_BIN && !REQUIRE_CDP
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : false;

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const COMPONENT_SHEETS = [
  'icon', 'avatar', 'badge', 'button', 'kbd', 'toast', 'dialog', 'scroll', 'shell',
  'state_card', 'omnibox', 'feed', 'message', 'code_block', 'markdown',
] as const;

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
    const direct = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (direct.startsWith(`${UI_DIR}/`) && existsSync(direct)) return direct;
    const slash = rel.lastIndexOf('/');
    const nested = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return nested.startsWith(`${UI_DIR}/`) && existsSync(nested) ? nested : null;
  }
  return null;
}

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/dist/`,
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/dist/`,
  };
  for (const key of Object.keys(MANIFEST.assets)) {
    if (!key.endsWith('.js')) continue;
    if (key.startsWith('ui/core/')) {
      const rel = key.slice('ui/core/'.length);
      imports[`@imp/core/${rel}`] = `${base}/core/${rel}`;
      imports[`@imp/core/${rel.slice(0, -3)}`] = `${base}/core/${rel}`;
    } else if (key.startsWith('ui/components/')) {
      const rel = key.slice('ui/components/'.length);
      imports[`@imp/components/${rel}`] = `${base}/components/${rel}`;
      imports[`@imp/components/${rel.slice(0, -3)}`] = `${base}/components/${rel}`;
    }
  }
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

function buildHtml(origin: string): string {
  const compLinks = COMPONENT_SHEETS
    .filter((n) => existsSync(join(UI_DIR, 'components', `${n}.css`)))
    .map((n) => `<link rel="stylesheet" href="${origin}/assets/ui/components/${n}.css">`)
    .join('\n  ');
  return `<!doctype html>
<html lang="en" data-theme="default" data-mode="light">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Omnibox @mention Dedup CDP</title>
  <link rel="stylesheet" href="${origin}/assets/ui/theme.css">
  ${compLinks}
  <link rel="stylesheet" href="${origin}/plugin-assets/workbench/omnibox.css">
  <style>
    html, body { margin: 0; padding: 0; inline-size: 100%; block-size: 100%; background: var(--imp-bg); color: var(--imp-fg); }
    #stage {
      box-sizing: border-box;
      inline-size: 100%;
      block-size: 100%;
      display: flex;
      flex-direction: column;
      justify-content: flex-end;
      padding: 16px;
    }
    #dock { inline-size: 100%; max-inline-size: 720px; margin-inline: auto; }
  </style>
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <main id="stage"><div id="dock"></div></main>
  <script type="module">
    import * as reactive from '@imp/core/reactive.js';
    import * as dispatch from '@imp/core/dispatch.js';
    import * as key from '@imp/core/key.js';
    import * as stateMod from '@imp/core/state.js';
    import * as memMod from '@imp/core/transports/memory.js';
    import * as omniComp from '@imp/components/omnibox.js';
    import * as wbIndex from '@plugin/workbench/index.js';
    import * as wbOmnibox from '@plugin/workbench/omnibox.js';
    import * as swarm from '@plugin/swarm/index.js';
    const wb = { ...wbIndex, ...wbOmnibox };

    function makeAgentNode(id, tags, body = {}, updatedAt = 1_000_000, version = 1) {
      return { id, tags, body, owner: id, version, created_at: updatedAt - 1000, updated_at: updatedAt, deleted: false };
    }

    function makeSwarmState(nodesSig) {
      return {
        query: () => reactive.computed(() => ({ items: nodesSig.value, total: nodesSig.value.length, loading: false })),
        local: {
          transient: (_k, init) => reactive.signal(init),
          persisted: (_k, init) => reactive.signal(init),
        },
      };
    }

    function mountHarness(cfg = {}) {
      const dock = document.getElementById('dock');
      dock.replaceChildren();
      const ac = new AbortController();
      const dispatcher = dispatch.createDispatcher();
      const keyEngine = key.createKeyEngine({
        preset: 'minimal',
        platform: key.detectPlatform(),
        singleKeyPrefixesEnabled: false,
        target: document,
        signal: ac.signal,
        getDoor: (id, t) => dispatcher.getDoor(id, t),
        getCommandTitle: (id, t) => dispatcher.resolveCommand(id, t)?.spec.title,
        onDispatch: (req) => { void dispatcher.dispatch(req.command, req.args ?? {}); },
      });
      const uiState = stateMod.createState({
        storeId: 'test-' + Math.random().toString(36).slice(2),
        transport: memMod.createMemoryTransport(),
      });
      const drafts = wb.createDraftStore({ loadSync: () => ({}), save: () => {} });
      const mentionsSig = reactive.signal(cfg.mentions ?? []);
      const extraProviders = reactive.signal(cfg.extraProviders ?? []);
      const disabledSig = reactive.signal(cfg.disabledPlugins ?? []);
      const composerSig = reactive.computed(() =>
        disabledSig.value.includes('swarm')
          ? null
          : { commandId: 'swarm.message.send', targetPageId: 'chat', detailParam: 'thread', supportsAttachments: true },
      );
      const mounted = wb.mountWorkbenchOmnibox(dock, {
        view: reactive.signal('chat'),
        thread: reactive.signal(''),
        chipDismissed: reactive.signal(false),
        drafts,
        dispatcher,
        keyEngine,
        state: uiState,
        slashAliases: [],
        composer: composerSig,
        isPluginDisabled: (p) => disabledSig.value.includes(p),
        getMentionCandidates: () => mentionsSig.value,
        extraProviders,
        uploadAttachment: async () => { throw new Error('unused'); },
        jumpToTarget: () => {},
        signal: ac.signal,
      });
      return {
        ac,
        mounted,
        box: mounted.element,
        mentionsSig,
        extraProviders,
        disabledSig,
        dispose() {
          ac.abort();
          drafts.dispose();
          uiState.dispose();
          dock.replaceChildren();
        },
      };
    }

    async function typeInto(box, val) {
      const inp = box.inputElement;
      inp.focus();
      inp.value = val;
      inp.setSelectionRange(val.length, val.length);
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    }

    function snapPopup(box) {
      const pop = box.querySelector('[data-part="popup"]');
      const empty = box.querySelector('[data-part="empty"]');
      const headers = Array.from(box.querySelectorAll('[data-part="group-header"]'))
        .map((el) => (el.textContent ?? '').trim());
      const rows = Array.from(box.querySelectorAll('[data-part="option"]')).map((el) => {
        const ic = el.querySelector('imp-icon.imp-omnibox-option-icon');
        return {
          id: el.dataset.itemId ?? '',
          label: (el.querySelector('.imp-omnibox-option-label')?.textContent ?? '').trim(),
          desc: (el.querySelector('.imp-omnibox-option-desc')?.textContent ?? '').trim(),
          icon: ic?.getAttribute('name') ?? '',
          iconMissing: Boolean(ic?.hasAttribute('data-missing')),
          group: el.dataset.group ?? '',
          cat: (el.querySelector('.imp-omnibox-cat')?.textContent ?? '').trim(),
        };
      });
      return {
        open: Boolean(box.popupOpen && pop && !pop.hidden),
        headers,
        rows,
        emptyVisible: Boolean(empty && !empty.hidden),
        emptyText: (empty?.textContent ?? '').trim(),
        hiddenBelowPx: parseFloat(box.querySelector('[data-part="list"]')?.lastElementChild?.style?.blockSize || '0') || 0,
      };
    }

    window.__mentionTest = {
      reactive, dispatch, key, stateMod, memMod, omniComp, wb, swarm,
      makeAgentNode, makeSwarmState, mountHarness, typeInto, snapPopup,
    };
    window.__mentionReady = true;
  </script>
</body>
</html>`;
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
      const arr = listeners.get(method) ?? [];
      arr.push(fn);
      listeners.set(method, arr);
    },
    close() {
      try { ws.close(); } catch { /* ignore */ }
    },
  };
}

async function evalJs(cdp: CdpSession, expression: string): Promise<unknown> {
  const res = await cdp.send('Runtime.evaluate', {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  const exc = res['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
  if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'Runtime.evaluate failed');
  const val = res['result'] as { value?: unknown } | undefined;
  return val?.value;
}

describe('omnibox @mention deduplication & canonical icons (CDP)', { skip: SKIP_REASON }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let profileDir = '';
  let origin = '';
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const badHttp: string[] = [];

  before(async () => {
    assert.ok(CHROME_BIN, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });
    profileDir = mkdtempSync(join(resolveTmpParent(), 'imp-mention-cdp-'));

    server = createServer((req, res) => {
      const url = new URL(req.url ?? '/', origin || 'http://127.0.0.1');
      const path = url.pathname;
      if (path === '/' || path === '/index.html') {
        res.writeHead(200, { 'content-type': MIME['.html'], 'cache-control': 'no-store' });
        res.end(buildHtml(origin));
        return;
      }
      if (path === '/favicon.ico') { res.writeHead(204); res.end(); return; }
      if (path.startsWith('/assets/')) {
        const file = resolveUiAsset(path.slice('/assets/'.length));
        if (!file) { res.writeHead(404); res.end('not found'); return; }
        res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
        res.end(readFileSync(file));
        return;
      }
      if (path.startsWith('/plugin-assets/workbench/dist/')) {
        const file = resolve(WB_DIST_DIR, path.slice('/plugin-assets/workbench/dist/'.length));
        if (!file.startsWith(`${WB_DIST_DIR}/`) || !existsSync(file)) { res.writeHead(404); res.end('not found'); return; }
        res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
        res.end(readFileSync(file));
        return;
      }
      if (path.startsWith('/plugin-assets/workbench/')) {
        const file = resolve(WB_UI_DIR, path.slice('/plugin-assets/workbench/'.length));
        if (!file.startsWith(`${WB_UI_DIR}/`) || !file.endsWith('.css') || !existsSync(file)) {
          res.writeHead(404); res.end('not found'); return;
        }
        res.writeHead(200, { 'content-type': MIME['.css'] });
        res.end(readFileSync(file));
        return;
      }
      if (path.startsWith('/plugin-assets/swarm/dist/')) {
        const file = resolve(SWARM_DIST_DIR, path.slice('/plugin-assets/swarm/dist/'.length));
        if (!file.startsWith(`${SWARM_DIST_DIR}/`) || !existsSync(file)) { res.writeHead(404); res.end('not found'); return; }
        res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
        res.end(readFileSync(file));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });

    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    chrome = spawn(CHROME_BIN, [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-background-networking',
      '--remote-debugging-port=0',
      `--user-data-dir=${profileDir}`,
      'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 20_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(timer); res(m[1]); }
      });
      chrome!.once('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited (${code}): ${buf}`)); });
    });

    const browserCdp = await openCdp(browserWs);
    const { targetId } = await browserCdp.send('Target.createTarget', { url: 'about:blank' }) as { targetId: string };
    const wsBase = new URL(browserWs);
    browserCdp.close();
    cdp = await openCdp(`ws://${wsBase.host}/devtools/page/${targetId}`);
    await cdp.send('Runtime.enable');
    await cdp.send('Page.enable');
    await cdp.send('Network.enable');
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') {
        const args = (p['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        consoleErrors.push(args.map((a) => String(a.description ?? a.value ?? '')).join(' '));
      }
    });
    cdp.on('Runtime.exceptionThrown', (p) => {
      const d = p['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(d?.exception?.description ?? d?.text ?? 'exception');
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if ((r?.status ?? 0) >= 400) badHttp.push(`${r?.status} ${r?.url}`);
    });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 851, height: 488, deviceScaleFactor: 2, mobile: false });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    await evalJs(cdp, `new Promise((res, rej) => {
      const t0 = Date.now();
      const tick = () => {
        if (window.__mentionReady) return res();
        if (Date.now() - t0 > 15000) return rej(new Error('harness boot timeout'));
        setTimeout(tick, 25);
      };
      tick();
    })`);
  });

  after(async () => {
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      chrome.kill('SIGTERM');
      await new Promise<void>((res) => {
        const t = setTimeout(() => { try { chrome?.kill('SIGKILL'); } catch { /* ignore */ } res(); }, 3_000);
        chrome!.once('exit', () => { clearTimeout(t); res(); });
      });
    }
    if (server) await new Promise<void>((res) => server!.close(() => res()));
    if (profileDir) rmSync(profileDir, { recursive: true, force: true });
  });

  it('1. deduplicates simultaneous workbench + swarm @ providers with canonical icons, grouped Roles & prefix-first filtering', async () => {
    const out = (await evalJs(cdp!, `(async () => {
      const T = window.__mentionTest;
      const now = 5_000_000;
      const nodesSig = T.reactive.signal([
        T.makeAgentNode('agent:worker1', ['actor', 'agent', 'role:worker'], { spec: { role: 'worker' }, status: 'working', heartbeat_ms: now - 500 }, now - 500),
        T.makeAgentNode('agent:reviewer', ['actor', 'agent', 'role:reviewer'], { spec: { role: 'reviewer' }, status: 'idle', heartbeat_ms: now - 500 }, now - 500),
        T.makeAgentNode('agent:lead', ['actor', 'agent', 'role:lead'], { status: 'idle', heartbeat_ms: now - 500 }, now - 500),
      ]);
      const pAc = new AbortController();
      const swarmProv = T.swarm.createSwarmMentionsProvider(T.makeSwarmState(nodesSig), {
        signal: pAc.signal,
        now: () => now,
      });
      // Exact duplicate bootstrap payload that shell.ts fetchBootstrap() emits for the same 3 agents.
      const h = T.mountHarness({
        mentions: [
          { id: 'worker1', kind: 'agent', role: 'worker', online: true },
          { id: 'role:worker', kind: 'role', role: 'worker', online: true },
          { id: 'reviewer', kind: 'agent', role: 'reviewer', online: true },
          { id: 'role:reviewer', kind: 'role', role: 'reviewer', online: true },
          { id: 'lead', kind: 'agent', role: 'lead', online: true },
          { id: 'role:lead', kind: 'role', role: 'lead', online: true },
        ],
        extraProviders: [swarmProv],
      });
      window.__activeHarness = { h, pAc };

      await T.typeInto(h.box, '@');
      const all = T.snapPopup(h.box);
      const overflow851 = document.documentElement.scrollWidth > window.innerWidth + 1;

      await T.typeInto(h.box, '@le');
      const le = T.snapPopup(h.box);
      await T.typeInto(h.box, '@wo');
      const wo = T.snapPopup(h.box);
      await T.typeInto(h.box, '@re');
      const re = T.snapPopup(h.box);
      await T.typeInto(h.box, '@w');
      const w = T.snapPopup(h.box);
      await T.typeInto(h.box, '@role:');
      const roleAll = T.snapPopup(h.box);
      await T.typeInto(h.box, '@role:le');
      const roleLe = T.snapPopup(h.box);

      // Selection via Enter + second @role: mention via Tab -> clean '@<id> ' & exact extractMentions().
      await T.typeInto(h.box, '@le');
      h.box.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await new Promise((r) => requestAnimationFrame(r));
      const afterEnter = h.box.value;

      await T.typeInto(h.box, afterEnter + 'and @role:le');
      h.box.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
      await new Promise((r) => requestAnimationFrame(r));
      const afterTabRole = h.box.value;
      const extracted = [...T.wb.extractMentions(afterTabRole)];

      // Exact & prefix handle matches must beat role-only matches (lead > leader > alice > @role:lead).
      nodesSig.value = [
        ...nodesSig.value,
        T.makeAgentNode('agent:alice', ['actor', 'agent', 'role:lead'], { role: 'lead', status: 'working', heartbeat_ms: now - 100 }, now - 100),
        T.makeAgentNode('agent:leader', ['actor', 'agent', 'role:worker'], { role: 'worker', status: 'idle', heartbeat_ms: now - 200 }, now - 200),
      ];
      await T.typeInto(h.box, '@lead');
      const leadRank = T.snapPopup(h.box).rows.map((r) => r.label);

      // Restore 3-agent '@' popup for optional screenshot capture.
      nodesSig.value = nodesSig.value.slice(0, 3);
      await T.typeInto(h.box, '@');
      return { all, le, wo, re, w, roleAll, roleLe, leadRank, afterEnter, afterTabRole, extracted, overflow851 };
    })()`)) as {
      all: PopupSnapshot;
      le: PopupSnapshot;
      wo: PopupSnapshot;
      re: PopupSnapshot;
      w: PopupSnapshot;
      roleAll: PopupSnapshot;
      roleLe: PopupSnapshot;
      leadRank: string[];
      afterEnter: string;
      afterTabRole: string;
      extracted: string[];
      overflow851: boolean;
    };

    assert.equal(out.all.open, true);
    assert.deepEqual(
      out.all.rows.map((r) => [r.label, r.icon, r.group]),
      [
        ['@worker1', 'bot', 'Online'],
        ['@lead', 'bot', 'Online'],
        ['@reviewer', 'bot', 'Online'],
        ['@role:lead', 'inbox', 'Roles'],
        ['@role:reviewer', 'inbox', 'Roles'],
        ['@role:worker', 'inbox', 'Roles'],
      ],
      `unexpected '@' rows (${out.all.rows.length}): ${JSON.stringify(out.all.rows.map((r) => [r.id, r.label, r.icon, r.desc, r.group]))}`,
    );
    assert.deepEqual(out.all.headers, ['Online', 'Roles'], `expected grouped Online/Roles headers, got ${JSON.stringify(out.all.headers)}`);
    assert.equal(out.all.hiddenBelowPx, 0, 'no duplicate rows may be hidden below the virtualizer fold');
    assert.ok(out.all.rows.every((r) => !r.iconMissing), 'every mention icon must resolve in ICON_GLYPHS');
    assert.equal(out.all.rows[0]?.desc, 'worker · Working');
    assert.equal(out.all.rows[1]?.desc, 'lead · Idle');
    assert.equal(out.all.rows[3]?.desc, 'Role · 1 online');
    assert.equal(out.overflow851, false);

    assert.deepEqual(out.le.rows.map((r) => r.label), ['@lead', '@role:lead']);
    assert.deepEqual(out.wo.rows.map((r) => r.label), ['@worker1', '@role:worker']);
    assert.deepEqual(out.re.rows.map((r) => r.label), ['@reviewer', '@role:reviewer']);
    assert.equal(out.w.rows[0]?.label, '@worker1', 'prefix @worker1 must rank before substring @reviewer');
    assert.deepEqual(
      out.roleAll.rows.map((r) => [r.label, r.icon]).sort((a, b) => a[0]!.localeCompare(b[0]!)),
      [
        ['@role:lead', 'inbox'],
        ['@role:reviewer', 'inbox'],
        ['@role:worker', 'inbox'],
      ],
    );
    assert.deepEqual(out.roleLe.rows.map((r) => r.label), ['@role:lead']);
    assert.deepEqual(out.leadRank, ['@lead', '@leader', '@alice', '@role:lead']);

    assert.equal(out.afterEnter, '@lead ');
    assert.equal(out.afterTabRole, '@lead and @role:lead ');
    assert.deepEqual(out.extracted, ['lead', 'role:lead']);

    for (const [name, width, height, mobile] of [
      ['mentions-851x488.png', 851, 488, false],
      ['mentions-1440x900.png', 1440, 900, false],
      ['mentions-390x844.png', 390, 844, true],
    ] as const) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 2, mobile });
      const overflow = (await evalJs(cdp!, `new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(() => res(document.documentElement.scrollWidth > window.innerWidth + 1))))`)) as boolean;
      assert.equal(overflow, false, `horizontal overflow at ${width}x${height}`);
      if (SHOT_DIR) {
        const shot = await cdp!.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
        writeFileSync(join(SHOT_DIR, name), Buffer.from(shot.data, 'base64'));
      }
    }
    await evalJs(cdp!, `(() => { window.__activeHarness?.pAc.abort(); window.__activeHarness?.h.dispose(); delete window.__activeHarness; })()`);
  });

  it('2. normalizes foo/@foo/@@foo/agent:foo/@agent:foo, duplicate Store nodes, mismatched icons, async providers & preserves @note:*', async () => {
    const out = (await evalJs(cdp!, `(async () => {
      const T = window.__mentionTest;
      const now = 6_000_000;
      const nodesSig = T.reactive.signal([
        // Duplicate/unnormalized Store agent nodes for lead + stale offline duplicate.
        T.makeAgentNode('lead', ['actor', 'agent'], { status: 'offline' }, now - 900_000, 1),
        T.makeAgentNode('agent:lead', ['actor', 'agent', 'role:lead'], { role: 'lead', status: 'working', heartbeat_ms: now - 300 }, now - 300, 3),
        T.makeAgentNode('@agent:lead', ['actor', 'agent'], { status: 'idle', heartbeat_ms: now - 5_000 }, now - 5_000, 2),
        // Human node colliding with agent handle + distinct human node.
        T.makeAgentNode('human:lead', ['actor', 'human'], {}, now - 200, 1),
        T.makeAgentNode('human:alex', ['actor', 'human'], {}, now - 200, 1),
      ]);
      const pAc = new AbortController();
      const swarmProv = T.swarm.createSwarmMentionsProvider(T.makeSwarmState(nodesSig), {
        signal: pAc.signal,
        now: () => now,
      });
      const noisySyncProv = {
        id: 'test.noisy.mentions',
        triggers: ['@'],
        query: () => [
          { id: 'noisy:1', label: '@agent:lead', insertText: '@agent:lead', icon: 'cat', description: 'dup', scoreBoost: 5 },
          { id: 'noisy:2', label: '@@lead', insertText: '@@lead', icon: 'user', scoreBoost: 5 },
          { id: 'noisy:3', label: 'role:lead', insertText: '@role:lead', icon: 'user', description: 'Role mention', scoreBoost: 5 },
          { id: 'note:alpha', label: '@note:alpha', insertText: '@note:alpha ', icon: 'file', category: 'Notes', description: 'Alpha Note', scoreBoost: 50 },
        ],
      };
      let resolveAsync;
      const asyncProv = {
        id: 'test.async.mentions',
        triggers: ['@'],
        query: () => new Promise((r) => { resolveAsync = r; }),
      };
      const h = T.mountHarness({
        mentions: [
          { id: 'lead', kind: 'agent', online: true },
          { id: '@lead', kind: 'agent', role: 'lead' },
          { id: 'agent:lead', kind: 'agent', online: false, status: 'offline' },
          { id: '@agent:lead', kind: 'agent', role: 'lead', online: true },
          { id: 'lead', kind: 'role', role: 'lead', online: true },
          { id: '@role:lead', kind: 'role', online: false },
          { id: 'planner1', role: 'planner', online: true },
        ],
        extraProviders: [swarmProv, noisySyncProv, asyncProv],
      });

      await T.typeInto(h.box, '@');
      const variants = T.snapPopup(h.box);

      resolveAsync([
        { id: 'async:lead', label: 'agent:lead', insertText: '@agent:lead', icon: 'user', scoreBoost: 99_999 },
        { id: 'async:role', label: '@role:lead', insertText: '@role:lead ', icon: 'user', scoreBoost: 99_999, description: 'Role · 1 online' },
        { id: 'async:helper', label: 'agent:helper', insertText: '@agent:helper', icon: 'cat', description: 'worker · Idle', scoreBoost: 20 },
      ]);
      await new Promise((r) => setTimeout(r, 40));
      await new Promise((r) => requestAnimationFrame(r));
      const afterAsync = T.snapPopup(h.box);
      pAc.abort();
      h.dispose();

      // Standalone workbench fallback (no plugin @ provider): merges best metadata & uses canonical icons.
      const hf = T.mountHarness({
        mentions: [
          { id: 'lead', kind: 'agent', online: false, status: 'offline' },
          { id: '@agent:lead', kind: 'agent', role: 'lead', online: true, status: 'working' },
          { id: 'agent:reviewer', kind: 'agent', online: true },
          { id: '@reviewer', kind: 'agent', role: 'reviewer', online: false, status: 'offline' },
          { id: 'lead', kind: 'role' },
          { id: '@role:LEAD', kind: 'role' },
        ],
      });
      await T.typeInto(hf.box, '@');
      const fallbackOnly = T.snapPopup(hf.box);
      hf.dispose();

      // Raw <imp-omnibox> with reverse provider order + label starting with '@' and no insertText.
      const dock = document.getElementById('dock');
      const raw = document.createElement('imp-omnibox');
      dock.appendChild(raw);
      raw.providers = [
        { id: 'p-low', triggers: ['@'], query: () => [{ id: 'agent:mira', label: 'mira', insertText: '@mira', description: 'stale', icon: 'bot', scoreBoost: 10 }] },
        { id: 'p-high', triggers: ['@'], query: () => [{ id: 'agent:mira', label: '@mira', description: 'lead · Working', icon: 'bot', scoreBoost: 3000 }] },
      ];
      await T.typeInto(raw, 'hi @mi');
      const rawReverse = T.snapPopup(raw);
      raw.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await new Promise((r) => requestAnimationFrame(r));
      const rawNoDoubleAt = raw.value;
      dock.replaceChildren();

      return { variants, afterAsync, fallbackOnly, rawReverse, rawNoDoubleAt };
    })()`)) as {
      variants: PopupSnapshot;
      afterAsync: PopupSnapshot;
      fallbackOnly: PopupSnapshot;
      rawReverse: PopupSnapshot;
      rawNoDoubleAt: string;
    };

    const leadRows = out.variants.rows.filter((r) => r.label === '@lead');
    const roleLeadRows = out.variants.rows.filter((r) => r.label === '@role:lead');
    assert.equal(leadRows.length, 1, `expected 1 @lead row, got ${JSON.stringify(out.variants.rows)}`);
    assert.equal(leadRows[0]?.icon, 'bot');
    assert.equal(leadRows[0]?.desc, 'lead · Working');
    assert.equal(roleLeadRows.length, 1, `expected 1 @role:lead row, got ${JSON.stringify(out.variants.rows)}`);
    assert.equal(roleLeadRows[0]?.icon, 'inbox');
    assert.equal(roleLeadRows[0]?.desc, 'Role · 1 online', 'duplicate Store nodes must not inflate role liveCount');
    assert.ok(!out.variants.rows.some((r) => r.label.includes('agent:') || r.label.startsWith('@@')), `unnormalized row leaked: ${JSON.stringify(out.variants.rows)}`);
    assert.equal(out.variants.rows.find((r) => r.label === '@alex')?.icon, 'user');
    assert.equal(out.variants.rows.find((r) => r.label === '@planner1')?.icon, 'bot');
    assert.equal(out.variants.rows.find((r) => r.label === '@note:alpha')?.icon, 'file');

    assert.equal(out.afterAsync.rows.filter((r) => r.label === '@lead').length, 1);
    assert.equal(out.afterAsync.rows.filter((r) => r.label === '@role:lead').length, 1);
    assert.equal(out.afterAsync.rows.find((r) => r.label === '@role:lead')?.icon, 'inbox');
    assert.equal(out.afterAsync.rows.find((r) => r.label === '@helper')?.icon, 'bot');

    assert.deepEqual(
      out.fallbackOnly.rows.map((r) => [r.label, r.icon, r.desc, r.group]),
      [
        ['@lead', 'bot', 'lead · working', 'Online'],
        ['@reviewer', 'bot', 'reviewer · offline', 'Offline'],
        ['@role:lead', 'inbox', 'Role · 1 online', 'Roles'],
      ],
    );

    assert.deepEqual(out.rawReverse.rows.map((r) => [r.label, r.desc]), [['@mira', 'lead · Working']]);
    assert.equal(out.rawNoDoubleAt, 'hi @mira ');
  });

  it('3. mountWorkbench drops stale bootstrap mentions once a plugin @ provider registers, while preserving explicit setMentionCandidates', async () => {
    const out = (await evalJs(cdp!, `(async () => {
      const T = window.__mentionTest;
      const stage = document.getElementById('stage');
      const host = document.createElement('div');
      stage.appendChild(host);
      const now = 7_000_000;
      const nodesSig = T.reactive.signal([
        T.makeAgentNode('agent:worker1', ['actor', 'agent', 'role:worker'], { role: 'worker', status: 'working', heartbeat_ms: now - 100 }, now - 100),
      ]);
      const pAc = new AbortController();
      const swarmProv = T.swarm.createSwarmMentionsProvider(T.makeSwarmState(nodesSig), {
        signal: pAc.signal,
        now: () => now,
      });
      const handle = T.wb.mountWorkbench(host, {
        connectEvents: false,
        loadPlugins: false,
        initialPages: [
          { id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', layout: 'split', widget: 'swarm.feed', detailWidget: 'swarm.thread', detailParam: 'thread', params: ['channel', 'thread', 'q'] },
        ],
        initialPlugins: [
          { plugin: 'swarm', composer: { commandId: 'swarm.message.send', targetPageId: 'chat', detailParam: 'thread', supportsAttachments: true } },
        ],
        url: T.wb.createMemoryUrlDriver(''),
        draftPersistence: { loadSync: () => ({}), save: () => {} },
        backend: {
          fetchBootstrap: async () => ({
            mentions: [
              { id: 'worker1', kind: 'agent', role: 'worker', online: true },
              { id: 'stale-ghost', kind: 'agent', role: 'worker', online: false },
              { id: 'role:worker', kind: 'role', role: 'worker', online: true },
            ],
            messages: [],
          }),
          fetchPluginManifest: async () => ({ enabled: [], disabled: [] }),
          settings: {
            getSettings: async () => ({ file: '', pendingRestartKeys: [], allowRestart: false, sections: [], unmodeledSections: [] }),
            patchSettings: async () => ({ ok: true, snapshot: { file: '', pendingRestartKeys: [], allowRestart: false, sections: [], unmodeledSections: [] }, changed: [] }),
            getRawConfig: async () => ({ text: '', path: '', sha256: '' }),
            putRawConfig: async () => ({ ok: true, snapshot: { file: '', pendingRestartKeys: [], allowRestart: false, sections: [], unmodeledSections: [] }, changed: [] }),
            restart: async () => ({ ok: true }),
          },
        },
      });
      await new Promise((r) => setTimeout(r, 60));
      const box = host.querySelector('imp-omnibox');
      await T.typeInto(box, '@');
      const beforePlugin = T.snapPopup(box).rows.map((r) => r.label);

      // Once swarm registers its live '@' provider, passive stale bootstrap 'stale-ghost' must disappear.
      handle.registerPlugin({ plugin: 'swarm', omniboxProviders: [swarmProv] });
      await T.typeInto(box, '@');
      const afterPlugin = T.snapPopup(box).rows.map((r) => r.label);

      // Explicit setMentionCandidates (workbench_cdp Oracle #9 contract) still surfaces planner1 without duplicating worker1.
      handle.setMentionCandidates([
        { id: 'worker1', role: 'worker', online: true },
        { id: 'planner1', role: 'planner', online: true },
      ]);
      await T.typeInto(box, '@');
      const afterExplicit = T.snapPopup(box).rows.map((r) => r.label);

      await T.typeInto(box, '@worker1 hello @plan');
      box.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
      await new Promise((r) => requestAnimationFrame(r));
      const tabSecond = box.value;

      pAc.abort();
      handle.dispose?.();
      host.remove();
      return { beforePlugin, afterPlugin, afterExplicit, tabSecond };
    })()`)) as {
      beforePlugin: string[];
      afterPlugin: string[];
      afterExplicit: string[];
      tabSecond: string;
    };

    assert.deepEqual(out.beforePlugin, ['@worker1', '@stale-ghost', '@role:worker']);
    assert.deepEqual(out.afterPlugin, ['@worker1', '@role:worker']);
    assert.deepEqual(out.afterExplicit, ['@worker1', '@planner1', '@role:worker']);
    assert.equal(out.tabSecond, '@worker1 hello @planner1 ');
  });

  it('4. renders clean empty states with 0 ghost rows and 0 errors when swarm is disabled or 0 agents exist', async () => {
    const out = (await evalJs(cdp!, `(async () => {
      const T = window.__mentionTest;
      // swarm disabled + 0 agents -> '@' filter chip hidden (workbench_cdp Oracle #6d) & 0 rows on '@'.
      const hd = T.mountHarness({ mentions: [], disabledPlugins: ['swarm'] });
      const chip = hd.box.querySelector('[data-part="filters"] [data-trig="@"]');
      const disabledChipHidden = Boolean(chip?.hidden);
      await T.typeInto(hd.box, '@');
      const disabledAt = T.snapPopup(hd.box);
      hd.dispose();

      // swarm enabled + 0 agents -> open popup with clean empty state, 0 rows.
      const pAc = new AbortController();
      const emptySwarm = T.swarm.createSwarmMentionsProvider(T.makeSwarmState(T.reactive.signal([])), { signal: pAc.signal });
      const he = T.mountHarness({ mentions: [], extraProviders: [emptySwarm] });
      await T.typeInto(he.box, '@');
      const enabledZeroAt = T.snapPopup(he.box);
      pAc.abort();
      he.dispose();

      // standalone fallback + 0 agents -> open popup with clean empty state, 0 rows.
      const hf = T.mountHarness({ mentions: [] });
      await T.typeInto(hf.box, '@');
      const fallbackZeroAt = T.snapPopup(hf.box);
      hf.dispose();

      return { disabledChipHidden, disabledAt, enabledZeroAt, fallbackZeroAt };
    })()`)) as {
      disabledChipHidden: boolean;
      disabledAt: PopupSnapshot;
      enabledZeroAt: PopupSnapshot;
      fallbackZeroAt: PopupSnapshot;
    };

    assert.equal(out.disabledChipHidden, true);
    assert.equal(out.disabledAt.open, false);
    assert.equal(out.disabledAt.rows.length, 0);

    assert.equal(out.enabledZeroAt.open, true);
    assert.equal(out.enabledZeroAt.rows.length, 0);
    assert.equal(out.enabledZeroAt.emptyVisible, true);

    assert.equal(out.fallbackZeroAt.open, true);
    assert.equal(out.fallbackZeroAt.rows.length, 0);
    assert.equal(out.fallbackZeroAt.emptyVisible, true);

    assert.deepEqual(pageErrors, [], `pageErrors: ${pageErrors.join(' | ')}`);
    assert.deepEqual(consoleErrors, [], `consoleErrors: ${consoleErrors.join(' | ')}`);
    assert.deepEqual(badHttp, [], `badHttp: ${badHttp.join(' | ')}`);
  });
});
