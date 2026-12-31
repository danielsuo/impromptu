// Real headless Chrome CDP E2E resilience suite for Offline M3.1-M3.3 (specs/offline.md).
// Covers:
// 1. Quiet topbar sync chip (0px #pane-topbar overflow at 375x812, 443x862, 1440x900, MAX_TOP_STATUS_SLOTS,
//    keyboard/ARIA), Sync & Queue popover + Swarm inline Queued edit/cancel (restore-to-draft + cascade)
//    and Needs review conflict-resolution round-trip (Keep mine, Take server, Edit & retry, Check status, Discard).
// 2. Offline-disabled safety gating across Workbench, Settings (incl. uncached re-hydrate on live),
//    Swarm (channels/agents/detail/lifecycle), Models (incl. non-blanking offline quota cache + authRequired),
//    and Speech2Text (mic + speech2text.toggle E_OFFLINE_ONE_WAY), plus re-enable on live.
// 3. Settings `Offline & Storage` (quota/breakdown, persist(), iOS warm status, Clear offline cache sparing
//    drafts/outbox/pinned blobs, confirmed queue/draft reset, unsent-work confirmed Sign out).
// 4. Real /sw.js offline cold reload, mid-flight drop probeOp recovery across reload, two-tab Web Locks
//    single-leader drain, QuotaExceededError degradation, and 401 AUTH_EXPIRED (preserving IDB + principal
//    isolation) vs online/offline Sign out (purgeInstance + PURGE_AUTH sparing sibling instance).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { type IncomingMessage, createServer } from 'node:http';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from './craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const CAP_DIR = process.env['IMP_M3_CAPTURE_DIR'] ?? '';
const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

function resolveAsset(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean.startsWith('/dist/')) return resolve(REPO_ROOT, 'clients/web/dist', clean.slice(6));
  if (clean.startsWith('/core/host/')) return resolve(REPO_ROOT, 'clients/web/core/host/dist', `${clean.slice(11).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/transports/')) return resolve(REPO_ROOT, 'clients/web/core/transports/dist', `${clean.slice(17).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/webmcp/')) return resolve(REPO_ROOT, 'clients/web/core/webmcp/dist', `${clean.slice(13).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'clients/web/core/dist', `${clean.slice(6).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice(12);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/components', rest) : resolve(REPO_ROOT, 'clients/web/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/theme', rest) : resolve(REPO_ROOT, 'clients/web/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice(11);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/workbench/ui', rest) : resolve(REPO_ROOT, 'packages/workbench/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/swarm/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/swarm/ui/dist', rest) : resolve(REPO_ROOT, 'packages/swarm/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/models/')) {
    const rest = clean.slice(8);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/models/ui', rest) : resolve(REPO_ROOT, 'packages/models/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/speech2text/')) {
    const rest = clean.slice(13);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/speech2text/ui', rest) : resolve(REPO_ROOT, 'packages/speech2text/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

async function readJson(req: IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
  const raw = Buffer.concat(chunks).toString('utf8');
  return raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
}

const makeHtml = (isShell: boolean) => `<!doctype html><html lang="en" data-theme="default"><head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta name="imp-instance-id" content="inst_m3a" />
<meta name="imp-ui-build-id" content="m3v1" />
<meta name="imp-shell-kind" content="${isShell ? 'cached-shell' : 'ssr'}" />
<link rel="icon" href="data:," />
<link rel="stylesheet" href="/dist/theme.css" />
<link rel="stylesheet" href="/dist/boot.css" />
<link rel="stylesheet" href="/components/icon.css" />
<link rel="stylesheet" href="/components/popover.css" />
<link rel="stylesheet" href="/components/dialog.css" />
<link rel="stylesheet" href="/components/confirm_gate.css" />
<link rel="stylesheet" href="/components/button.css" />
<link rel="stylesheet" href="/components/badge.css" />
<link rel="stylesheet" href="/components/callout.css" />
<link rel="stylesheet" href="/components/input.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/scroll.css" />
<link rel="stylesheet" href="/components/state_card.css" />
<link rel="stylesheet" href="/components/tooltip.css" />
<link rel="stylesheet" href="/components/toast.css" />
<link rel="stylesheet" href="/workbench/shell.css" />
<link rel="stylesheet" href="/workbench/topbar.css" />
<link rel="stylesheet" href="/workbench/bottombar.css" />
<link rel="stylesheet" href="/workbench/omnibox.css" />
<link rel="stylesheet" href="/workbench/settings.css" />
<link rel="stylesheet" href="/workbench/feedback.css" />
<link rel="stylesheet" href="/swarm/feed.css" />
<link rel="stylesheet" href="/models/quota.css" />
<script type="importmap">{"imports":{"@imp/core/":"/core/","@imp/components/":"/components/","@imp/theme":"/theme/index.js","@imp/theme/":"/theme/"}}</script>
</head><body><div id="app"></div><script type="module">
import * as idbMod from '/core/idb.js';
import * as stateMod from '/core/state.js';
import * as swMod from '/core/sw.js';
import * as memMod from '/core/transports/memory.js';
import * as reactive from '/core/reactive.js';
import * as clientMod from '/core/host/client.js';
import * as dispatchMod from '/core/dispatch.js';
import * as doorsMod from '/core/doors.js';
import * as widgetsMod from '/core/widgets.js';
import * as wb from '/workbench/index.js';
import * as wbSettings from '/workbench/settings.js';
import * as swarmOutbox from '/swarm/outbox.js';
import * as swarmCh from '/swarm/channel_crud.js';
import * as swarmAgentCrud from '/swarm/agent_crud.js';
import * as swarmAgentDetail from '/swarm/agent_detail.js';
import * as swarmAgentLife from '/swarm/agent_lifecycle.js';
import * as swarmMsg from '/swarm/message_body.js';
import * as models from '/models/index.js';
import * as modelsQuota from '/models/quota.js';
import * as modelsPill from '/models/quota_pill.js';
import * as modelsDrawer from '/models/quota_drawer.js';
import * as s2t from '/speech2text/index.js';
window.__m3 = {
  idbMod, stateMod, swMod, memMod, reactive, clientMod, dispatchMod, doorsMod, widgetsMod,
  wb, wbSettings, swarmOutbox, swarmCh, swarmAgentCrud, swarmAgentDetail, swarmAgentLife, swarmMsg,
  models, modelsQuota, modelsPill, modelsDrawer, s2t,
};
</script></body></html>`;

interface CdpTab {
  ws: WebSocket;
  send<T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T>;
  evalJs<T>(expression: string): Promise<T>;
  waitReady(): Promise<void>;
  close(): void;
}

async function openTab(wsUrl: string, errors: string[]): Promise<CdpTab> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(String(e))), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number; result?: unknown; error?: { message: string }; method?: string; params?: Record<string, unknown>;
    };
    if (msg.id !== undefined) {
      const p = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) p?.rej(new Error(msg.error.message));
      else p?.res(msg.result);
    } else if (msg.method === 'Runtime.exceptionThrown') {
      errors.push(`page: ${JSON.stringify(msg.params?.['exceptionDetails'])}`);
    } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
      errors.push(`console: ${JSON.stringify(msg.params?.['args'])}`);
    }
  });
  const send = <T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T> =>
    new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res: res as (v: unknown) => void, rej });
      ws.send(JSON.stringify({ id, method, params }));
    });
  const evalJs = async <T>(expression: string): Promise<T> => {
    const r = await send<{ result: { value?: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } }>(
      'Runtime.evaluate',
      { expression, returnByValue: true, awaitPromise: true },
    );
    if (r.exceptionDetails) {
      throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval error');
    }
    return r.result.value as T;
  };
  const waitReady = async (): Promise<void> => {
    for (let i = 0; i < 120; i++) {
      const ok = await evalJs<boolean>('Boolean(window.__m3)').catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.fail(`timed out waiting for window.__m3 (errors: ${errors.join('; ')})`);
  };
  await send('Page.enable');
  await send('Runtime.enable');
  await send('Network.enable');
  return { ws, send, evalJs, waitReady, close: () => ws.close() };
}

