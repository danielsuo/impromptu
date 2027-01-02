// Real-server CDP regression test verifying workbench stylesheet recovery after an
// interrupted/404 boot fetch, a static-shell boot with session.bootUrl and no cached
// manifest, and a failed/rotated CSS-only overlay hot-reload swap (task-fw-1be19ef922b72ad5).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(url: string): Promise<Cdp> {
  const ws = new WebSocket(url);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', rej, { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (p) { if (m.error) p.rej(new Error(m.error.message ?? 'CDP error')); else p.res(m.result ?? {}); }
    } else if (m.method) {
      for (const fn of subs.get(m.method) ?? []) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => { subs.set(method, [...(subs.get(method) ?? []), fn]); },
    close: () => ws.close(),
  };
}

interface LayoutProbe {
  readonly wbLinks: number;
  readonly wbPending: number;
  readonly wbLoaded: boolean;
  readonly wbHref: string;
  readonly wbFirst: boolean;
  readonly listStyle: string;
  readonly topbarDisplay: string;
  readonly navDisplay: string;
  readonly shellVisibility: string;
  readonly stylesPending: boolean;
  readonly overflowPx: number;
  readonly marker: string;
}

const PROBE_JS = `
  const pluginLinks = [...document.querySelectorAll('link[rel="stylesheet"][data-imp-plugin-css]:not([data-imp-css-pending="1"])')];
  const wb = pluginLinks.filter((l) => l.dataset.impPluginCss === 'workbench');
  const list = document.querySelector('.imp-wb-breadcrumb-list');
  const topbar = document.querySelector('.imp-wb-topbar');
  const nav = document.querySelector('.imp-wb-nav');
  const shell = document.getElementById('shell');
  return {
    wbLinks: wb.length,
    wbPending: document.querySelectorAll('link[rel="stylesheet"][data-imp-plugin-css="workbench"][data-imp-css-pending="1"]').length,
    wbLoaded: wb.length > 0 && wb.every((l) => {
      if (!l.sheet) return false;
      try { return l.sheet.cssRules.length > 0; } catch { return false; }
    }),
    wbHref: wb[0]?.getAttribute('href') ?? '',
    wbFirst: pluginLinks[0]?.dataset.impPluginCss === 'workbench',
    listStyle: list ? getComputedStyle(list).listStyleType : '',
    topbarDisplay: topbar ? getComputedStyle(topbar).display : '',
    navDisplay: nav ? getComputedStyle(nav).display : '',
    shellVisibility: shell ? getComputedStyle(shell).visibility : '',
    stylesPending: Boolean(shell?.dataset.stylesPending),
    overflowPx: document.documentElement.scrollWidth - document.documentElement.clientWidth,
    marker: topbar ? getComputedStyle(topbar).getPropertyValue('--imp-test-swap-marker').trim() : '',
  };
`;

function copyOverlayRelease(dst: string): void {
  const skip = (src: string): boolean => !src.includes('/tests') && !src.includes('/node_modules');
  mkdirSync(join(dst, 'clients'), { recursive: true });
  cpSync(join(REPO_ROOT, 'clients', 'web'), join(dst, 'clients', 'web'), { recursive: true, filter: skip });
  mkdirSync(join(dst, 'packages', 'workbench'), { recursive: true });
  cpSync(join(REPO_ROOT, 'packages', 'workbench', 'ui'), join(dst, 'packages', 'workbench', 'ui'), {
    recursive: true,
    filter: skip,
  });
}

