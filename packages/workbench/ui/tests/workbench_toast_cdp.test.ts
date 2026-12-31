// Fail-closed headless Chrome CDP verification of top-placed `<imp-toast>` on canonical Workbench
// (`task-6241`): mobile (`443x862`, `412x915`, `390x844`) & desktop (`1440x900`), light/dark,
// LTR/RTL, `env(safe-area-inset-top)` notch clearance, zero overlap with bottom composer/nav bar,
// downward multi-toast stacking, non-blocking pointer-events pass-through, upward swipe-to-dismiss,
// a11y/touch-target floors, and reduced-motion collapse.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();

function findImpBin(): string | null {
  const candidates = [
    process.env['IMP_BIN'],
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ].filter((v): v is string => typeof v === 'string' && v.length > 0);
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

const IMP_BIN = findImpBin();
const SKIP_REASON =
  !CHROME && !REQUIRE_CDP
    ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : !IMP_BIN && !REQUIRE_CDP
      ? 'imp binary unavailable (set IMP_BIN; set IMP_REQUIRE_CDP=1 to fail closed)'
      : false;

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createServer();
    s.listen(0, '127.0.0.1', () => {
      const addr = s.address();
      if (!addr || typeof addr === 'string') {
        s.close();
        rej(new Error('failed to allocate port'));
        return;
      }
      const p = addr.port;
      s.close(() => res(p));
    });
    s.on('error', rej);
  });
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

async function waitHttp(url: string, proc: ChildProcess): Promise<void> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) throw new Error(`imp exited early: ${proc.exitCode}`);
    try {
      const r = await fetch(url);
      if (r.ok) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 120));
  }
  throw new Error(`timeout waiting for ${url}`);
}

async function evalJson<T>(cdp: CdpSession, expression: string): Promise<T> {
  const out = await cdp.send('Runtime.evaluate', {
    expression: `(async () => { ${expression} })()`,
    awaitPromise: true,
    returnByValue: true,
  });
  const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
  if (exc) {
    throw new Error(`CDP eval error: ${exc.exception?.description ?? exc.text ?? JSON.stringify(exc)}`);
  }
  return (out['result'] as { value?: T } | undefined)?.value as T;
}