describe('Offline M3.1–M3.3 real headless Chrome CDP resilience suite', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let debugPort = 0;
  let tab: CdpTab | null = null;
  let userDataDir = '';
  let origin = '';
  const errors: string[] = [];
  const servedAssets = new Set<string>();
  let leaderInflight = 0;
  let leaderMaxInflight = 0;
  let leaderSeq = 1;
  const leaderCommits: Array<{ cid: string; tab: string }> = [];
  const logoutHits: string[] = [];
  let offlineBlockServer = false;
  const offlineServerHits: string[] = [];
  const swSrc = readFileSync(resolve(REPO_ROOT, 'clients/web/core/dist/sw.js'), 'utf8')
    .replaceAll('__IMP_UI_VERSION__', 'm3v1')
    .replaceAll('__IMP_ASSET_MANIFEST_HASH__', '0123456789abcdef')
    .replaceAll('__IMP_INSTANCE_ID__', 'inst_m3a')
    .replaceAll('__IMP_BASE_PATH__', '');

  const capture = async (name: string): Promise<void> => {
    if (!CAP_DIR || !tab) return;
    const shot = await tab.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(CAP_DIR, name), Buffer.from(shot.data, 'base64'));
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    server = createServer(async (req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const path = u.pathname;
      const method = (req.method ?? 'GET').toUpperCase();
      if (offlineBlockServer && path !== '/api/auth/logout') {
        offlineServerHits.push(`${method} ${path}`);
        res.destroy();
        return;
      }
      const json = (code: number, body: unknown) => {
        res.writeHead(code, { 'content-type': MIME['.json'], 'cache-control': 'no-store' });
        res.end(JSON.stringify(body));
      };
      if (path === '/') {
        res.writeHead(200, { 'content-type': MIME['.html'], 'cache-control': 'no-store' });
        res.end(makeHtml(false));
        return;
      }
      if (path === '/shell.html') {
        res.writeHead(200, { 'content-type': MIME['.html'], 'cache-control': 'public, max-age=0, must-revalidate', 'etag': '"m3v1"' });
        res.end(makeHtml(true));
        return;
      }
      if (path === '/sw.js') {
        res.writeHead(200, { 'content-type': MIME['.js'], 'cache-control': 'no-store', 'service-worker-allowed': '/' });
        res.end(swSrc);
        return;
      }
      if (path === '/api/served-assets') {
        return json(200, { assets: [...servedAssets].sort() });
      }
      if (path === '/api/leader-commit' && method === 'POST') {
        const body = await readJson(req);
        leaderInflight++;
        leaderMaxInflight = Math.max(leaderMaxInflight, leaderInflight);
        leaderCommits.push({ cid: String(body['clientOpId']), tab: String(body['tab']) });
        await new Promise((r) => setTimeout(r, 80));
        leaderInflight--;
        leaderSeq++;
        return json(200, { ok: true, seq: leaderSeq });
      }
      if (path === '/api/auth/logout' && method === 'POST') {
        logoutHits.push(u.searchParams.get('mode') ?? 'default');
        return json(200, { ok: true });
      }
      if (path === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      const fsPath = resolveAsset(path);
      if (!fsPath || !existsSync(fsPath)) {
        res.writeHead(404);
        res.end(`not found: ${path}`);
        return;
      }
      servedAssets.add(path);
      res.writeHead(200, {
        'content-type': MIME[extname(fsPath)] ?? 'application/octet-stream',
        'cache-control': 'public, max-age=3600',
      });
      res.end(readFileSync(fsPath));
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-offline-m3-cdp-'));
    chrome = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank'],
      { stdio: ['ignore', 'pipe', 'pipe'] },
    );
    debugPort = await new Promise<number>((res, rej) => {
      const t = setTimeout(() => rej(new Error('Chrome DevTools timeout')), 15_000);
      let buf = '';
      chrome!.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = buf.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
        if (m) { clearTimeout(t); res(Number(m[1])); }
      });
    });
    const pages = (await (await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    tab = await openTab((pages.find((p) => p.type === 'page') ?? pages[0])!.webSocketDebuggerUrl, errors);
    await tab.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await tab.send('Page.navigate', { url: origin });
    await tab.waitReady();
  });

  after(async () => {
    tab?.close();
    server?.close();
    await stopChromeAndCleanProfile(chrome, userDataDir);
  });

  it('M3.1: sync chip (0px overflow at 375/443/1440, ARIA/keyboard), queue popover & Swarm inline conflict round-trip', async () => {
    const t = tab!;
    const setup = await t.evalJs<Record<string, unknown>>(`(async () => {
      const { stateMod, reactive, dispatchMod, doorsMod, wb, swarmOutbox } = window.__m3;
      const app = document.getElementById('app');
      app.replaceChildren();
      const pane = document.createElement('header');
      pane.id = 'pane-topbar';
      pane.style.inlineSize = '100%';
      app.appendChild(pane);

      const ac = new AbortController();
      let seq = 1;
      let emit = null;
      let clockOffset = 0;
      const now = () => Date.now() + clockOffset;
      let unkProbeStatus = 'unknown';
      const actionLog = [];
      const probes = [];
      const restored = [];
      const transport = {
        connect(_c, onEv) {
          emit = onEv;
          onEv({ kind: 'hello', storeId: 'default', storeUid: 'u1', schemaVersion: 1, headSeq: seq, lastTxSeq: seq });
          return () => { emit = null; };
        },
        async read() { return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: seq }; },
        async commit(req) {
          if (req.clientOpId === 'op-unk') return { ok: false, kind: 'unknown', code: 'E_OP_UNKNOWN', message: 'prior boot', sent: true };
          if (req.clientOpId === 'op-fail') return { ok: false, kind: 'validation', message: 'bad payload', sent: true };
          if (req.clientOpId === 'sw-conf') {
            return {
              ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: 'CAS conflict', serverVersion: 2,
              serverNode: { id: 'msg-sw-conf', tags: ['message'], owner: 'human:a', body: { body: 'server msg' }, version: 2, updated_at: now() },
            };
          }
          seq++;
          emit?.({ kind: 'delta', storeId: 'default', txSeq: seq, lastSeq: seq, ops: [], echoedOpIds: [req.clientOpId] });
          return { ok: true, headSeq: seq, clientOpId: req.clientOpId };
        },
        async probeOp(_sid, cid) {
          probes.push(cid);
          if (cid === 'op-unk' && unkProbeStatus !== 'committed') return { status: 'unknown' };
          return { status: 'committed', headSeq: seq, seq };
        },
      };
      const state = stateMod.createState({ storeId: 'default', instanceId: 'inst_ui', principalHash: 'a'.repeat(32), transport, now, channelFactory: null });
      state.registerActionExecutor('channel.update', async (entry) => {
        actionLog.push({ cid: entry.clientOpId, payload: entry.action.payload });
        if (entry.action.payload.expected_version !== 4) {
          return {
            ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: 'CAS conflict', serverVersion: 4,
            serverNode: { id: 'channel:' + entry.action.payload.id, tags: ['channel'], owner: 'human:a', body: { id: entry.action.payload.id, description: 'server topic' }, version: 4, updated_at: now() },
          };
        }
        seq++;
        emit?.({ kind: 'delta', storeId: 'default', txSeq: seq, lastSeq: seq, ops: [], echoedOpIds: [entry.clientOpId] });
        return { ok: true, headSeq: seq, clientOpId: entry.clientOpId };
      });
      state.setActionsSettled(true);
      await state.ready;

      const disp = dispatchMod.createDispatcher({ confirmSeal: doorsMod.createConfirmSeal({ present: async () => ({ confirmed: true }) }) });
      const slots = reactive.signal([
        { id: 'quota', plugin: 'models', region: 'top-status', order: 1, icon: 'check-circle', ariaLabel: 'Quota', action: { kind: 'view', viewId: 'quota' } },
        { id: 'agents', plugin: 'swarm', region: 'top-status', order: 2, icon: 'check-square', ariaLabel: 'Agents', action: { kind: 'view', viewId: 'agents' } },
        { id: 'extra.third', plugin: 'extra', region: 'top-status', order: 3, icon: 'plus', ariaLabel: 'Extra', action: { kind: 'view', viewId: 'chat' } },
      ]);
      const viewActions = reactive.signal([
        { id: 'search', icon: 'search', ariaLabel: 'Search', onActivate: () => {} },
      ]);
      wb.mountWorkbenchTopbar(pane, {
        view: reactive.signal('chat'),
        slots,
        viewActions,
        navigateView: () => {},
        dispatcher: disp,
        signal: ac.signal,
        sync: {
          state,
          now,
          canRestoreDraft: (e) => e.ops.some((o) => o.PutNode?.body?.body !== undefined),
          onRestoreDraft: (e) => { restored.push(e.ops[0].PutNode.body.body); return true; },
        },
        feedback: { enabled: reactive.signal(true), open: reactive.signal(false) },
      });

      const healthyChip = pane.querySelector('[data-part="sync-chip"]');
      const slotCount = pane.querySelectorAll('[data-part="top-status"] [data-slot-id]').length;

      // Silent reconnecting stays suppressed during the 2,000 ms reconnectMaskMs window.
      emit({ kind: 'status', state: 'reconnecting', silent: true });
      const maskedChip = pane.querySelector('[data-part="sync-chip"]');
      emit({ kind: 'status', state: 'live' });

      // Go offline 12m after last sync and queue parent + child + quiet read marker + edit target.
      clockOffset += 12 * 60_000;
      emit({ kind: 'status', state: 'offline' });
      await state.enqueue({ clientOpId: 'q-parent', door: 'two-way', ops: [{ PutNode: { id: 'msg-q-parent', tags: ['message'], body: { body: 'hello parent' } } }], label: 'Message: hello parent' });
      await state.enqueue({ clientOpId: 'q-child', door: 'two-way', dependsOn: ['q-parent'], ops: [{ PutNode: { id: 'msg-q-child', tags: ['message'], body: { body: 'reply child' } } }], label: 'Message: reply child' });
      await state.enqueue({ clientOpId: 'q-quiet', door: 'two-way', quiet: true, ops: [{ TablePut: { table: 'ui_read_markers', pk: 'main', values: { last_read_seq: 1 }, silent: true } }] });
      await new Promise((r) => setTimeout(r, 20));

      const chip = pane.querySelector('[data-part="sync-chip"]');
      window.__m3t1 = { state, emit: (e) => emit(e), setUnkProbe: (s) => { unkProbeStatus = s; }, ac, actionLog, probes, restored, pane, swarmOutbox, reactive, wb, disp };
      return {
        healthyHidden: healthyChip === null,
        maskedHidden: maskedChip === null,
        slotCount,
        chipInsideTopStatus: Boolean(chip?.closest('[data-part="top-status"]')),
        chipTitle: chip?.title ?? '',
        chipAria: chip?.getAttribute('aria-label') ?? '',
        chipHasPopup: chip?.getAttribute('aria-haspopup') ?? '',
        chipExpanded: chip?.getAttribute('aria-expanded') ?? '',
      };
    })()`);

    assert.equal(setup['healthyHidden'], true);
    assert.equal(setup['maskedHidden'], true, 'sync chip suppressed during reconnectMaskMs');
    assert.equal(setup['slotCount'], 2, 'MAX_TOP_STATUS_SLOTS = 2 preserved');
    assert.equal(setup['chipInsideTopStatus'], false);
    assert.match(String(setup['chipTitle']), /^Offline · updated .+ · 2 queued$/);
    assert.equal(setup['chipHasPopup'], 'dialog');
    assert.equal(setup['chipExpanded'], 'false');

    for (const [width, height, mobile] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
      await t.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
      const ov = await t.evalJs<{ paneOver: number; docOver: number; chipW: number; fullVis: boolean; compactVis: boolean }>(`(() => {
        const p = document.getElementById('pane-topbar');
        const c = p.querySelector('[data-part="sync-chip"]');
        const f = c.querySelector('.imp-wb-sync-label-full');
        const k = c.querySelector('.imp-wb-sync-label-compact');
        return {
          paneOver: p.scrollWidth - p.clientWidth,
          docOver: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          chipW: c.getBoundingClientRect().width,
          fullVis: getComputedStyle(f).display !== 'none',
          compactVis: getComputedStyle(k).display !== 'none',
        };
      })()`);
      assert.ok(ov.paneOver <= 0, `#pane-topbar overflow ${ov.paneOver}px at ${width}x${height}`);
      assert.ok(ov.docOver <= 0, `doc overflow ${ov.docOver}px at ${width}x${height}`);
      assert.ok(ov.chipW > 0, `sync chip visible at ${width}x${height}`);
      assert.equal(ov.fullVis, width >= 768);
      assert.equal(ov.compactVis, width < 768);
    }

    const roundTrip = await t.evalJs<Record<string, unknown>>(`(async () => {
      const { state, emit, ac, actionLog, probes, restored, pane, swarmOutbox } = window.__m3t1;
      const wait = (ms = 20) => new Promise((r) => setTimeout(r, ms));
      const waitFor = async (fn, label, ms = 5000) => {
        const dl = Date.now() + ms;
        while (Date.now() < dl) {
          const v = fn();
          if (v) return v;
          await wait(15);
        }
        throw new Error('timed out waiting for ' + label);
      };
      const chip = pane.querySelector('[data-part="sync-chip"]');

      // Keyboard ArrowDown opens popover; Escape closes it.
      chip.focus();
      chip.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      const pop = await waitFor(() => {
        const p = document.getElementById('imp-wb-sync-queue');
        return chip.getAttribute('aria-expanded') === 'true' && p?.querySelectorAll('[data-part="sync-queue-item"]').length === 2 ? p : null;
      }, 'sync queue popover open');
      const openedAria = {
        expanded: chip.getAttribute('aria-expanded'),
        controls: chip.getAttribute('aria-controls'),
        role: pop?.getAttribute('role'),
        items: pop?.querySelectorAll('[data-part="sync-queue-item"]').length ?? 0,
      };
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await waitFor(() => chip.getAttribute('aria-expanded') === 'false', 'sync queue popover closed');
      const closedExpanded = chip.getAttribute('aria-expanded');

      // Re-open, edit q-parent in place, then Restore to draft with cascade confirm.
      chip.click();
      const parentCard = () => pop.querySelector('[data-op-id="q-parent"]');
      (await waitFor(() => parentCard()?.querySelector('[data-action="sync-edit"]'), 'sync-edit button')).click();
      const ta = await waitFor(() => parentCard()?.querySelector('[data-part="sync-edit-input"]'), 'sync-edit-input');
      ta.value = 'edited parent';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      parentCard().querySelector('[data-action="sync-edit-save"]').click();
      const restoreBtn = await waitFor(
        () => state.outbox.peek().find((e) => e.clientOpId === 'q-parent')?.ops[0]?.PutNode?.body?.body === 'edited parent'
          ? parentCard()?.querySelector('[data-action="sync-restore-draft"]')
          : null,
        'sync-edit-save settled and sync-restore-draft visible',
      );
      const editedBody = state.outbox.peek().find((e) => e.clientOpId === 'q-parent')?.ops[0]?.PutNode?.body?.body;

      restoreBtn.click();
      const confirmCascade = await waitFor(() => parentCard()?.querySelector('[data-action="sync-confirm-cascade"]'), 'sync-confirm-cascade');
      const cascadeText = parentCard().querySelector('[data-part="sync-cascade-confirm"]')?.textContent ?? '';
      confirmCascade.click();
      await waitFor(() => !state.outbox.peek().some((e) => e.clientOpId === 'q-parent' || e.clientOpId === 'q-child'), 'cascade restore settled');
      const afterCascade = state.outbox.peek().map((e) => e.clientOpId);

      // Go live, drain quiet op, and create Keep-mine, Edit&retry, Take-server(+dep), unknown, and failed items.
      emit({ kind: 'status', state: 'live' });
      await waitFor(() => !state.outbox.peek().some((e) => e.clientOpId === 'q-quiet' && e.status !== 'acked'), 'quiet op drained');
      await state.mutate({ clientOpId: 'c-keep', door: 'two-way', ops: [], action: { kind: 'channel.update', payload: { id: 'a', description: 'keep me', expected_version: 1 } } });
      await state.mutate({ clientOpId: 'c-edit', door: 'two-way', ops: [], action: { kind: 'channel.update', payload: { id: 'b', description: 'old b', expected_version: 1 } } });
      await state.mutate({ clientOpId: 'c-take', door: 'two-way', ops: [], action: { kind: 'channel.update', payload: { id: 'c', description: 'drop c', expected_version: 1 } } });
      await state.enqueue({ clientOpId: 'c-take-dep', door: 'two-way', dependsOn: ['c-take'], ops: [{ PutNode: { id: 'msg-dep', tags: ['message'], body: { body: 'dep' } } }] });
      await state.mutate({ clientOpId: 'op-unk', door: 'two-way', ops: [{ PutNode: { id: 'msg-unk', tags: ['message'], body: { body: 'unk' } } }] });
      await state.mutate({ clientOpId: 'op-fail', door: 'two-way', ops: [{ PutNode: { id: 'msg-fail', tags: ['message'], body: { body: 'fail' } } }] });
      await waitFor(
        () => pane.querySelector('[data-part="sync-chip"] .imp-wb-sync-label-full')?.textContent === '5 need review'
          && Boolean(pop.querySelector('[data-op-id="c-keep"] [data-part="sync-conflict-diff"]')),
        '5 need review chip and conflict diff',
      );

      const reviewChip = pane.querySelector('[data-part="sync-chip"]')?.querySelector('.imp-wb-sync-label-full')?.textContent ?? '';
      const diffText = pop.querySelector('[data-op-id="c-keep"] [data-part="sync-conflict-diff"]')?.textContent ?? '';
      return { openedAria, closedExpanded, editedBody, cascadeText, afterCascade, restored: [...restored], reviewChip, diffText };
    })()`);

    assert.deepEqual(roundTrip['openedAria'], { expanded: 'true', controls: 'imp-wb-sync-queue', role: 'dialog', items: 2 });
    assert.equal(roundTrip['closedExpanded'], 'false');
    assert.equal(roundTrip['editedBody'], 'edited parent');
    assert.match(String(roundTrip['cascadeText']), /1 dependent item/);
    assert.deepEqual(roundTrip['afterCascade'], ['q-quiet']);
    assert.deepEqual(roundTrip['restored'], ['edited parent']);
    assert.equal(roundTrip['reviewChip'], '5 need review');
    assert.match(String(roundTrip['diffText']), /keep me/);
    assert.match(String(roundTrip['diffText']), /server topic/);

    for (const [width, height, mobile] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
      await t.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
      await new Promise((r) => setTimeout(r, 40));
      const popOver = await t.evalJs<{
        paneOver: number; docOver: number; chipW: number; chipH: number;
        fullVis: boolean; compactVis: boolean; badgeVis: boolean; badgeText: string;
        badgeInBounds: boolean; iconName: string; aria: string; titleOverlap: boolean;
      }>(`(() => {
        const p = document.getElementById('pane-topbar');
        const c = p.querySelector('[data-part="sync-chip"]');
        const f = c.querySelector('.imp-wb-sync-label-full');
        const k = c.querySelector('.imp-wb-sync-label-compact');
        const b = c.querySelector('.imp-wb-sync-badge');
        const tr = p.querySelector('[data-part="context-title"]').getBoundingClientRect();
        const cr = c.getBoundingClientRect();
        const br = b.getBoundingClientRect();
        const badgeVis = getComputedStyle(b).display !== 'none';
        return {
          paneOver: p.scrollWidth - p.clientWidth,
          docOver: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          chipW: cr.width,
          chipH: cr.height,
          fullVis: getComputedStyle(f).display !== 'none',
          compactVis: getComputedStyle(k).display !== 'none',
          badgeVis,
          badgeText: b.textContent ?? '',
          badgeInBounds: !badgeVis || (br.left >= cr.left - 0.5 && br.right <= cr.right + 0.5 && br.top >= cr.top - 0.5 && br.bottom <= cr.bottom + 0.5),
          iconName: c.querySelector('imp-icon')?.getAttribute('name') ?? '',
          aria: c.getAttribute('aria-label') ?? '',
          titleOverlap: cr.left < tr.right - 0.5,
        };
      })()`);
      assert.ok(popOver.paneOver <= 0, `review #pane-topbar overflow ${popOver.paneOver}px at ${width}x${height}`);
      assert.ok(popOver.docOver <= 0, `review doc overflow ${popOver.docOver}px at ${width}x${height}`);
      assert.equal(popOver.iconName, 'alert-triangle');
      assert.match(popOver.aria, /^5 need review.*Open Sync & Queue$/);
      assert.equal(popOver.fullVis, width >= 768, `review full label visibility at ${width}`);
      assert.equal(popOver.compactVis, false, `review compact label hidden at ${width}`);
      assert.equal(popOver.badgeVis, width < 768, `review badge visibility at ${width}`);
      assert.equal(popOver.badgeText, '5');
      assert.equal(popOver.badgeInBounds, true, `review badge stays within chip at ${width}`);
      assert.equal(popOver.titleOverlap, false, `review chip must not overlap breadcrumb at ${width}`);
      if (width < 768) {
        assert.ok(popOver.chipW >= 44 && popOver.chipW <= 44.5 && popOver.chipH >= 44, `review mobile icon button ${popOver.chipW}x${popOver.chipH} at ${width}`);
      }
      await capture(`m3_sync_queue_${width}x${height}.png`);
    }

    // Long channel breadcrumb + 99+ review badge at 375/443, and hideReview with open popover -> close -> restore.
    for (const [width, height] of [[443, 862], [375, 812]] as const) {
      await t.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: true });
      const longCheck = await t.evalJs<{
        paneOver: number; titleOverlap: boolean; chipW: number; badgeText: string; badgeInBounds: boolean;
        openKind: string; openFull: string; closedHidden: boolean; restoredSame: boolean; restoredBeforeActions: boolean;
      }>(`(async () => {
        const { reactive, wb, disp } = window.__m3t1;
        const host = document.createElement('div');
        host.style.inlineSize = '100%';
        document.body.appendChild(host);
        const subAc = new AbortController();
        const syncSig = reactive.signal({
          phase: 'live', lastSeq: 1, pendingCount: 0, visiblePendingCount: 0,
          conflictCount: 120, unknownCount: 0, failedCount: 0, authRequired: false,
          uiUpdateAvailable: false, lastSyncedAt: null, storageDegraded: false,
        });
        const hideSig = reactive.signal(false);
        wb.mountWorkbenchTopbar(host, {
          view: reactive.signal('chat'),
          breadcrumbs: reactive.signal([
            { label: 'Chat', action: { onActivate: () => {}, hasPopup: 'dialog', expanded: false } },
            { label: 'imp::very-long-channel-name-for-mobile-layout', badge: 12, mentionBadge: 3 },
          ]),
          slots: reactive.signal([]),
          viewActions: reactive.signal([{ id: 'search', icon: 'search', ariaLabel: 'Search', onActivate: () => {} }]),
          navigateView: () => {},
          dispatcher: disp,
          signal: subAc.signal,
          sync: {
            state: { sync: syncSig, outbox: reactive.signal([]), retryNow: () => {} },
            hideReview: hideSig,
          },
          feedback: { enabled: reactive.signal(true), open: reactive.signal(false) },
        });
        await new Promise((r) => setTimeout(r, 15));
        const bar = host.querySelector('.imp-wb-topbar');
        const c = host.querySelector('[data-part="sync-chip"]');
        const b = c.querySelector('.imp-wb-sync-badge');
        const tr = host.querySelector('[data-part="context-title"]').getBoundingClientRect();
        const cr = c.getBoundingClientRect();
        const br = b.getBoundingClientRect();
        const paneOver = bar.scrollWidth - bar.clientWidth;
        const titleOverlap = cr.left < tr.right - 0.5;
        const badgeInBounds = br.left >= cr.left - 0.5 && br.right <= cr.right + 0.5 && br.top >= cr.top - 0.5 && br.bottom <= cr.bottom + 0.5;
        const badgeText = b.textContent ?? '';
        // Open popover, then toggle hideReview=true: stays anchored with raw review state until closed.
        c.click();
        await new Promise((r) => setTimeout(r, 15));
        hideSig.value = true;
        await new Promise((r) => setTimeout(r, 15));
        const openKind = c.dataset.kind ?? '';
        const openFull = c.querySelector('.imp-wb-sync-label-full')?.textContent ?? '';
        c.click();
        await new Promise((r) => setTimeout(r, 15));
        const closedHidden = host.querySelector('[data-part="sync-chip"]') === null;
        hideSig.value = false;
        await new Promise((r) => setTimeout(r, 15));
        const c2 = host.querySelector('[data-part="sync-chip"]');
        const restoredSame = c2 === c;
        const restoredBeforeActions = c2?.nextElementSibling?.classList.contains('imp-wb-topbar-actions') ?? false;
        subAc.abort();
        host.remove();
        return { paneOver, titleOverlap, chipW: cr.width, badgeText, badgeInBounds, openKind, openFull, closedHidden, restoredSame, restoredBeforeActions };
      })()`);
      assert.ok(longCheck.paneOver <= 0, `long-crumb 99+ overflow ${longCheck.paneOver}px at ${width}`);
      assert.equal(longCheck.titleOverlap, false, `long-crumb 99+ chip must not overlap breadcrumb at ${width}`);
      assert.ok(longCheck.chipW >= 44 && longCheck.chipW <= 44.5, `long-crumb 99+ chipW=${longCheck.chipW} at ${width}`);
      assert.equal(longCheck.badgeText, '99+');
      assert.equal(longCheck.badgeInBounds, true, `99+ badge stays within 44x44 chip at ${width}`);
      assert.equal(longCheck.openKind, 'review');
      assert.equal(longCheck.openFull, '120 need review');
      assert.equal(longCheck.closedHidden, true);
      assert.equal(longCheck.restoredSame, true);
      assert.equal(longCheck.restoredBeforeActions, true);
    }
    await t.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

    const resolved = await t.evalJs<Record<string, unknown>>(`(async () => {
      const { state, emit, setUnkProbe, ac, actionLog, probes, pane, swarmOutbox } = window.__m3t1;
      const wait = (ms = 20) => new Promise((r) => setTimeout(r, ms));
      const waitFor = async (fn, label, ms = 5000) => {
        const dl = Date.now() + ms;
        while (Date.now() < dl) {
          const v = fn();
          if (v) return v;
          await wait(15);
        }
        throw new Error('timed out waiting for ' + label);
      };
      const pop = document.getElementById('imp-wb-sync-queue');

      // Keep mine
      (await waitFor(() => pop.querySelector('[data-op-id="c-keep"] [data-action="sync-keep-mine"]'), 'sync-keep-mine')).click();
      await waitFor(() => !pop.querySelector('[data-op-id="c-keep"]'), 'c-keep resolved');
      // Edit & retry
      (await waitFor(() => pop.querySelector('[data-op-id="c-edit"] [data-action="sync-edit-retry"]'), 'sync-edit-retry')).click();
      const ta = await waitFor(() => pop.querySelector('[data-op-id="c-edit"] [data-part="sync-edit-input"]'), 'c-edit input');
      ta.value = 'merged b';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      pop.querySelector('[data-op-id="c-edit"] [data-action="sync-edit-save"]').click();
      await waitFor(() => !pop.querySelector('[data-op-id="c-edit"]'), 'c-edit resolved');
      // Take server + cascade drop dependent
      (await waitFor(() => pop.querySelector('[data-op-id="c-take"] [data-action="sync-take-server"]'), 'sync-take-server')).click();
      const takeConfirm = await waitFor(() => pop.querySelector('[data-op-id="c-take"] [data-action="sync-confirm-cascade"]'), 'c-take confirm');
      const takePrompt = pop.querySelector('[data-op-id="c-take"] [data-part="sync-cascade-confirm"]')?.textContent ?? '';
      takeConfirm.click();
      await waitFor(() => !pop.querySelector('[data-op-id="c-take"]'), 'c-take resolved');
      // Check status on unknown
      const probesBeforeCheck = probes.length;
      setUnkProbe('committed');
      (await waitFor(() => pop.querySelector('[data-op-id="op-unk"] [data-action="sync-check-status"]'), 'sync-check-status')).click();
      await waitFor(() => !pop.querySelector('[data-op-id="op-unk"]'), 'op-unk resolved');
      // Discard failed
      (await waitFor(() => pop.querySelector('[data-op-id="op-fail"] [data-action="sync-discard"]'), 'sync-discard')).click();
      await waitFor(() => state.outbox.peek().filter((e) => e.status !== 'acked').length === 0, 'all review items resolved');

      const remaining = state.outbox.peek().filter((e) => e.status !== 'acked').length;
      const retryNowBtn = pop.querySelector('[data-action="sync-retry-now"]');
      const retryNowHiddenDisplay = retryNowBtn ? getComputedStyle(retryNowBtn).display : '';
      pop.querySelector('[data-action="sync-close"]').click();
      await waitFor(() => pane.querySelector('[data-part="sync-chip"]') === null, 'sync chip hidden after close');
      const chipHiddenAfter = pane.querySelector('[data-part="sync-chip"]') === null;

      // Swarm inline conflict bar (Keep mine / Take server / Edit & retry) + Queued edit/restore/cascade.
      await state.mutate({
        clientOpId: 'sw-conf', door: 'two-way',
        ops: [{ PutNode: { id: 'msg-sw-conf', tags: ['message'], body: { body: 'local msg' } } }],
        preconditions: [{ NodeVersion: { id: 'msg-sw-conf', expected: 0 } }],
      });
      const confArt = document.createElement('article');
      document.getElementById('app').appendChild(confArt);
      swarmOutbox.syncInlineOutboxBar(document, confArt, {
        id: 'msg-sw-conf', body: 'local msg', pending: false, pendingStatus: 'conflict', status: 'failed', clientOpId: 'sw-conf', attachments: [],
      }, { outboxState: state, signal: ac.signal });
      const inlineConfBadge = confArt.querySelector('[data-part="outbox-badge"]')?.textContent ?? '';
      const inlineConfDiff = confArt.querySelector('[data-part="conflict-diff"]')?.textContent ?? '';
      const inlineConfHasActions = Boolean(
        confArt.querySelector('[data-action="keep-mine"]')
        && confArt.querySelector('[data-action="take-server"]')
        && confArt.querySelector('[data-action="edit-retry"]'),
      );
      confArt.querySelector('[data-action="keep-mine"]').click();
      await waitFor(() => state.outbox.peek().filter((e) => e.status !== 'acked').length === 0, 'inline keep-mine settled');
      const inlineConfLeft = state.outbox.peek().filter((e) => e.status !== 'acked').length;

      // Swarm inline Queued edit + restore-to-draft (verifying latest edited body) with cascade confirmation.
      // Mount the placeholder bar BEFORE state.enqueue() (matching bus.pendingSends ordering) to ensure
      // Edit / Restore to draft / Cancel appear reactively without re-calling syncInlineOutboxBar.
      emit({ kind: 'status', state: 'offline' });
      const art = document.createElement('article');
      document.getElementById('app').appendChild(art);
      const inlineRestored = [];
      const msg = { id: 'msg-sw-1', body: 'inline 1', pending: true, pendingStatus: 'queued', status: 'sending', clientOpId: 'sw-1', attachments: [] };
      swarmOutbox.syncInlineOutboxBar(document, art, msg, {
        outboxState: state,
        onRestoreDraft: async (m) => { inlineRestored.push({ id: m.id, body: m.body }); return true; },
        signal: ac.signal,
      });
      const inlineEditBeforeEnqueue = Boolean(art.querySelector('[data-action="edit-queued"]'));
      await state.enqueue({ clientOpId: 'sw-1', door: 'two-way', ops: [{ PutNode: { id: 'msg-sw-1', tags: ['message'], body: { body: 'inline 1' } } }] });
      await state.enqueue({ clientOpId: 'sw-2', door: 'two-way', dependsOn: ['sw-1'], ops: [{ PutNode: { id: 'msg-sw-2', tags: ['message'], body: { body: 'inline 2' } } }] });
      const editQueuedBtn = await waitFor(() => art.querySelector('[data-action="edit-queued"]'), 'inline edit-queued');
      const inlineBadge = art.querySelector('[data-part="outbox-badge"]')?.textContent ?? '';
      editQueuedBtn.click();
      const inp = await waitFor(() => art.querySelector('[data-part="outbox-edit-input"]'), 'inline outbox-edit-input');
      inp.value = 'inline edited';
      art.querySelector('[data-action="save-edit"]').click();
      const restoreQueuedBtn = await waitFor(
        () => state.outbox.peek().find((e) => e.clientOpId === 'sw-1')?.ops[0]?.PutNode?.body?.body === 'inline edited'
          ? art.querySelector('[data-action="restore-queued-draft"]')
          : null,
        'inline save-edit settled and restore-queued-draft visible',
      );
      const inlineEdited = state.outbox.peek().find((e) => e.clientOpId === 'sw-1')?.ops[0]?.PutNode?.body?.body;
      restoreQueuedBtn.click();
      const inlineConfirm = await waitFor(() => art.querySelector('[data-action="confirm-cascade"]'), 'inline confirm-cascade');
      const inlineCascade = art.querySelector('[data-part="cascade-confirm"]')?.textContent ?? '';
      inlineConfirm.click();
      await waitFor(() => state.outbox.peek().length === 0, 'inline cascade settled');
      const inlineLeft = state.outbox.peek().length;

      ac.abort();
      state.dispose();
      delete window.__m3t1;
      return { takePrompt, remaining, retryNowHiddenDisplay, chipHiddenAfter, actionLog, probes, probesBeforeCheck, inlineConfBadge, inlineConfDiff, inlineConfHasActions, inlineConfLeft, inlineEditBeforeEnqueue, inlineBadge, inlineEdited, inlineCascade, inlineRestored, inlineLeft };
    })()`);

    assert.match(String(resolved['takePrompt']), /1 dependent item/);
    assert.equal(resolved['remaining'], 0);
    assert.equal(resolved['retryNowHiddenDisplay'], 'none', 'hidden Retry now button must have display: none');
    assert.equal(resolved['chipHiddenAfter'], true);
    const log = resolved['actionLog'] as Array<{ cid: string; payload: Record<string, unknown> }>;
    assert.ok(log.some((x) => x.cid !== 'c-keep' && x.payload['id'] === 'a' && x.payload['expected_version'] === 4 && x.payload['description'] === 'keep me'));
    assert.ok(log.some((x) => x.cid !== 'c-edit' && x.payload['id'] === 'b' && x.payload['expected_version'] === 4 && x.payload['description'] === 'merged b'));
    const probeList = resolved['probes'] as string[];
    assert.ok(probeList.length > Number(resolved['probesBeforeCheck']) && probeList.at(-1) === 'op-unk');
    assert.equal(resolved['inlineConfBadge'], 'Needs review');
    assert.match(String(resolved['inlineConfDiff']), /local msg.*server msg/);
    assert.equal(resolved['inlineConfHasActions'], true);
    assert.equal(resolved['inlineConfLeft'], 0);
    assert.equal(resolved['inlineEditBeforeEnqueue'], false);
    assert.equal(resolved['inlineBadge'], 'Queued');
    assert.equal(resolved['inlineEdited'], 'inline edited');
    assert.match(String(resolved['inlineCascade']), /1 dependent item/);
    assert.deepEqual(resolved['inlineRestored'], [{ id: 'msg-sw-1', body: 'inline edited' }]);
    assert.equal(resolved['inlineLeft'], 0);

    // Full shell wiring (hideReview: isMobileThread): hides review-only chip on mobile Chat thread,
    // keeps it visible on mobile root Chat, lingering ?view=tasks&thread=..., and >=768px split view.
    await t.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
    const shellMobile = await t.evalJs<Record<string, unknown>>(`(async () => {
      const { wb } = window.__m3;
      const wait = (ms = 30) => new Promise((r) => setTimeout(r, ms));
      const app = document.getElementById('app');
      app.replaceChildren();
      const wbHost = document.createElement('div');
      app.appendChild(wbHost);
      const handle = wb.mountWorkbench(wbHost, {
        connectEvents: false,
        loadPlugins: false,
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
          },
          {
            id: 'tasks',
            plugin: 'tasks',
            title: 'Tasks',
            icon: 'check-square',
            nav: 'primary',
            navOrder: 30,
            defaultPriority: 20,
            layout: 'split',
            widget: 'tasks.board',
            detailWidget: 'tasks.detail',
            detailParam: 'task',
            params: ['task', 'tab', 'scope', 'focus', 'status', 'q'],
            unwindParams: ['task', 'focus'],
          },
        ],
        url: wb.createMemoryUrlDriver(''),
        backend: { fetchBootstrap: async () => ({ mentions: [], messages: [] }) },
      });
      handle.state.registerActionExecutor('m3.review', async () => ({
        ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: 'CAS conflict', serverVersion: 2,
        serverNode: { id: 'channel:a', tags: ['channel'], owner: 'human:a', body: { id: 'a', description: 'srv' }, version: 2, updated_at: Date.now() },
      }));
      await handle.state.mutate({
        clientOpId: 'm3-shell-rev-1',
        door: 'two-way',
        ops: [],
        action: { kind: 'm3.review', payload: { id: 'a', description: 'loc', expected_version: 1 } },
      });
      await wait(60);
      const readChip = () => {
        const c = wbHost.querySelector('#pane-topbar [data-part="sync-chip"]');
        if (!c) return null;
        return {
          kind: c.dataset.kind ?? '',
          compactIcon: c.dataset.compactIcon ?? '',
          fullVis: getComputedStyle(c.querySelector('.imp-wb-sync-label-full')).display !== 'none',
          badgeVis: getComputedStyle(c.querySelector('.imp-wb-sync-badge')).display !== 'none',
          badgeText: c.querySelector('.imp-wb-sync-badge')?.textContent ?? '',
        };
      };
      const rootChat = readChip();
      handle.setParams({ view: 'chat', thread: 't-1' });
      await wait();
      const chatThread = readChip();
      handle.setParams({ view: 'tasks', thread: 't-1' });
      await wait();
      const tasksThread = readChip();
      handle.setParams({ view: 'chat', thread: 't-1' });
      await wait();
      const backToThread = readChip();
      window.__m3Shell = { handle, wbHost, readChip };
      return { rootChat, chatThread, tasksThread, backToThread };
    })()`);
    assert.deepEqual(shellMobile['rootChat'], { kind: 'review', compactIcon: 'true', fullVis: false, badgeVis: true, badgeText: '1' });
    assert.equal(shellMobile['chatThread'], null, 'mobile Chat thread hides review-only sync chip');
    assert.deepEqual(shellMobile['tasksThread'], { kind: 'review', compactIcon: 'true', fullVis: false, badgeVis: true, badgeText: '1' });
    assert.equal(shellMobile['backToThread'], null, 'returning to mobile Chat thread hides review-only sync chip');
    for (const [width, height] of [[768, 1024], [1440, 900]] as const) {
      await t.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
      await new Promise((r) => setTimeout(r, 60));
      const wideChip = await t.evalJs<unknown>(`window.__m3Shell.readChip()`);
      assert.deepEqual(wideChip, { kind: 'review', compactIcon: 'true', fullVis: true, badgeVis: false, badgeText: '1' }, `review chip visible at ${width}x${height}`);
    }
    await t.evalJs(`(() => { window.__m3Shell.handle.destroy(); window.__m3Shell.wbHost.remove(); delete window.__m3Shell; })()`);
  });

  it('M3.2 & M3.3: §6.1 offline gating, non-blanking quota cache, uncached settings re-hydrate & Offline & Storage UI', async () => {
    const t = tab!;
    const res = await t.evalJs<Record<string, unknown>>(`(async () => {
      const { wb, wbSettings, reactive, idbMod, dispatchMod, doorsMod, models, modelsPill, modelsDrawer, s2t, swarmCh, swarmAgentCrud, swarmAgentDetail, swarmAgentLife, widgetsMod, clientMod } = window.__m3;
      const wait = (ms = 35) => new Promise((r) => setTimeout(r, ms));
      const waitFor = async (fn, label, ms = 5000) => {
        const dl = Date.now() + ms;
        while (Date.now() < dl) {
          const v = fn();
          if (v) return v;
          await wait(15);
        }
        throw new Error('timed out waiting for ' + label);
      };
      const app = document.getElementById('app');
      app.replaceChildren();
      const ac = new AbortController();

      // 1. Models non-blanking offline quota cache + authRequired + offline-disabled controls.
      const qIdb = idbMod.createIdbStorage({ instanceId: 'inst_m3q', principalHash: 'd'.repeat(32), storeId: 'default' });
      const qCache = wb.createOfflineCache({ idb: qIdb });
      await qCache.putPage({
        key: 'snap:quota_summary',
        scopeKey: 'snap',
        kind: 'snap',
        payload: {
          store_id: 'default',
          window: '24h',
          default_model: 'm-1',
          quota_profiles: [{
            bucket_key: 'pool-a',
            display_name: 'Pool A',
            provider: 'test',
            pool_kind: 'model',
            sharing_scope: 'isolated',
            errors_429_tracked: false,
            updated_ms: Date.now(),
            constraints: [{
              kind: 'rolling_budget',
              id: 'primary',
              window_ms: 86_400_000,
              unit: 'requests',
              remaining_fraction: 0.9,
              limit_units: 100,
              remaining_units: 90,
              used_units: 10,
            }],
          }],
          models: [
            { id: 'm-1', display_name: 'Model 1', provider: 'test', bucket_id: 'pool-a', available: true, status: 'live', meta: { in_config: true } },
            { id: 'm-2', display_name: 'Model 2', provider: 'test', bucket_id: 'pool-a', available: true, status: 'live', meta: { in_config: true } },
          ],
        },
      });
      globalThis[wb.OFFLINE_CACHE_SYMBOL] = qCache;
      let quotaFetches = 0;
      let quotaRefreshCalls = 0;
      const qSync = reactive.signal({ storeId: 'default', phase: 'offline', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, authRequired: false });
      const qLocal = new Map();
      const qState = {
        sync: qSync,
        query: () => reactive.signal({ items: [], completeness: 'stale-offline' }),
        queryTable: () => reactive.signal({ items: [], completeness: 'stale-offline' }),
        row: () => reactive.signal(undefined),
        mutate: async () => ({}),
        local: (_s, k, fb) => { if (!qLocal.has(k)) qLocal.set(k, reactive.signal(fb)); return qLocal.get(k); },
      };
      const qTheme = reactive.signal({ id: 'default', scheme: 'light', contrast: 'normal' });
      const qDisp = dispatchMod.createDispatcher({ confirmSeal: doorsMod.createConfirmSeal({ present: async () => ({ confirmed: true }) }) });
      const qReg = widgetsMod.createWidgetRegistry({ state: qState, theme: qTheme, dispatcher: qDisp, allowFirstParty: true });
      models.registerModelsWidgets(qReg, {
        replace: true,
        tickMs: 0,
        notify: false,
        signal: ac.signal,
        client: clientMod.createImpClient({ fetch: async () => { quotaFetches++; throw new Error('should not fetch offline'); } }),
        isOffline: () => {
          const s = qSync.peek();
          return s.phase === 'offline' || s.phase === 'reconnecting' || s.authRequired === true;
        },
        getStoreId: () => 'default',
        onRefresh: async () => { quotaRefreshCalls++; },
        onSetDefaultModel: async () => { quotaRefreshCalls++; },
      });
      const qHost = document.createElement('div');
      app.appendChild(qHost);
      const qMounted = await qReg.mount({ kind: models.MODELS_QUOTA_VIEW_ID, paneId: 'pane-quota', root: qHost, signal: ac.signal, params: { tab: 'models' } });
      await wait(80);
      const qView = qHost.querySelector('imp-models-quota-view');
      const qRefreshBtn = qView?.querySelector('[data-part="refresh"]');
      const qOfflineState = qView?.dataset.state ?? '';
      const qRefreshDisabled = Boolean(qRefreshBtn?.disabled);
      const qRefreshTitle = qRefreshBtn?.title ?? '';
      const qCmdRes = await qDisp.dispatch('models.refresh', {}, { target: qHost });
      const qSetRes = await qDisp.dispatch('models.set_default', { model: 'm-2' }, { target: qHost });
      const qCmdErrCode = qCmdRes.ok ? '' : qCmdRes.code;
      const qSetErrCode = qSetRes.ok ? '' : qSetRes.code;
      qMounted.unmount();

      // Uncached Store-mode quota view with phase='offline' + authRequired=true reports auth-required error.
      const qAuthSync = reactive.signal({ storeId: 'default', phase: 'offline', lastSeq: 0, pendingCount: 0, conflictCount: 0, unknownCount: 0, authRequired: true });
      const qAuthReg = widgetsMod.createWidgetRegistry({
        state: { ...qState, sync: qAuthSync },
        theme: qTheme,
        dispatcher: dispatchMod.createDispatcher({ confirmSeal: doorsMod.createConfirmSeal({ present: async () => ({ confirmed: true }) }) }),
        allowFirstParty: true,
      });
      models.registerModelsWidgets(qAuthReg, { replace: true, tickMs: 0, notify: false, signal: ac.signal });
      const qAuthHost = document.createElement('div');
      app.appendChild(qAuthHost);
      const qAuthMounted = await qAuthReg.mount({ kind: models.MODELS_QUOTA_VIEW_ID, paneId: 'pane-quota-auth', root: qAuthHost, signal: ac.signal });
      await wait(20);
      const qAuthErr = qAuthHost.querySelector('imp-models-quota-view')?.error ?? '';
      qAuthMounted.unmount();

      modelsPill.defineModelsQuotaPill();
      modelsDrawer.defineModelsQuotaDrawer();
      const pill = document.createElement('imp-models-quota-pill');
      pill.offline = true;
      app.appendChild(pill);
      await wait(15);
      const pillRefresh = pill.querySelector('[data-part="refresh"]');
      const pillOff = { disabled: Boolean(pillRefresh?.disabled), title: pillRefresh?.title ?? '' };
      pill.offline = false;
      await wait(15);
      const pillOnDisabled = Boolean(pillRefresh?.disabled);
      delete globalThis[wb.OFFLINE_CACHE_SYMBOL];
      qIdb.close();

      // 2. Swarm agent detail, inline model select, lifecycle, and channel CRUD offline gating.
      let swOff = true;
      let swCalls = 0;
      const aApi = swarmAgentCrud.createHttpAgentsApi({ fetch: async () => { swCalls++; return new Response('{}'); }, isOffline: () => swOff });
      const sel = swarmAgentCrud.createInlineModelSelect(
        document, ac.signal,
        { id: 'w1', nodeId: 'agent:w1', model: 'm-1', role: 'worker' },
        { models: [{ id: 'm-1', label: 'm-1' }, { id: 'm-2', label: 'm-2' }], sourcePlugins: ['models'] },
        aApi, () => 'm-1', () => {}, undefined, true,
      );
      const detail = swarmAgentDetail.createAgentDetailView(document, ac.signal, {
        onBack: () => {}, onMessage: () => {}, onOpenModel: () => {}, onEdit: () => {}, onDelete: () => {}, onChangeModel: () => {}, onOpenTarget: () => {},
      });
      app.appendChild(detail.element);
      const detailModel = {
        kind: 'ready', key: 'w1', id: 'w1', state: 'idle', statusLabel: 'Idle', statusTone: 'neutral',
        avatarStatus: 'idle', avatar: '', retired: false, historicalOnly: false, role: 'worker', model: 'm-1',
        host: '', workspace: '', cwd: '', cwdCompact: '', lastSeenMs: Date.now(), attentionText: '',
        attentionTone: 'info', workingOn: [], workingEmptyText: 'Idle', activity: [],
      };
      detail.update(detailModel, Date.now(), true);
      const dEdit = detail.element.querySelector('[data-action="edit-agent"]');
      const dDel = detail.element.querySelector('[data-action="delete-agent"]');
      const detailOff = { editDis: Boolean(dEdit?.disabled), delDis: Boolean(dDel?.disabled), editAria: dEdit?.getAttribute('aria-label') ?? '' };
      detail.update(detailModel, Date.now(), false);
      const detailOn = { editDis: Boolean(dEdit?.disabled), delDis: Boolean(dDel?.disabled) };
      const life = swarmAgentLife.createAgentLifecycleController(document, ac.signal, { api: aApi, isOffline: () => swOff, notify: () => {} });
      const lifeStop = await life.execute('w1', 'stop');
      const lifeMenu = life.menuItems({ id: 'w1', action: 'stop', midTurn: false });
      const chCrud = swarmCh.createChannelCrudController(document, ac.signal, {
        api: { getChannel: async () => ({ ok: false, status: 0, error: '' }), createChannel: async () => ({ ok: false, status: 0, error: '' }), updateChannel: async () => ({ ok: false, status: 0, error: '' }), deleteChannel: async () => { swCalls++; return { ok: false, status: 0, error: '' }; } },
        getExistingIds: () => ['ops'],
        getLocalCounts: () => ({ messages: 0, tasks: 0, subscriptions: 0 }),
        isOffline: () => swOff,
        canRenameOffline: () => false,
        onCreated: () => {}, onUpdated: () => {}, onDeleted: () => {},
        portalHost: app,
      });
      chCrud.openEdit({ id: 'ops', label: 'ops', description: 'topic', source: 'user' });
      await wait(15);
      const chNameInp = app.querySelector('imp-dialog[open] imp-input');
      const chNameOff = { disabled: Boolean(chNameInp?.disabled), title: chNameInp?.title ?? '' };
      swOff = false;
      chCrud.syncOffline();
      const chNameOn = Boolean(chNameInp?.disabled);
      chCrud.closeAll();

      // 3. mountWorkbench + speech2text + §6.1 commands + Offline & Storage + uncached settings re-hydrate.
      app.replaceChildren();
      const wbRoot = document.createElement('div');
      app.appendChild(wbRoot);
      const makeSnap = () => ({
        file: { path: 'config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: ['server.port'],
        allowRestart: true,
        unmodeledSections: [],
        sections: [{
          id: 'general', title: 'General', category: 'general', description: '', order: 1,
          fields: [
            { path: 'ui.theme', key: 'theme', owner: { id: 'core:ui', kind: 'core' }, title: 'Theme', description: '', control: 'enum', schema: { type: 'string', enum: ['default', 'terminal'] }, defaultValue: 'default', effectiveValue: 'default', modified: false, locked: false, source: 'default', reload: 'hot', pendingRestart: false, door: 'two-way' },
            { path: 'models.default', key: 'default', owner: { id: 'core:models', kind: 'core' }, title: 'Default model', description: '', control: 'string', schema: { type: 'string' }, defaultValue: 'm-1', effectiveValue: 'm-1', modified: false, locked: false, source: 'default', reload: 'hot', pendingRestart: false, door: 'two-way' },
          ],
        }],
      });
      let netCalls = 0;
      let settingsGets = 0;
      let settingsReady = false;
      const handle = wb.mountWorkbench(wbRoot, {
        connectEvents: false,
        loadPlugins: false,
        url: wb.createMemoryUrlDriver('?view=settings'),
        backend: {
          fetchBootstrap: async () => ({ mentions: [], messages: [] }),
          fetchAttachmentSources: async () => ([
            { key: 'remote:docs', plugin: 'remote', id: 'docs', label: 'Remote docs', icon: 'file', browse: true, upload: false },
          ]),
          refreshModels: async () => { netCalls++; return { ok: true }; },
          listAttachmentSourceItems: async () => { netCalls++; return { items: [] }; },
          attachSourceItem: async () => { netCalls++; throw new Error('no'); },
          uploadSourceAttachment: async () => { netCalls++; throw new Error('no'); },
          settings: {
            getSettings: async () => {
              settingsGets++;
              if (!settingsReady) throw new TypeError('Failed to fetch');
              return makeSnap();
            },
            getRawSettings: async () => ({ file: makeSnap().file, toml: '' }),
            patchSettings: async () => { netCalls++; return { ok: true, changedPaths: [], wrote: true, snapshot: makeSnap() }; },
            requestRestart: async () => { netCalls++; return true; },
          },
        },
      });
      const s2tHandle = s2t.mountSpeech2Text(handle);
      const unregModels = models.registerWorkbenchPlugin(handle);
      handle.setOnline(false);
      await waitFor(
        () => wbRoot.querySelector('[data-part="sections"] imp-state-card') && wbRoot.querySelector('[data-part="offline-shell"]'),
        'lazy uncached settings offline card & Offline & Storage',
      );

      // Commands reject with E_OFFLINE_ONE_WAY, zero network, zero enqueue.
      const cmdRefresh = await handle.dispatcher.dispatch('models.refresh');
      const cmdSetDef = await handle.dispatcher.dispatch('models.set_default', { model: 'm-2' });
      const cmdWbModel = await handle.dispatcher.dispatch('models.set_default', { model: 'm-2', notify: true });
      const cmdS2t = await handle.dispatcher.dispatch('speech2text.toggle');
      const micOff = { disabled: s2tHandle?.micButton.disabled, title: s2tHandle?.micButton.title };

      // Uncached settings shows offline card AND always renders Offline & Storage.
      const uncachedCardKind = wbRoot.querySelector('[data-part="sections"] imp-state-card')?.kind ?? '';
      const storageSecVisible = Boolean(wbRoot.querySelector('[data-part="offline-shell"]') && !wbRoot.querySelector('[data-part="offline-shell"]').hidden);

      // Flip live -> uncached settings re-hydrates automatically, mic re-enables.
      settingsReady = true;
      const getsBeforeLive = settingsGets;
      handle.setOnline(true);
      await waitFor(
        () => handle.settingsSnapshot.peek() !== null && wbRoot.querySelector('[data-disc-key="cat:general"], [data-setting-path="models.default"]'),
        'uncached settings re-hydrate on live',
      );
      const getsAfterLive = settingsGets;
      const hydrated = handle.settingsSnapshot.peek() !== null;
      const micOnTitle = s2tHandle?.micButton.title ?? '';

      // Flip offline again -> server field & restart disabled with "Unavailable offline"; ui.theme stays editable.
      handle.setOnline(false);
      for (const k of ['cat:general', 'sec:general']) {
        wbRoot.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
      }
      const modelCtl = await waitFor(() => {
        const el = wbRoot.querySelector('[data-setting-path="models.default"] .imp-wb-setting-ctl');
        return el?.dataset.offlineDisabled === 'true' ? el : null;
      }, 'server setting locked offline');
      const themeCtl = wbRoot.querySelector('[data-setting-path="ui.theme"] .imp-wb-setting-ctl');
      const restartBtn = wbRoot.querySelector('[data-action="restart-server"]');
      const serverLocked = { off: modelCtl?.dataset.offlineDisabled, title: modelCtl?.title };
      const themeLocked = themeCtl?.dataset.offlineDisabled ?? null;
      const restartOff = restartBtn ? { disabled: Boolean(restartBtn.disabled), title: restartBtn.title } : null;

      const pendingOutbox = handle.inspect().pendingOutbox;
      s2tHandle?.destroy();
      handle.destroy();
      wbRoot.remove();

      // 4. Standalone Settings Offline & Storage with iOS warm status, persist, clear cache, confirm-gated discard & sign-out.
      // Deep-linked to section='models' while offline & uncached: Offline & Storage must still be visible.
      const stHost = document.createElement('div');
      stHost.id = 'm3-st-host';
      app.appendChild(stHost);
      let sOps = 2, sBlobs = 1, sDrafts = 3, sRecs = 5, sPersisted = false;
      const actions = [];
      const stSync = reactive.signal('offline');
      const stOff = reactive.signal(true);
      const stAuth = reactive.signal(false);
      const warmState = reactive.signal({ phase: 'deferred', warmedUiVersion: 'ios-v3', reason: 'constrained', warmedAtMs: null, assetCount: 10, decodedBytes: 1024, skippedOptional: 0 });
      wbSettings.mountWorkbenchSettings(stHost, {
        api: {
          getSettings: async () => { throw new Error('offline'); },
          getRawSettings: async () => ({ file: makeSnap().file, toml: '' }),
          patchSettings: async () => ({ ok: false, error: 'offline' }),
          requestRestart: async () => false,
        },
        snapshot: reactive.signal(null),
        query: reactive.signal(''),
        modifiedOnly: reactive.signal(false),
        section: reactive.signal('models'),
        syncPhase: stSync,
        offline: stOff,
        offlineShell: { state: warmState, clearShellCache: async () => { actions.push('clearShell'); } },
        offlineStorage: {
          authRequired: stAuth,
          loadSnapshot: async () => ({
            stats: {
              records: { count: sRecs, bytes: sRecs * 100 },
              bootSnapshots: { count: 0, bytes: 0 },
              pages: { count: 1, bytes: 64 },
              cachedBlobs: { count: 1, bytes: 1024 },
              stagedBlobs: { count: sBlobs, bytes: sBlobs * 2048 },
              outbox: { count: sOps, bytes: sOps * 50 },
              drafts: { count: sDrafts, bytes: sDrafts * 20 },
            },
            usageBytes: 4096,
            quotaBytes: 1048576,
            persisted: sPersisted,
            visibleOutboxCount: sOps,
            lastSyncedAt: Date.now() - 60_000,
            storageDegraded: false,
          }),
          requestPersist: async () => { actions.push('persist'); sPersisted = true; return true; },
          clearOfflineCache: async () => { actions.push('clearCache'); sRecs = 0; },
          discardQueueAndDrafts: async () => { actions.push('discard'); sOps = 0; sBlobs = 0; sDrafts = 0; },
          signOut: async () => { actions.push('signOut'); },
        },
        setQuery: () => {}, setModifiedOnly: () => {}, onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await wait(40);
      const sec = stHost.querySelector('[data-part="offline-shell"]');
      const warmText = sec.querySelector('[data-part="offline-shell-status"]')?.textContent ?? '';
      const quotaText = sec.querySelector('[data-part="offline-storage-quota"]')?.textContent ?? '';
      const clearShellOff = Boolean(sec.querySelector('[data-action="clear-shell-cache"]')?.disabled);
      const signOutBtn = sec.querySelector('[data-action="sign-out"]');
      const signOutHiddenDisplay = signOutBtn ? getComputedStyle(signOutBtn).display : '';
      stAuth.value = true;
      await wait(20);
      const signOutEnabledOffline = Boolean(signOutBtn && !signOutBtn.hidden && getComputedStyle(signOutBtn).display !== 'none' && !signOutBtn.disabled);

      const persistBtn = sec.querySelector('[data-action="request-persist"]');
      persistBtn.click();
      await wait(30);
      const persistText = sec.querySelector('[data-part="offline-storage-persisted"]')?.textContent ?? '';
      const persistHiddenDisplay = persistBtn ? getComputedStyle(persistBtn).display : '';

      sec.querySelector('[data-action="clear-offline-cache"]').click();
      await wait(30);

      // Sign out with unsent work prompts <imp-confirm-gate>; cancel keeps session.
      const deepLinkStorageVisible = Boolean(sec && !sec.hidden);
      signOutBtn.click();
      await wait(30);
      const gate = stHost.querySelector('imp-confirm-gate');
      const signOutPrompt = gate?.description ?? '';
      gate.querySelector('[data-part="cancel"]').click();
      await wait(25);

      // Discard prompts exact counts; leave open for a real trusted CDP mouse click (requireTrusted=true).
      sec.querySelector('[data-action="discard-queue-drafts"]').click();
      await wait(40);
      const discardPrompt = gate?.description ?? '';
      const cBtn = gate.querySelector('[data-part="confirm"]');
      const cr = cBtn.getBoundingClientRect();
      window.__m3t2 = { sec, signOutBtn, stOff, stSync, actions, ac };
      return {
        quotaFetches, quotaRefreshCalls, qOfflineState, qRefreshDisabled, qRefreshTitle, qCmdErrCode, qSetErrCode, qAuthErr, pillOff, pillOnDisabled,
        selOff: { disabled: sel.disabled, title: sel.title }, detailOff, detailOn,
        lifeStopCode: lifeStop?.code, lifeMenuOff: lifeMenu[0], chNameOff, chNameOn, swCalls,
        cmds: [cmdRefresh.code, cmdSetDef.code, cmdWbModel.code, cmdS2t.code],
        netCalls, pendingOutbox, micOff, micOnTitle,
        uncachedCardKind, storageSecVisible, deepLinkStorageVisible, getsBeforeLive, getsAfterLive, hydrated,
        serverLocked, themeLocked, restartOff,
        warmText, quotaText, clearShellOff, signOutHiddenDisplay, signOutEnabledOffline,
        persistText, persistHiddenDisplay, signOutPrompt, discardPrompt,
        confirmPt: { x: cr.left + cr.width / 2, y: cr.top + cr.height / 2 },
      };
    })()`);

    const pt = res['confirmPt'] as { x: number; y: number };
    await t.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await t.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await t.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    const afterGate = await t.evalJs<Record<string, unknown>>(`(async () => {
      const { sec, signOutBtn, stOff, stSync, actions, ac } = window.__m3t2;
      const wait = (ms = 40) => new Promise((r) => setTimeout(r, ms));
      await wait(60);
      const discardBtn = sec.querySelector('[data-action="discard-queue-drafts"]');
      const discardHiddenAfter = Boolean(discardBtn?.hidden && getComputedStyle(discardBtn).display === 'none');
      // Sign out with zero unsent work runs immediately even offline.
      signOutBtn.click();
      await wait(40);
      // Clear app shell enables when live.
      stOff.value = false;
      stSync.value = 'live';
      await wait(25);
      const clearShellOn = Boolean(sec.querySelector('[data-action="clear-shell-cache"]')?.disabled);
      ac.abort();
      delete window.__m3t2;
      return { discardHiddenAfter, clearShellOn, actions };
    })()`);
    Object.assign(res, afterGate);

    assert.equal(res['quotaFetches'], 0);
    assert.equal(res['quotaRefreshCalls'], 0);
    assert.notEqual(res['qOfflineState'], 'offline', 'cached snap:quota_summary must not blank offline');
    assert.equal(res['qRefreshDisabled'], true);
    assert.equal(res['qRefreshTitle'], 'Unavailable offline');
    assert.equal(res['qCmdErrCode'], 'E_OFFLINE_ONE_WAY');
    assert.equal(res['qSetErrCode'], 'E_OFFLINE_ONE_WAY');
    assert.match(String(res['qAuthErr']), /Authentication required/);
    assert.deepEqual(res['pillOff'], { disabled: true, title: 'Unavailable offline' });
    assert.equal(res['pillOnDisabled'], false);
    assert.deepEqual(res['selOff'], { disabled: true, title: 'Unavailable offline' });
    assert.equal((res['detailOff'] as { editDis: boolean }).editDis, true);
    assert.equal((res['detailOff'] as { delDis: boolean }).delDis, true);
    assert.match((res['detailOff'] as { editAria: string }).editAria, /Unavailable offline/);
    assert.deepEqual(res['detailOn'], { editDis: false, delDis: false });
    assert.equal(res['lifeStopCode'], 'E_OFFLINE_ONE_WAY');
    assert.equal((res['lifeMenuOff'] as { disabled?: boolean }).disabled, true);
    assert.match(String((res['lifeMenuOff'] as { label?: string }).label), /Unavailable offline/);
    assert.deepEqual(res['chNameOff'], { disabled: true, title: 'Unavailable offline' });
    assert.equal(res['chNameOn'], false);
    assert.equal(res['swCalls'], 0);
    assert.deepEqual(res['cmds'], ['E_OFFLINE_ONE_WAY', 'E_OFFLINE_ONE_WAY', 'E_OFFLINE_ONE_WAY', 'E_OFFLINE_ONE_WAY']);
    assert.equal(res['netCalls'], 0);
    assert.equal(res['pendingOutbox'], 0);
    assert.deepEqual(res['micOff'], { disabled: true, title: 'Unavailable offline' });
    assert.notEqual(res['micOnTitle'], 'Unavailable offline');
    assert.equal(res['uncachedCardKind'], 'offline');
    assert.equal(res['storageSecVisible'], true);
    assert.equal(res['deepLinkStorageVisible'], true, 'Offline & Storage stays visible offline even on uncached section deep-link');
    assert.ok(Number(res['getsAfterLive']) > Number(res['getsBeforeLive']), 'uncached settings re-hydrated on live');
    assert.equal(res['hydrated'], true);
    assert.deepEqual(res['serverLocked'], { off: 'true', title: 'Unavailable offline' });
    assert.equal(res['themeLocked'], null, 'device-local appearance stays editable offline');
    assert.deepEqual(res['restartOff'], { disabled: true, title: 'Unavailable offline' });
    assert.match(String(res['warmText']), /ios-v3.*Low Data Mode/);
    assert.match(String(res['quotaText']), /4.*KiB.*1.*MiB/);
    assert.equal(res['clearShellOff'], true);
    assert.equal(res['clearShellOn'], false);
    assert.equal(res['signOutHiddenDisplay'], 'none', 'Sign out must be display: none when auth_required is false');
    assert.equal(res['signOutEnabledOffline'], true);
    assert.equal(res['persistText'], 'Persistent');
    assert.equal(res['persistHiddenDisplay'], 'none', 'Keep offline data must be display: none once persisted');
    assert.match(String(res['signOutPrompt']), /2 unsent writes and 3 drafts/);
    assert.match(String(res['discardPrompt']), /2 unsent ops, 1 staged blob, and 3 drafts/);
    assert.equal(res['discardHiddenAfter'], true);
    assert.deepEqual(res['actions'], ['persist', 'clearCache', 'discard', 'signOut']);
  });

  it('M3.3: two-tab Web Locks single-leader drain, SW offline cold reload, mid-flight drop, 401 vs sign-out wipe', async () => {
    const t1 = tab!;
    // Seed 3 queued ops in shared IndexedDB for two-tab single-leader drain.
    await t1.evalJs(`(async () => {
      const { idbMod } = window.__m3;
      const idb = idbMod.createIdbStorage({ instanceId: 'inst_lead', principalHash: 'e'.repeat(32), storeId: 'default' });
      const mk = (id) => ({
        clientOpId: id, storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
        ops: [{ PutNode: { id: 'msg-' + id, tags: ['message'], body: { body: id } } }],
        baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: Date.now(),
      });
      await idb.saveOutbox([mk('l-1'), mk('l-2'), mk('l-3')]);
      idb.close();
    })()`);

    const created = (await (await fetch(`http://127.0.0.1:${debugPort}/json/new?${encodeURIComponent(origin)}`, { method: 'PUT' })).json()) as { id: string; webSocketDebuggerUrl: string };
    const t2 = await openTab(created.webSocketDebuggerUrl, errors);
    try {
      await t2.waitReady();
      const startDrain = (label: string) => `(async () => {
        const { idbMod, stateMod } = window.__m3;
        const idb = idbMod.createIdbStorage({ instanceId: 'inst_lead', principalHash: 'e'.repeat(32), storeId: 'default' });
        let emit = null;
        const transport = {
          connect(_c, onEv) {
            emit = onEv;
            onEv({ kind: 'hello', storeId: 'default', storeUid: 'ul', schemaVersion: 1, headSeq: 1, lastTxSeq: 1 });
            return () => { emit = null; };
          },
          async read() { return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 1 }; },
          async commit(req) {
            const r = await fetch('/api/leader-commit', {
              method: 'POST',
              headers: { 'content-type': 'application/json' },
              body: JSON.stringify({ clientOpId: req.clientOpId, tab: ${JSON.stringify(label)} }),
            });
            const d = await r.json();
            emit?.({ kind: 'delta', storeId: 'default', txSeq: d.seq, lastSeq: d.seq, ops: [], echoedOpIds: [req.clientOpId] });
            return { ok: true, headSeq: d.seq, clientOpId: req.clientOpId };
          },
        };
        const st = stateMod.createState({
          storeId: 'default', instanceId: 'inst_lead', principalHash: 'e'.repeat(32),
          transport, storage: idb, locks: idbMod.createLeaderLock(),
          channelFactory: (name) => {
            const bc = new BroadcastChannel(name);
            let h = null;
            return {
              get onmessage() { return h; },
              set onmessage(fn) { h = fn; bc.onmessage = fn ? (ev) => fn({ data: ev.data }) : null; },
              postMessage: (d) => bc.postMessage(d),
              close: () => bc.close(),
            };
          },
        });
        await st.ready;
        window.__lead = { st, idb };
      })()`;
      await Promise.all([t1.evalJs(startDrain('tab1')), t2.evalJs(startDrain('tab2'))]);
      for (let i = 0; i < 60 && leaderCommits.length < 3; i++) {
        await new Promise((r) => setTimeout(r, 50));
      }
      await new Promise((r) => setTimeout(r, 200));
      assert.equal(leaderMaxInflight, 1, 'two tabs must never drain concurrently');
      assert.deepEqual(leaderCommits.map((c) => c.cid), ['l-1', 'l-2', 'l-3'], 'zero duplicate commits across two tabs');
      await Promise.all([
        t1.evalJs('window.__lead.st.dispose(); window.__lead.idb.close();'),
        t2.evalJs('window.__lead.st.dispose(); window.__lead.idb.close();'),
      ]);

      // Register real /sw.js, precache /shell.html + all loaded assets, seed IDB (incl. mid-flight inflight op) + sibling inst_m3b.
      const precached = await t1.evalJs<boolean>(`(async () => {
        const { swMod, idbMod, wb } = window.__m3;
        const { assets } = await (await fetch('/api/served-assets')).json();
        const h = await swMod.registerServiceWorker({ scriptUrl: '/sw.js', scope: '/', instanceId: 'inst_m3a' });
        const ok = await h.precache('m3v1', assets, '/shell.html', true);
        const alice = wb.computePrincipalHash('alice', true);
        const dbA = idbMod.createIdbStorage({ instanceId: 'inst_m3a', principalHash: alice, storeId: 'default' });
        await dbA.saveCheckpoint({
          meta: { storeId: 'default', storeUid: 'ua', schemaVersion: 3, lastSeq: 12, lastTxSeq: 12, updatedAt: Date.now() },
          nodes: [{ id: 'cached-1', tags: ['message'], owner: 'human:alice', body: { body: 'survived reload' }, version: 1, updated_at: Date.now() }],
          rows: [], edges: [],
        });
        await dbA.saveOutbox([{
          clientOpId: 'mid-1', storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
          ops: [{ PutNode: { id: 'msg-mid-1', tags: ['message'], body: { body: 'in flight' } } }],
          baseSnapshot: {}, status: 'inflight', attempts: 1, createdAt: Date.now(), lastAttemptAt: Date.now(),
        }]);
        const cA = wb.createOfflineCache({ idb: dbA });
        await cA.putDraft('omni', { text: 'draft-a' });
        wb.writeBootSession(localStorage, 'inst_m3a', { principalHash: alice, userName: 'alice', storeId: 'default', schemaVersion: 3, uiVersion: 'm3v1', authRequired: true, bootUrl: '/workbench/boot.js' });
        localStorage.setItem('imp:theme:inst_m3a', 'terminal');
        sessionStorage.setItem('imp.wb.v2:inst_m3a:tmp', '1');
        dbA.close();

        const dbB = idbMod.createIdbStorage({ instanceId: 'inst_m3b', principalHash: alice, storeId: 'default' });
        await dbB.saveLocal('sib', 'ok');
        dbB.close();
        localStorage.setItem('imp.wb.v2:inst_m3b:session', '{"sib":1}');
        sessionStorage.setItem('imp.wb.v2:inst_m3b:tmp', 'keep');
        await caches.open(swMod.versionCacheName('v1', 'inst_m3b'));
        h.dispose();
        return ok;
      })()`);
      assert.equal(precached, true, 'SW precache of /shell.html + assets must succeed');

      // Offline cold reload with server blocked + CDP offline emulation.
      offlineBlockServer = true;
      offlineServerHits.length = 0;
      await t1.evalJs('window.__m3 = null;');
      await t1.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
      await t1.send('Page.reload', { ignoreCache: false });
      await t1.waitReady();
      const cold = await t1.evalJs<Record<string, unknown>>(`(async () => {
        const { idbMod, stateMod, wb } = window.__m3;
        const shellKind = document.querySelector('meta[name="imp-shell-kind"]')?.getAttribute('content');
        const alice = wb.computePrincipalHash('alice', true);
        const dbA = idbMod.createIdbStorage({ instanceId: 'inst_m3a', principalHash: alice, storeId: 'default' });
        const dump = await dbA.load();
        const stats = await dbA.stats();
        // Reconnect simulation: reloaded inflight op probes BEFORE resending (0 commits).
        let commits = 0;
        const probes = [];
        const st = stateMod.createState({
          storeId: 'default', instanceId: 'inst_m3a', principalHash: alice, storage: dbA, channelFactory: null,
          transport: {
            connect(_c, onEv) { onEv({ kind: 'hello', storeId: 'default', storeUid: 'ua', schemaVersion: 3, headSeq: 12, lastTxSeq: 12 }); return () => {}; },
            async read() { return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 12 }; },
            async commit() { commits++; return { ok: true, headSeq: 13 }; },
            async probeOp(_sid, cid) { probes.push(cid); return { status: 'committed', headSeq: 12, seq: 12 }; },
          },
        });
        await st.ready;
        await new Promise((r) => setTimeout(r, 80));
        // Keep one new queued op for the 401 test (st.dispose() closes dbA, so re-open a fresh handle).
        st.dispose();
        const dbA2 = idbMod.createIdbStorage({ instanceId: 'inst_m3a', principalHash: alice, storeId: 'default' });
        await dbA2.saveOutbox([{
          clientOpId: 'keep-401', storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
          ops: [{ PutNode: { id: 'msg-keep-401', tags: ['message'], body: { body: 'keep across 401' } } }],
          baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: Date.now(),
        }]);
        dbA2.close();
        return { shellKind, nodeCount: dump.nodes.length, schemaVersion: dump.meta?.schemaVersion, draftCount: stats.drafts.count, commits, probes };
      })()`);
      assert.equal(cold['shellKind'], 'cached-shell');
      assert.deepEqual(offlineServerHits, [], 'zero network requests reached server during offline cold reload');
      assert.equal(cold['nodeCount'], 1);
      assert.equal(cold['schemaVersion'], 3);
      assert.equal(cold['draftCount'], 1);
      assert.equal(cold['commits'], 0, 'mid-flight drop recovered via probeOp without duplicate POST');
      assert.deepEqual(cold['probes'], ['mid-1']);

      // Back online: 401 AUTH_EXPIRED clears inst_m3a SW cache, keeps IDB, isolates bob; then online Sign out notifies tab2 & spares inst_m3b.
      offlineBlockServer = false;
      await t1.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      await t2.evalJs(`(() => {
        window.__purged = [];
        window.__m3.idbMod.onCrossTabPurge((t) => window.__purged.push(t));
      })()`);

      const authAndWipe = await t1.evalJs<Record<string, unknown>>(`(async () => {
        const { swMod, idbMod, wb } = window.__m3;
        const h = await swMod.registerServiceWorker({ scriptUrl: '/sw.js', scope: '/', instanceId: 'inst_m3a' });
        await h.authExpired();
        const swAAfter401 = await caches.has(swMod.versionCacheName('m3v1', 'inst_m3a'));
        const swBAfter401 = await caches.has(swMod.versionCacheName('v1', 'inst_m3b'));
        const alice = wb.computePrincipalHash('alice', true);
        const bob = wb.computePrincipalHash('bob', true);
        const dbAlice = idbMod.createIdbStorage({ instanceId: 'inst_m3a', principalHash: alice, storeId: 'default' });
      const aliceDump = await dbAlice.load();
      const aliceOb = aliceDump.outbox.map((e) => e.clientOpId);
      const aliceNodes = aliceDump.nodes.length;
      const dbBob = idbMod.createIdbStorage({ instanceId: 'inst_m3a', principalHash: bob, storeId: 'default' });
      const bobDump = await dbBob.load();
      const bobOb = bobDump.outbox.length;
      const bobNodes = bobDump.nodes.length;
        dbAlice.close();
        dbBob.close();

        // Re-create a cache bucket for inst_m3a, then perform explicit online Sign out.
        await caches.open(swMod.versionCacheName('m3v2', 'inst_m3a'));
        await wb.performInstanceSignOut({
          instanceId: 'inst_m3a',
          basePath: '',
          unregisterSw: true,
          logoutFetch: (sig) => fetch('/api/auth/logout?mode=online', { method: 'POST', signal: sig }),
          waitForLogout: true,
        });
        const dbs = (await indexedDB.databases()).map((d) => d.name);
        const cacheKeys = await caches.keys();
        h.dispose();
        return {
          swAAfter401, swBAfter401, aliceOb, aliceNodes, bobOb, bobNodes,
          hasADb: dbs.some((n) => n?.startsWith('imp-ui-v2:inst_m3a:')),
          hasBDb: dbs.some((n) => n?.startsWith('imp-ui-v2:inst_m3b:')),
          hasACache: cacheKeys.some((k) => k.startsWith('imp-sw-v2:inst_m3a:')),
          hasBCache: cacheKeys.includes(swMod.versionCacheName('v1', 'inst_m3b')),
          lsA: localStorage.getItem('imp.wb.v2:inst_m3a:session'),
          themeA: localStorage.getItem('imp:theme:inst_m3a'),
          ssA: sessionStorage.getItem('imp.wb.v2:inst_m3a:tmp'),
          lsB: localStorage.getItem('imp.wb.v2:inst_m3b:session'),
          ssB: sessionStorage.getItem('imp.wb.v2:inst_m3b:tmp'),
        };
      })()`);
      await new Promise((r) => setTimeout(r, 50));
      const tab2Purged = await t2.evalJs<unknown[]>('window.__purged');

      assert.equal(authAndWipe['swAAfter401'], false);
      assert.equal(authAndWipe['swBAfter401'], true);
      assert.deepEqual(authAndWipe['aliceOb'], ['keep-401']);
      assert.equal(authAndWipe['aliceNodes'], 1);
      assert.equal(authAndWipe['bobOb'], 0);
      assert.equal(authAndWipe['bobNodes'], 0);
      assert.equal(authAndWipe['hasADb'], false);
      assert.equal(authAndWipe['hasBDb'], true);
      assert.equal(authAndWipe['hasACache'], false);
      assert.equal(authAndWipe['hasBCache'], true);
      assert.equal(authAndWipe['lsA'], null);
      assert.equal(authAndWipe['themeA'], null);
      assert.equal(authAndWipe['ssA'], null);
      assert.equal(authAndWipe['lsB'], '{"sib":1}');
      assert.equal(authAndWipe['ssB'], 'keep');
      assert.ok(logoutHits.includes('online'));
      assert.ok(tab2Purged.some((x) => typeof x === 'object' && x !== null && (x as { instanceId?: string }).instanceId === 'inst_m3a'));

      // Also verify explicit OFFLINE Sign out wipes IDB + SW + localStorage cleanly while sparing inst_m3b.
      await t1.evalJs(`(async () => {
        const { idbMod, swMod, wb } = window.__m3;
        const alice = wb.computePrincipalHash('alice', true);
        const dbC = idbMod.createIdbStorage({ instanceId: 'inst_m3c', principalHash: alice, storeId: 'default' });
        await dbC.saveLocal('k', 'v');
        dbC.close();
        localStorage.setItem('imp.wb.v2:inst_m3c:session', '{"c":1}');
        localStorage.setItem('imp:theme:inst_m3c', 'default');
        await caches.open(swMod.versionCacheName('v1', 'inst_m3c'));
      })()`);
      await t1.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
      const offWipe = await t1.evalJs<Record<string, unknown>>(`(async () => {
        const { swMod, wb } = window.__m3;
        let wipedMs = -1;
        const t0 = performance.now();
        await wb.performInstanceSignOut({
          instanceId: 'inst_m3c',
          basePath: '/c',
          waitForLogout: false,
          logoutFetch: (sig) => fetch('/api/auth/logout?mode=offline', { method: 'POST', signal: sig }),
          onLocalWiped: () => { wipedMs = performance.now() - t0; },
        });
        const dbs = (await indexedDB.databases()).map((d) => d.name);
        const cacheKeys = await caches.keys();
        return {
          wipedMs,
          hasCDb: dbs.some((n) => n?.startsWith('imp-ui-v2:inst_m3c:')),
          hasBDb: dbs.some((n) => n?.startsWith('imp-ui-v2:inst_m3b:')),
          hasCCache: cacheKeys.some((k) => k.startsWith('imp-sw-v2:inst_m3c:')),
          hasBCache: cacheKeys.includes(swMod.versionCacheName('v1', 'inst_m3b')),
          lsC: localStorage.getItem('imp.wb.v2:inst_m3c:session'),
          lsB: localStorage.getItem('imp.wb.v2:inst_m3b:session'),
        };
      })()`);
      await t1.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      assert.equal(offWipe['hasCDb'], false);
      assert.equal(offWipe['hasBDb'], true);
      assert.equal(offWipe['hasCCache'], false);
      assert.equal(offWipe['hasBCache'], true);
      assert.equal(offWipe['lsC'], null);
      // QuotaExceededError in Chrome rolls back enqueue() and surfaces storageDegraded.
      const quotaRes = await t1.evalJs<{ rejected: boolean; degraded: boolean; outboxLen: number; nodePresent: boolean }>(`(async () => {
        const { idbMod, stateMod, memMod } = window.__m3;
        const base = idbMod.createIdbStorage({ instanceId: 'inst_m3qe', principalHash: 'f'.repeat(32), storeId: 'default' });
        const failing = {
          get degraded() { return base.degraded; },
          load: (v) => base.load(v),
          loadOutbox: () => base.loadOutbox(),
          saveCheckpoint: (cp) => base.saveCheckpoint(cp),
          saveOutbox: async () => { throw new DOMException('Quota exceeded', 'QuotaExceededError'); },
          saveLocal: (k, v) => base.saveLocal(k, v),
          clearRemoteCache: (b) => base.clearRemoteCache(b),
          purge: () => base.purge(),
          close: () => base.close(),
        };
        const mem = memMod.createMemoryTransport({ storeId: 'default', faults: { offline: true } });
        const st = stateMod.createState({ storeId: 'default', instanceId: 'inst_m3qe', principalHash: 'f'.repeat(32), transport: mem, storage: failing, channelFactory: null });
        await st.ready;
        let rejected = false;
        try {
          await st.enqueue({ clientOpId: 'qe-1', door: 'two-way', ops: [{ PutNode: { id: 'msg-qe-1', tags: ['message'], body: { body: 'x' } } }] });
        } catch (e) {
          rejected = e?.name === 'QuotaExceededError';
        }
        const out = { rejected, degraded: Boolean(st.sync.peek().storageDegraded), outboxLen: st.outbox.peek().length, nodePresent: st.node('msg-qe-1').peek() !== undefined };
        st.dispose();
        await idbMod.purgeInstance('inst_m3qe');
        return out;
      })()`);
      assert.deepEqual(quotaRes, { rejected: true, degraded: true, outboxLen: 0, nodePresent: false });

      // RC S7 real Chromium IDB verification: 1,000 cached pages with 0 full-store payload scans
      // across boot index, prewarmL1 (<= capN), stats(), markPagesStale(), clearRemoteCache(),
      // handleAuthRequired(), and persisted deleted-node tombstones across reload.
      const s7Res = await t1.evalJs<Record<string, unknown>>(`(async () => {
        const { idbMod, wb } = window.__m3;
        const ph = wb.computePrincipalHash('s7-cdp', true);
        const idb = idbMod.createIdbStorage({ instanceId: 'inst_s7cdp', principalHash: ph, storeId: 'default' });
        const c1 = wb.createOfflineCache({ idb, storeUid: 'uid-cdp', schemaVersion: 4 });
        const inputs = Array.from({ length: 1000 }, (_, i) => ({
          key: wb.feedThreadPageKey('th' + i, 75),
          scopeKey: wb.feedThreadScopeKey('th' + i),
          kind: 'thread',
          asOfSeq: 10,
          payload: { replies: [{ id: 'del-x' }, { id: 'keep-' + i }] },
        }));
        const written = await c1.putPages(inputs, { tier: 'archive', promoteL1: false, batchSize: 100 });
        await c1.putPage({ key: wb.snapPageKey('mvp_plugins'), scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { v: 4 } });
        await c1.stripDeletedNode('del-x', { seq: 15 });
        c1.dispose();

        // Spy on IDBObjectStore.prototype for 'pages' calls in real Chromium.
        const origGet = IDBObjectStore.prototype.get;
        const origGetAll = IDBObjectStore.prototype.getAll;
        const origCursor = IDBObjectStore.prototype.openCursor;
        const origPut = IDBObjectStore.prototype.put;
        const origClear = IDBObjectStore.prototype.clear;
        const cnt = { get: 0, getAll: 0, cursor: 0, put: 0, clear: 0 };
        const reset = () => { cnt.get = cnt.getAll = cnt.cursor = cnt.put = cnt.clear = 0; };
        IDBObjectStore.prototype.get = function (...a) { if (this.name === 'pages') cnt.get++; return origGet.apply(this, a); };
        IDBObjectStore.prototype.getAll = function (...a) { if (this.name === 'pages') cnt.getAll++; return origGetAll.apply(this, a); };
        IDBObjectStore.prototype.openCursor = function (...a) { if (this.name === 'pages') cnt.cursor++; return origCursor.apply(this, a); };
        IDBObjectStore.prototype.put = function (...a) { if (this.name === 'pages') cnt.put++; return origPut.apply(this, a); };
        IDBObjectStore.prototype.clear = function (...a) { if (this.name === 'pages') cnt.clear++; return origClear.apply(this, a); };
        try {
          const c2 = wb.createOfflineCache({ idb, storeUid: 'uid-cdp', schemaVersion: 4 });
          reset();
          const warmed = await c2.prewarmL1({ maxEntries: 6 });
          const prewarmCnt = { ...cnt };
          reset();
          const st = await idb.stats();
          const statsCnt = { ...cnt };
          reset();
          await c2.markPagesStale();
          const staleCnt = { ...cnt };
          const thHit = await c2.getPage(wb.feedThreadPageKey('th42', 75));
          const replies = thHit?.payload?.replies?.map((r) => r.id) ?? [];
          reset();
          await c2.handleAuthRequired();
          const authCnt = { ...cnt };
          const afterAuth = (await idb.stats()).pages.count;
          c2.dispose();
          idb.close();
          await idbMod.purgeInstance('inst_s7cdp');
          return { written, warmed, prewarmCnt, pagesCount: st.pages.count, statsCnt, staleCnt, replies, authCnt, afterAuth };
        } finally {
          IDBObjectStore.prototype.get = origGet;
          IDBObjectStore.prototype.getAll = origGetAll;
          IDBObjectStore.prototype.openCursor = origCursor;
          IDBObjectStore.prototype.put = origPut;
          IDBObjectStore.prototype.clear = origClear;
        }
      })()`);
      assert.equal(s7Res['written'], 1000);
      assert.equal(s7Res['pagesCount'], 1001);
      assert.ok((s7Res['warmed'] as number) > 0 && (s7Res['warmed'] as number) <= 6);
      assert.equal((s7Res['prewarmCnt'] as Record<string, number>)['getAll'], 0);
      assert.equal((s7Res['prewarmCnt'] as Record<string, number>)['cursor'], 0);
      assert.ok((s7Res['prewarmCnt'] as Record<string, number>)['get']! <= 6);
      assert.deepEqual(s7Res['statsCnt'], { get: 0, getAll: 0, cursor: 0, put: 0, clear: 0 });
      assert.deepEqual(s7Res['staleCnt'], { get: 0, getAll: 0, cursor: 0, put: 0, clear: 0 });
      assert.deepEqual(s7Res['replies'], ['keep-42']);
      assert.equal((s7Res['authCnt'] as Record<string, number>)['clear'], 1);
      assert.equal((s7Res['authCnt'] as Record<string, number>)['getAll'], 0);
      assert.equal((s7Res['authCnt'] as Record<string, number>)['cursor'], 0);
      assert.equal(s7Res['afterAuth'], 0);

      assert.equal(offWipe['lsB'], '{"sib":1}');
    } finally {
      offlineBlockServer = false;
      t2.close();
      await fetch(`http://127.0.0.1:${debugPort}/json/close/${created.id}`).catch(() => undefined);
    }
    assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
  });
});