describe('workbench stylesheet recovery & atomic overlay swap (CDP)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let overlayLink = '';
  let relA = '';
  let relB = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const pageErrors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitStyled = async (label: string, extra?: (p: LayoutProbe) => boolean): Promise<LayoutProbe> => {
    let last: LayoutProbe | null = null;
    let lastErr = '';
    for (let i = 0; i < 160; i++) {
      try {
        last = await ev<LayoutProbe>(PROBE_JS);
        lastErr = '';
        if (
          last.wbLoaded
          && last.listStyle === 'none'
          && last.topbarDisplay === 'flex'
          && (last.navDisplay === 'grid' || last.navDisplay === 'flex')
          && last.shellVisibility === 'visible'
          && !last.stylesPending
          && (!extra || extra(last))
        ) {
          return last;
        }
      } catch (err) {
        lastErr = err instanceof Error ? err.message : String(err);
      }
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`${label}: timed out waiting for styled workbench: ${JSON.stringify(last)} err=${lastErr} pageErrors=${JSON.stringify(pageErrors)}`);
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-css-rec-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    relA = join(srvTmp, 'rel-a');
    relB = join(srvTmp, 'rel-b');
    copyOverlayRelease(relA);
    copyOverlayRelease(relB);
    const topbarB = join(relB, 'packages', 'workbench', 'ui', 'topbar.css');
    writeFileSync(topbarB, `${readFileSync(topbarB, 'utf8')}\n@layer widgets { .imp-wb-topbar { --imp-test-swap-marker: swapped-v2; } }\n`);
    overlayLink = join(srvTmp, 'ui-assets');
    symlinkSync(relA, overlayLink);

    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\nhot_reload = true\npoll_ms = 100\n', { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: overlayLink,
      IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    srv = spawn(IMP_BIN, ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth'], {
      cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 120 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-css-rec-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(wsUrl, 'Chrome DevTools WS URL missing');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 511, deviceScaleFactor: 2, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    cdp.on('Runtime.exceptionThrown', (p) => pageErrors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
  });

  after(async () => {
    cdp?.close();
    for (const proc of [chr, srv]) {
      if (proc && proc.exitCode === null) {
        proc.kill('SIGTERM');
        await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
        if (proc.exitCode === null) proc.kill('SIGKILL');
      }
    }
    for (const dir of [chrTmp, srvTmp]) if (dir) rmSync(dir, { recursive: true, force: true });
  });

  it('recovers interrupted workbench stylesheet at 443x511, boots /shell.html with workbench CSS first, and swaps CSS-only overlay atomically', async () => {
    const initMvp = (await (await fetch(`${baseUrl}/api/mvp/plugins`)).json()) as {
      enabled?: Array<{ name?: string; styleBundleUrl?: string; styleUrls?: string[] }>;
    };
    const wbEntry = initMvp.enabled?.find((e) => e.name === 'workbench');
    assert.ok(wbEntry, 'workbench entry present in /api/mvp/plugins');
    const targetCssSuffix = wbEntry.styleBundleUrl ? '/ui/bundle.css' : '/ui/topbar.css';
    const expectedWbLinks = wbEntry.styleBundleUrl ? 1 : (wbEntry.styleUrls?.length ?? 0);
    assert.ok(expectedWbLinks >= 1, `expected >= 1 workbench stylesheet, got ${expectedWbLinks}`);
    let failWbCssRemaining = 2;
    let failNextMvp = false;
    let interceptedWbCss = 0;
    cdp.on('Fetch.requestPaused', (p) => {
      const requestId = String(p['requestId']);
      const req = p['request'] as { url?: string } | undefined;
      const url = req?.url ?? '';
      if (url.includes('/plugin-assets/workbench/') && url.includes(targetCssSuffix) && failWbCssRemaining > 0) {
        failWbCssRemaining -= 1;
        interceptedWbCss += 1;
        if (failWbCssRemaining === 1) {
          void cdp.send('Fetch.failRequest', { requestId, errorReason: 'ConnectionReset' }).catch(() => {});
        } else {
          void cdp.send('Fetch.fulfillRequest', {
            requestId,
            responseCode: 404,
            responseHeaders: [{ name: 'content-type', value: 'text/plain' }, { name: 'cache-control', value: 'no-store' }],
            body: Buffer.from('not found').toString('base64'),
          }).catch(() => {});
        }
        return;
      }
      if (url.endsWith('/api/mvp/plugins') && failNextMvp) {
        failNextMvp = false;
        void cdp.send('Fetch.failRequest', { requestId, errorReason: 'ConnectionReset' }).catch(() => {});
        return;
      }
      void cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
    });
    await cdp.send('Fetch.enable', {
      patterns: [
        { urlPattern: `*/plugin-assets/workbench/*${targetCssSuffix}*` },
        { urlPattern: '*/api/mvp/plugins' },
      ],
    });

    // 1. Initial fetch resets (restart) and first retry 404s -> recovers with 0 overflow and expected active workbench links.
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    const p1 = await waitStyled('interrupted SSR workbench CSS');
    assert.equal(interceptedWbCss, 2);
    assert.equal(p1.wbLinks, expectedWbLinks);
    assert.equal(p1.wbFirst, true);
    assert.equal(p1.overflowPx, 0);

    // 2. Static /shell.html with session.bootUrl, absent IDB manifest, and dropped shell_boot manifest fetch
    //    still loads workbench CSS first via shell.ts loadAndRegisterEntries.
    await ev(`
      const iid = document.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content') || 'default';
      const key = 'imp.wb.v2:' + iid + ':session';
      const sess = JSON.parse(localStorage.getItem(key) || '{}');
      sess.principalHash = '0'.repeat(32);
      localStorage.setItem(key, JSON.stringify(sess));
    `);
    failNextMvp = true;
    await cdp.send('Page.navigate', { url: `${baseUrl}/shell.html` });
    const p2 = await waitStyled('static shell without cached manifest');
    assert.equal(p2.wbLinks, expectedWbLinks);
    assert.equal(p2.wbFirst, true);
    assert.equal(p2.overflowPx, 0);
    assert.equal(failNextMvp, false, 'shell_boot attempted /api/mvp/plugins fetch when manifest was absent');

    // 3. CSS-only atomic overlay swap (relA -> relB) rotates workbench sha16; even with 1 failed fetch of
    //    the new bundle, the page never drops to unstyled decimal list-style and finishes on relB with 0 reload.
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    const beforeSwap = await waitStyled('pre-swap');
    const verBefore = (await (await fetch(`${baseUrl}/api/version`)).json()) as { ui_build_id: string };
    await ev(`
      window.__impStayToken = 'same-doc';
      window.__impUnstyledFrames = 0;
      const tick = () => {
        const list = document.querySelector('.imp-wb-breadcrumb-list');
        if (list && getComputedStyle(list).listStyleType !== 'none') window.__impUnstyledFrames += 1;
        if (!window.__impStopMon) requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
    `);
    // Bypass the active hot-reload SW fetch proxy for this fault-injection check so page-target
    // `Fetch.enable` deterministically intercepts the first rotated bundle.css request.
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    failWbCssRemaining = 1;
    const nextLink = join(srvTmp, 'ui-assets.next');
    symlinkSync(relB, nextLink);
    renameSync(nextLink, overlayLink);
    const verAfter = (await (await fetch(`${baseUrl}/api/version`)).json()) as { ui_build_id: string };
    assert.equal(verAfter.ui_build_id.slice(0, 8), verBefore.ui_build_id.slice(0, 8), 'CSS-only overlay keeps non-CSS prefix');
    assert.notEqual(verAfter.ui_build_id, verBefore.ui_build_id);
    // The open page learns about the swap from `GET /api/ui/events`; nothing is triggered here.

    const afterSwap = await waitStyled('post-swap', (p) => p.marker === 'swapped-v2' && p.wbPending === 0 && p.wbLinks === expectedWbLinks);
    await cdp.send('Network.setBypassServiceWorker', { bypass: false });
    // Also trigger an SW script update check after the CSS-only overlay rotation to ensure
    // `__IMP_UI_VERSION__` rotation inside `/sw.js` stays silent (0 toast, 0 update-ready dot).
    await ev(`
      const regs = await navigator.serviceWorker?.getRegistrations?.() ?? [];
      await Promise.all(regs.map((r) => r.update().catch(() => undefined)));
      await new Promise((r) => setTimeout(r, 150));
    `);
    const mon = await ev<{ token: string; unstyled: number; updateToasts: number; updateReady: string }>(`
      window.__impStopMon = true;
      const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
      const updateToasts = [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].filter((t) => !t.dismissed).length;
      return {
        token: window.__impStayToken || '',
        unstyled: window.__impUnstyledFrames || 0,
        updateToasts,
        updateReady: btn?.dataset?.updateReady || '',
      };
    `);
    assert.equal(mon.token, 'same-doc', 'CSS-only swap stayed in place without full reload');
    assert.equal(mon.unstyled, 0, 'zero unstyled frames during failed + retried CSS-only overlay swap');
    assert.equal(mon.updateToasts, 0, 'CSS-only swap must show 0 update toasts');
    assert.equal(mon.updateReady, '', 'CSS-only swap must keep update-ready pip off');
    assert.equal(failWbCssRemaining, 0, 'first fetch of rotated workbench CSS actually failed and was retried');
    assert.notEqual(afterSwap.wbHref.split('?')[0], beforeSwap.wbHref.split('?')[0], 'workbench stylesheet rotated to new sha16');
    assert.equal(afterSwap.wbLinks, expectedWbLinks);
    assert.equal(afterSwap.overflowPx, 0);
    assert.deepEqual(pageErrors, []);
  });

  it('reloads an untouched open page by itself, once per build, when served JavaScript changes', async () => {
    const shellJs = join(relB, 'packages', 'workbench', 'ui', 'dist', 'shell.js');
    const original = readFileSync(shellJs, 'utf8');
    for (const marker of ['js-v1', 'js-v2']) {
      const before = await ev<number>('return performance.timeOrigin;');
      const t0 = Date.now();
      writeFileSync(shellJs, `${original}\nglobalThis.__impLiveMarker = '${marker}';\n`);
      let seen = '';
      while (seen !== marker && Date.now() - t0 < 15_000) {
        await new Promise((r) => setTimeout(r, 50));
        seen = await ev<string>(`return globalThis.__impLiveMarker || '';`).catch(() => '');
      }
      assert.equal(seen, marker, `page did not pick up ${marker} by itself`);
      console.log(`    ${marker} on screen ${Date.now() - t0} ms after the file was written`);
      await waitStyled(`after ${marker}`);
      const loadedAt = await ev<number>('return performance.timeOrigin;');
      assert.notEqual(loadedAt, before);
      await new Promise((r) => setTimeout(r, 2_000));
      assert.equal(await ev<number>('return performance.timeOrigin;'), loadedAt, 'no reload loop');
    }
    assert.deepEqual(pageErrors, []);
  });
});