describe('Canonical Workbench top <imp-toast> placement, safe-area & upward swipe CDP gate', { skip: SKIP_REASON }, () => {
  let baseUrl = '';
  let impProc: ChildProcess | null = null;
  let chromeProc: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let serverTmp = '';
  let chromeTmp = '';
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const badHttp: Array<{ url: string; status: number }> = [];

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    assert.ok(IMP_BIN, 'IMP_BIN required when IMP_REQUIRE_CDP=1');
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    serverTmp = mkdtempSync(join(resolveTmpParent(), 'imp-wb-toast-srv-'));
    const homeDir = join(serverTmp, 'home');
    const dataDir = join(serverTmp, 'data');
    mkdirSync(dataDir, { recursive: true });
    impProc = spawn(
      IMP_BIN,
      ['serve', 'ui', '--state', join(dataDir, 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-hot-reload'],
      {
        cwd: REPO_ROOT,
        env: { ...process.env, HOME: homeDir, XDG_CONFIG_HOME: join(homeDir, '.config'), IMP_STORE_NO_DAEMON: '1' },
        stdio: ['ignore', 'pipe', 'pipe'],
      },
    );
    await waitHttp(`${baseUrl}/`, impProc);

    const cPort = await allocPort();
    chromeTmp = mkdtempSync(join(resolveTmpParent(), 'imp-wb-toast-chr-'));
    chromeProc = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        `--remote-debugging-port=${cPort}`,
        `--user-data-dir=${chromeTmp}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'pipe', 'pipe'] },
    );
    let wsUrl = '';
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline && !wsUrl) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{
          type?: string;
          webSocketDebuggerUrl?: string;
        }>;
        wsUrl = list.find((t) => t.type === 'page' && t.webSocketDebuggerUrl)?.webSocketDebuggerUrl ?? '';
      } catch {
        // retry
      }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 100));
    }
    assert.ok(wsUrl, 'Chrome CDP websocket URL acquired');
    cdp = await openCdp(wsUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Network.enable');
    cdp.on('Runtime.exceptionThrown', (p) => {
      pageErrors.push(JSON.stringify(p));
    });
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') consoleErrors.push(JSON.stringify(p['args']));
    });
    cdp.on('Network.responseReceived', (p) => {
      const resp = p['response'] as { status?: number; url?: string } | undefined;
      if (resp && typeof resp.status === 'number' && resp.status >= 400) {
        badHttp.push({ url: String(resp.url ?? ''), status: resp.status });
      }
    });
  });

  after(async () => {
    try {
      cdp?.close();
    } catch {
      // noop
    }
    for (const proc of [chromeProc, impProc]) {
      if (proc && proc.exitCode === null) {
        proc.kill('SIGKILL');
        await new Promise<void>((r) => proc.once('exit', () => r()));
      }
    }
    if (chromeTmp) rmSync(chromeTmp, { recursive: true, force: true });
    if (serverTmp) rmSync(serverTmp, { recursive: true, force: true });
  });

  it('positions toasts cleanly at top across mobile (443x862, 412x915, 390x844) & desktop (1440x900), light/dark, LTR/RTL, with safe-area clearance & zero bottom overlap', async () => {
    assert.ok(cdp);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents` });
    await evalJson<boolean>(
      cdp,
      `
      const deadline = Date.now() + 15000;
      while (Date.now() < deadline) {
        if (
          document.querySelector('imp-shell[data-safe-work-rect]') &&
          document.querySelector('#pane-topbar') &&
          document.querySelector('#pane-bottombar') &&
          document.querySelector('imp-omnibox')
        ) {
          return true;
        }
        await new Promise((r) => setTimeout(r, 80));
      }
      throw new Error('Workbench shell/topbar/bottombar/omnibox did not mount in time');
    `,
    );

    const matrix: ReadonlyArray<{
      readonly label: string;
      readonly width: number;
      readonly height: number;
      readonly mobile: boolean;
      readonly mode: 'dark' | 'light';
      readonly dir: 'ltr' | 'rtl';
      readonly notchTop: number;
    }> = [
      { label: 'mobile-443-dark-ltr', width: 443, height: 862, mobile: true, mode: 'dark', dir: 'ltr', notchTop: 0 },
      { label: 'mobile-443-dark-ltr-notch', width: 443, height: 862, mobile: true, mode: 'dark', dir: 'ltr', notchTop: 47 },
      { label: 'mobile-443-light-rtl', width: 443, height: 862, mobile: true, mode: 'light', dir: 'rtl', notchTop: 24 },
      { label: 'mobile-412-dark-ltr', width: 412, height: 915, mobile: true, mode: 'dark', dir: 'ltr', notchTop: 0 },
      { label: 'mobile-390-light-ltr', width: 390, height: 844, mobile: true, mode: 'light', dir: 'ltr', notchTop: 47 },
      { label: 'desktop-1440-dark-ltr', width: 1440, height: 900, mobile: false, mode: 'dark', dir: 'ltr', notchTop: 0 },
      { label: 'desktop-1440-light-rtl', width: 1440, height: 900, mobile: false, mode: 'light', dir: 'rtl', notchTop: 0 },
    ];

    for (const c of matrix) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: c.width,
        height: c.height,
        deviceScaleFactor: c.mobile ? 2 : 1,
        mobile: c.mobile,
      });
      await cdp.send('Emulation.setEmulatedMedia', {
        features: [
          { name: 'prefers-color-scheme', value: c.mode },
          { name: 'pointer', value: c.mobile ? 'coarse' : 'fine' },
          { name: 'any-pointer', value: c.mobile ? 'coarse' : 'fine' },
        ],
      });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: c.mobile });

      const r = await evalJson<{
        t1Top: number;
        t1Bottom: number;
        t1Left: number;
        t1Right: number;
        t2Top: number;
        t2Bottom: number;
        topbarBottom: number;
        bbarTop: number;
        omniTop: number;
        regPe: string;
        t1Pe: string;
        topbarHitOk: boolean;
        omniHitOk: boolean;
        roleStatus: string | null;
        roleAlert: string | null;
        closeW: number;
        closeH: number;
        undoW: number;
        undoH: number;
      }>(
        cdp,
        `
        const root = document.documentElement;
        root.setAttribute('data-mode', ${JSON.stringify(c.mode)});
        root.dir = ${JSON.stringify(c.dir)};
        if (${c.notchTop} > 0) root.style.setProperty('--imp-inset-top', '${c.notchTop}px');
        else root.style.removeProperty('--imp-inset-top');
        const sh = document.querySelector('imp-shell');
        sh?.measure?.();
        window.dispatchEvent(new Event('resize'));
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

        const m = await import('@imp/components/toast.js');
        m.clearToasts();
        const t1 = m.toast({ title: 'Feedback submitted', description: 'Delivered cleanly', tone: 'ok', durationMs: 0, undo: () => {} });
        const t2 = m.toast({ title: 'Danger check', tone: 'danger', durationMs: 0 });
        await new Promise((res) => setTimeout(res, 220));

        const reg = document.querySelector('[data-imp-toast-region]');
        const topbar = document.querySelector('#pane-topbar, [data-slot="topbar"]');
        const bbar = document.querySelector('#pane-bottombar, .imp-wb-bottombar, [data-slot="bottombar"]');
        const omni = document.querySelector('imp-omnibox');
        const [r1, r2, rTop, rBot, rOmni] = [t1, t2, topbar, bbar, omni].map((el) => el.getBoundingClientRect());
        const topHit = document.elementFromPoint(rTop.left + rTop.width / 2, rTop.top + rTop.height / 2);
        const omniHit = document.elementFromPoint(rOmni.left + rOmni.width / 2, rOmni.top + rOmni.height / 2);
        const closeBtn = t1.querySelector('.imp-toast-close').getBoundingClientRect();
        const undoBtn = t1.querySelector('[data-kind="undo"]').getBoundingClientRect();
        const out = {
          t1Top: r1.top, t1Bottom: r1.bottom, t1Left: r1.left, t1Right: r1.right,
          t2Top: r2.top, t2Bottom: r2.bottom,
          topbarBottom: rTop.bottom, bbarTop: rBot.top, omniTop: rOmni.top,
          regPe: getComputedStyle(reg).pointerEvents,
          t1Pe: getComputedStyle(t1).pointerEvents,
          topbarHitOk: Boolean(topHit && topbar.contains(topHit)),
          omniHitOk: Boolean(omniHit && (omni.contains(omniHit) || bbar.contains(omniHit))),
          roleStatus: t1.getAttribute('role'),
          roleAlert: t2.getAttribute('role'),
          closeW: closeBtn.width, closeH: closeBtn.height,
          undoW: undoBtn.width, undoH: undoBtn.height,
        };
        m.clearToasts();
        root.style.removeProperty('--imp-inset-top');
        root.dir = 'ltr';
        return out;
      `,
      );

      assert.ok(
        r.t1Top >= Math.max(r.topbarBottom, c.notchTop) + 8 && r.t1Top <= Math.max(r.topbarBottom, c.notchTop) + 28,
        `${c.label}: toast top (${r.t1Top}) must sit cleanly below topbar (${r.topbarBottom}) & notch (${c.notchTop})`,
      );
      assert.ok(r.t1Left >= 0 && r.t1Right <= c.width + 0.5, `${c.label}: zero horizontal overflow (${r.t1Left}..${r.t1Right})`);
      if (c.mobile) {
        assert.ok(
          Math.abs(r.t1Left - (c.width - r.t1Right)) <= 2.5,
          `${c.label}: mobile toast horizontally centered (left=${r.t1Left}, rightGap=${c.width - r.t1Right})`,
        );
        assert.ok(r.closeW >= 44 && r.closeH >= 44, `${c.label}: coarse close target >= 44px (${r.closeW}x${r.closeH})`);
        assert.ok(r.undoW >= 44 && r.undoH >= 44, `${c.label}: coarse undo target >= 44px (${r.undoW}x${r.undoH})`);
      } else if (c.dir === 'ltr') {
        assert.ok(r.t1Right >= c.width - 24, `${c.label}: desktop LTR top-end anchored (right=${r.t1Right})`);
      } else {
        assert.ok(r.t1Left <= 24, `${c.label}: desktop RTL top-end anchored (left=${r.t1Left})`);
      }
      assert.ok(r.t2Top >= r.t1Bottom + 4, `${c.label}: downward stacking (t1.bottom=${r.t1Bottom}, t2.top=${r.t2Top})`);
      assert.ok(
        r.t2Bottom < Math.min(r.bbarTop, r.omniTop) - 200,
        `${c.label}: zero overlap with bottom composer (${r.omniTop}) & nav (${r.bbarTop})`,
      );
      assert.equal(r.regPe, 'none', `${c.label}: region pointer-events: none`);
      assert.equal(r.t1Pe, 'auto', `${c.label}: toast pointer-events: auto`);
      assert.equal(r.topbarHitOk, true, `${c.label}: topbar taps unobstructed`);
      assert.equal(r.omniHitOk, true, `${c.label}: bottom composer taps unobstructed`);
      assert.equal(r.roleStatus, 'status', `${c.label}: role=status preserved`);
      assert.equal(r.roleAlert, 'alert', `${c.label}: role=alert preserved`);
    }
  });

  it('supports upward swipe-to-dismiss, downward rubber-band snap-back, sheet overlay z-order, and reduced-motion collapse on 443x862 mobile & 1440x900 desktop', async () => {
    assert.ok(cdp);
    for (const vp of [
      { label: 'mobile-443', width: 443, height: 862, mobile: true },
      { label: 'desktop-1440', width: 1440, height: 900, mobile: false },
    ] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: vp.mobile ? 2 : 1,
        mobile: vp.mobile,
      });
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: vp.mobile });

      const r = await evalJson<{
        downStays: boolean;
        upDismissed: boolean;
        upReason: string | null;
        visibleAboveSheet: boolean;
        reducedInstant: boolean;
      }>(
        cdp,
        `
        const m = await import('@imp/components/toast.js');
        m.clearToasts();

        // Downward drag resists and snaps back without dismissing.
        const td = m.toast({ title: 'Pull down stays', tone: 'neutral', durationMs: 0 });
        await new Promise((res) => setTimeout(res, 180));
        const db = td.getBoundingClientRect();
        td.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 21, button: 0, clientX: db.left + 32, clientY: db.top + 16, isPrimary: true }));
        td.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 21, clientX: db.left + 32, clientY: db.top + 48, isPrimary: true }));
        td.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 21, clientX: db.left + 32, clientY: db.top + 76, isPrimary: true }));
        td.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 21, clientX: db.left + 32, clientY: db.top + 76, isPrimary: true }));
        await new Promise((res) => setTimeout(res, 120));
        const downStays = !td.dismissed;
        m.clearToasts();

        // Upward swipe dismisses with reason 'swipe'.
        const tu = m.toast({ title: 'Swipe up to clear', tone: 'ok', durationMs: 0 });
        let upReason = null;
        tu.addEventListener('imp-dismiss', (e) => { upReason = e.detail.reason; });
        await new Promise((res) => setTimeout(res, 180));
        const ub = tu.getBoundingClientRect();
        tu.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 22, button: 0, clientX: ub.left + 32, clientY: ub.top + 28, isPrimary: true }));
        tu.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 22, clientX: ub.left + 32, clientY: ub.top + 6, isPrimary: true }));
        await new Promise((res) => setTimeout(res, 14));
        tu.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 22, clientX: ub.left + 32, clientY: ub.top - 58, isPrimary: true }));
        await new Promise((res) => setTimeout(res, 420));
        const upDismissed = tu.dismissed && !tu.isConnected;
        m.clearToasts();

        // Toast remains visible & non-inert above an open <imp-sheet> and after sheet dismiss.
        const sh = document.createElement('imp-sheet');
        sh.title = 'Overlay sheet';
        document.body.appendChild(sh);
        sh.open = true;
        await new Promise((res) => setTimeout(res, 160));
        const ts = m.toast({ title: 'Above sheet', tone: 'info', durationMs: 0 });
        await new Promise((res) => setTimeout(res, 160));
        const reg = document.querySelector('[data-imp-toast-region]');
        const tb = ts.getBoundingClientRect();
        const hit = document.elementFromPoint(tb.left + tb.width / 2, tb.top + tb.height / 2);
        const visibleAboveSheet = Boolean(reg && !reg.inert && !ts.inert && hit && ts.contains(hit));
        sh.open = false;
        sh.remove();
        m.clearToasts();

        // data-motion="reduce" collapses transform and dismisses cleanly.
        document.documentElement.setAttribute('data-motion', 'reduce');
        const trm = m.toast({ title: 'Reduced motion', tone: 'neutral', durationMs: 0 });
        const rmTransform = getComputedStyle(trm).transform;
        trm.dismiss('programmatic');
        const reducedInstant = rmTransform === 'none' && trm.dismissed && !trm.isConnected;
        document.documentElement.removeAttribute('data-motion');
        m.clearToasts();

        return { downStays, upDismissed, upReason, visibleAboveSheet, reducedInstant };
      `,
      );

      assert.equal(r.downStays, true, `${vp.label}: downward drag snaps back without dismissing`);
      assert.equal(r.upDismissed, true, `${vp.label}: upward swipe dismisses and removes toast`);
      assert.equal(r.upReason, 'swipe', `${vp.label}: upward swipe emits reason='swipe'`);
      assert.equal(r.visibleAboveSheet, true, `${vp.label}: toast stays clickable above open sheet`);
      assert.equal(r.reducedInstant, true, `${vp.label}: reduced motion collapses transform and exits immediately`);
    }

    assert.deepEqual(consoleErrors, [], 'zero console errors');
    assert.deepEqual(pageErrors, [], 'zero page errors');
    assert.deepEqual(badHttp, [], 'zero HTTP >= 400 responses');
  });
});
