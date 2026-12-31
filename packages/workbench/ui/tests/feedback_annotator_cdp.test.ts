// Fail-closed headless Chrome CDP verification for fixed topbar feedback trigger overlay
// preservation, top-layer screenshot capture, full-fit screenshot preview, zoom/pan + accurate
// annotations, and footer shortcut affordances (`task-6339`, `task-5`, `task-13`).

import assert from 'node:assert/strict';
import {spawn, type ChildProcess} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {dirname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent} from '../../../../clients/web/tests/craft_tier_a.ts';
import {dsParseFeedbackCommit} from '../../../../clients/web/tests/direct_store_seed.ts';
import {auditOverlayRoundtrip, formatRoundtripReport} from '../../../../clients/web/tests/interaction_roundtrip.ts';

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SHOT_DIR = process.env['IMP_FB_SHOT_DIR']?.trim() || '';
const EXTERNAL_BASE_URL = process.env['IMP_BASE_URL']?.trim().replace(/\/+$/, '') || '';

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
    : !IMP_BIN && !EXTERNAL_BASE_URL && !REQUIRE_CDP
      ? 'imp binary unavailable (set IMP_BIN or IMP_BASE_URL; set IMP_REQUIRE_CDP=1 to fail closed)'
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

async function waitHttp(url: string, proc: ChildProcess, getLog: () => string): Promise<void> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) throw new Error(`imp exited early (${proc.exitCode}): ${getLog()}`);
    try {
      const r = await fetch(url);
      if (r.ok) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 120));
  }
  throw new Error(`timeout waiting for ${url}: ${getLog()}`);
}

async function evalJson(cdp: CdpSession, body: string): Promise<unknown> {
  const out = await cdp.send('Runtime.evaluate', {
    expression: `(async () => { ${body} })()`,
    awaitPromise: true,
    returnByValue: true,
  });
  const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
  if (exc) {
    throw new Error(`CDP eval error: ${exc.exception?.description ?? exc.text ?? JSON.stringify(exc)}`);
  }
  return (out['result'] as { value?: unknown } | undefined)?.value;
}

async function saveShot(cdp: CdpSession, name: string): Promise<void> {
  if (!SHOT_DIR) return;
  mkdirSync(SHOT_DIR, { recursive: true });
  const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
  const data = String(res['data'] ?? '');
  if (data) writeFileSync(join(SHOT_DIR, name), Buffer.from(data, 'base64'));
}

async function setViewport(
  cdp: CdpSession,
  width: number,
  height: number,
  dpr: number,
  mobile: boolean,
): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: dpr,
    mobile,
  });
  await cdp.send('Emulation.setTouchEmulationEnabled', {
    enabled: mobile,
    ...(mobile ? { maxTouchPoints: 5 } : {}),
  });
  await evalJson(cdp, 'await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
}

async function mouseClick(cdp: CdpSession, x: number, y: number): Promise<void> {
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y, button: 'none' });
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', buttons: 1, clickCount: 1 });
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', buttons: 0, clickCount: 1 });
}

async function mouseDrag(
  cdp: CdpSession,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  button: 'left' | 'middle' = 'left',
  steps = 4,
): Promise<void> {
  const buttons = button === 'middle' ? 4 : 1;
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: x0, y: y0, button: 'none' });
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: x0, y: y0, button, buttons, clickCount: 1 });
  for (let i = 1; i <= steps; i++) {
    const t = i / steps;
    await cdp.send('Input.dispatchMouseEvent', {
      type: 'mouseMoved',
      x: x0 + (x1 - x0) * t,
      y: y0 + (y1 - y0) * t,
      button,
      buttons,
    });
  }
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: x1, y: y1, button, buttons: 0, clickCount: 1 });
}

async function pressKey(
  cdp: CdpSession,
  key: string,
  code: string,
  vk: number,
  modifiers = 0,
): Promise<void> {
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'rawKeyDown',
    key,
    code,
    windowsVirtualKeyCode: vk,
    nativeVirtualKeyCode: vk,
    modifiers,
  });
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'keyUp',
    key,
    code,
    windowsVirtualKeyCode: vk,
    nativeVirtualKeyCode: vk,
    modifiers,
  });
}

async function pressEscape(cdp: CdpSession): Promise<void> {
  await pressKey(cdp, 'Escape', 'Escape', 27);
}

async function waitFeedbackOpen(cdp: CdpSession, expand = false): Promise<void> {
  const ok = (await evalJson(
    cdp,
    `
    let dlg = null;
    for (let i = 0; i < 120; i++) {
      dlg = document.querySelector('#workbench-feedback-dialog');
      if (dlg && dlg.open && dlg.dialogElement?.open) break;
      await new Promise((r) => setTimeout(r, 30));
    }
    if (!dlg || !dlg.open) return false;
    if (${expand ? 'true' : 'false'}) {
      const toggle = dlg.querySelector('[data-action="toggle-screenshot"]');
      if (toggle && toggle.getAttribute('aria-expanded') !== 'true') toggle.click();
      for (let i = 0; i < 120; i++) {
        const annot = dlg.querySelector('imp-canvas-annotator');
        const cv = annot?.querySelector('[data-part="canvas"]');
        if (annot && annot.naturalWidth > 0 && cv && !cv.hidden && cv.offsetWidth > 0 && cv.offsetHeight > 0) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const annot = dlg.querySelector('imp-canvas-annotator');
      return Boolean(annot && annot.naturalWidth > 0);
    }
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    return true;
    `,
  )) as boolean;
  assert.equal(ok, true, `feedback dialog failed to open${expand ? ' and expand annotator' : ''}`);
}

async function waitFeedbackClosed(cdp: CdpSession): Promise<void> {
  const closed = (await evalJson(
    cdp,
    `
    for (let i = 0; i < 100; i++) {
      if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]')) break;
      await new Promise((r) => setTimeout(r, 25));
    }
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    return !document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
    `,
  )) as boolean;
  assert.equal(closed, true, 'feedback dialog did not close cleanly');
}

async function getTriggerCenter(cdp: CdpSession): Promise<{ x: number; y: number; hitIsTrigger: boolean; tabIndex: number; parentClass: string; hasPopover: boolean }> {
  return (await evalJson(
    cdp,
    `
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    const btn = document.querySelector('#imp-wb-feedback-btn');
    if (!btn) throw new Error('missing #imp-wb-feedback-btn');
    const r = btn.getBoundingClientRect();
    const x = r.left + r.width / 2;
    const y = r.top + r.height / 2;
    const hit = document.elementFromPoint(x, y);
    return {
      x,
      y,
      hitIsTrigger: hit === btn || Boolean(hit && btn.contains(hit)),
      tabIndex: btn.tabIndex,
      parentClass: btn.parentElement?.className || '',
      hasPopover: btn.hasAttribute('popover'),
    };
    `,
  )) as { x: number; y: number; hitIsTrigger: boolean; tabIndex: number; parentClass: string; hasPopover: boolean };
}

async function sampleCapturedRgb(
  cdp: CdpSession,
  vpX: number,
  vpY: number,
): Promise<{ r: number; g: number; b: number; w: number; h: number }> {
  return (await evalJson(
    cdp,
    `
    const annot = document.querySelector('#workbench-feedback-dialog imp-canvas-annotator');
    if (!annot) throw new Error('missing annotator');
    const blob = await annot.exportBlob('image/png');
    const bmp = await createImageBitmap(blob);
    const cv = document.createElement('canvas');
    cv.width = bmp.width;
    cv.height = bmp.height;
    const ctx = cv.getContext('2d');
    ctx.drawImage(bmp, 0, 0);
    const px = Math.max(0, Math.min(bmp.width - 1, Math.round(${vpX} * (bmp.width / window.innerWidth))));
    const py = Math.max(0, Math.min(bmp.height - 1, Math.round(${vpY} * (bmp.height / window.innerHeight))));
    const d = ctx.getImageData(px, py, 1, 1).data;
    return { r: d[0], g: d[1], b: d[2], w: bmp.width, h: bmp.height };
    `,
  )) as { r: number; g: number; b: number; w: number; h: number };
}

describe('Feedback topbar trigger overlay preservation, full-fit preview & zoom/pan CDP gate (task-6339, task-13)', { skip: SKIP_REASON }, () => {
  let baseUrl = '';
  let impProc: ChildProcess | null = null;
  let chromeProc: ChildProcess | null = null;
  let cdp!: CdpSession;
  let serverTmp = '';
  let chromeTmp = '';
  let impLog = '';
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const badHttp: Array<{ url: string; status: number }> = [];

  async function freshWorkbench(width = 1280, height = 800, dpr = 1, mobile = false): Promise<void> {
    await setViewport(cdp, width, height, dpr, mobile);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    const ready = (await evalJson(
      cdp,
      `
      for (let i = 0; i < 150; i++) {
        const btn = document.querySelector('#pane-topbar .imp-wb-topbar-right #imp-wb-feedback-btn');
        if (btn && !btn.hidden && btn.getBoundingClientRect().width > 0 && getComputedStyle(btn).visibility === 'visible') {
          return { ok: true, hasPreserveAttr: btn.hasAttribute('data-imp-preserve-overlays'), hasLegacyFab: Boolean(document.querySelector('#imp-wb-feedback-fab')) };
        }
        await new Promise((r) => setTimeout(r, 40));
      }
      return { ok: false, hasPreserveAttr: false, hasLegacyFab: false };
      `,
    )) as { ok: boolean; hasPreserveAttr: boolean; hasLegacyFab: boolean };
    assert.equal(ready.ok, true, 'workbench topbar feedback button did not mount');
    assert.equal(ready.hasPreserveAttr, true, 'server must serve updated workspace topbar.js (data-imp-preserve-overlays)');
    assert.equal(ready.hasLegacyFab, false, 'legacy floating feedback FAB must not mount');
  }

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (EXTERNAL_BASE_URL) {
      baseUrl = EXTERNAL_BASE_URL;
      const r = await fetch(`${baseUrl}/readyz`);
      assert.ok(r.ok, `IMP_BASE_URL ${baseUrl}/readyz returned ${r.status}`);
    } else {
      assert.ok(IMP_BIN, 'IMP_BIN required when IMP_REQUIRE_CDP=1');
      const port = await allocPort();
      baseUrl = `http://127.0.0.1:${port}`;
      serverTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fb-zoom-srv-'));
      const homeDir = join(serverTmp, 'home');
      const dataDir = join(serverTmp, 'data');
      mkdirSync(dataDir, {recursive: true});
      const cfgPath = join(serverTmp, 'config.toml');
      const cfgToml = [
        '# Serve workspace clients/web/ and packages/workbench/ via IMP_UI_ASSETS_ROOT while keeping first-party trust.',
        '[ui]',
        `frontend_dir = ${JSON.stringify(resolve(REPO_ROOT, 'clients', 'web'))}`,
        '',
      ].join('\n');
      writeFileSync(cfgPath, cfgToml, { encoding: 'utf8', mode: 0o600 });
      const childEnv: NodeJS.ProcessEnv = { ...process.env };
      for (const k of Object.keys(childEnv)) {
        if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete childEnv[k];
      }
      impProc = spawn(
        IMP_BIN,
        ['serve', 'ui', '--config', cfgPath, '--state', join(dataDir, 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-hot-reload'],
        {
          cwd: REPO_ROOT,
          env: {
            ...childEnv,
            HOME: homeDir,
            XDG_CONFIG_HOME: join(homeDir, '.config'),
            IMP_REPO_ROOT: REPO_ROOT,
            IMP_UI_ASSETS_ROOT: REPO_ROOT,
            IMP_STORE_NO_DAEMON: '1',
          },
          stdio: ['ignore', 'pipe', 'pipe'],
        },
      );
      impProc.stdout?.on('data', (c: Buffer) => { impLog += c.toString('utf8'); });
      impProc.stderr?.on('data', (c: Buffer) => { impLog += c.toString('utf8'); });
      await waitHttp(`${baseUrl}/`, impProc, () => impLog);
    }

    const cPort = await allocPort();
    chromeTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fb-zoom-chr-'));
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
    cdp.on('Runtime.exceptionThrown', (p) => pageErrors.push(JSON.stringify(p)));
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
    try { cdp?.close(); } catch { /* noop */ }
    for (const proc of [chromeProc, impProc]) {
      if (proc && proc.exitCode === null) {
        proc.kill('SIGKILL');
        await new Promise<void>((r) => proc.once('exit', () => r()));
      }
    }
    if (serverTmp) rmSync(serverTmp, { recursive: true, force: true });
    if (chromeTmp) rmSync(chromeTmp, { recursive: true, force: true });
  });

  it('1. preserves & captures open dialog, popover, menu, select, and omnibox popup; Escape closes only feedback modal', async () => {
    await freshWorkbench(1280, 800, 1, false);

    // (a) Native top-layer <imp-dialog> (showModal()) with vivid magenta sentinel box + focused input:
    //     fixed topbar feedback button stays anchored in .imp-wb-topbar-right (no DOM reparenting/popover
    //     promotion), while Ctrl+Shift+F captures the open modal and Escape closes only feedback.
    const dlgSentinel = (await evalJson(
      cdp,
      `
      await import('@imp/components/dialog.js');
      const d = document.createElement('imp-dialog');
      d.id = 'test-under-dialog';
      d.title = 'Underlying Modal';
      const box = document.createElement('div');
      box.id = 'test-under-sentinel';
      box.style.width = '180px';
      box.style.height = '120px';
      box.style.backgroundColor = 'rgb(255, 0, 200)';
      const inp = document.createElement('input');
      inp.id = 'test-under-input';
      inp.value = 'keep-me';
      d.append(box, inp);
      document.body.append(d);
      d.show();
      inp.focus();
      await new Promise((r) => setTimeout(r, 260));
      const r = box.getBoundingClientRect();
      return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
      `,
    )) as { cx: number; cy: number };

    const btnDuringDlg = await getTriggerCenter(cdp);
    assert.equal(btnDuringDlg.parentClass, 'imp-wb-topbar-right', 'fixed feedback button stays inside topbar while modal dialog is open');
    assert.equal(btnDuringDlg.hasPopover, false, 'fixed feedback button must not promote to a floating popover');

    await pressKey(cdp, 'F', 'KeyF', 70, 2 | 8);
    await waitFeedbackOpen(cdp, true);

    const underStillOpen = (await evalJson(
      cdp,
      `
      const d = document.querySelector('#test-under-dialog');
      return { open: Boolean(d?.open), nativeOpen: Boolean(d?.dialogElement?.open) };
      `,
    )) as { open: boolean; nativeOpen: boolean };
    assert.deepEqual(underStillOpen, { open: true, nativeOpen: true }, 'underlying <imp-dialog> must stay open');

    const dlgRgb = await sampleCapturedRgb(cdp, dlgSentinel.cx, dlgSentinel.cy);
    assert.ok(dlgRgb.r > 200 && dlgRgb.g < 60 && dlgRgb.b > 150, `captured PNG must include open modal sentinel, got ${JSON.stringify(dlgRgb)}`);

    await saveShot(cdp, 'overlay-dialog-captured.png');

    // Escape closes ONLY the topmost feedback modal, keeping underlying <imp-dialog> open & restoring focus inside it.
    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    const afterEscDlg = (await evalJson(
      cdp,
      `
      const d = document.querySelector('#test-under-dialog');
      const ae = document.activeElement;
      return { open: Boolean(d?.open), nativeOpen: Boolean(d?.dialogElement?.open), activeId: ae?.id || '', inside: Boolean(d?.contains(ae)) };
      `,
    )) as { open: boolean; nativeOpen: boolean; activeId: string; inside: boolean };
    assert.equal(afterEscDlg.open, true, 'Escape must NOT close underlying <imp-dialog>');
    assert.equal(afterEscDlg.nativeOpen, true, 'underlying native <dialog> must remain open after Escape');
    assert.equal(afterEscDlg.inside, true, `focus should return inside underlying dialog, got #${afterEscDlg.activeId}`);

    // Second Escape closes the underlying <imp-dialog> normally and leaves the topbar button clickable.
    await pressEscape(cdp);
    const dClosed = (await evalJson(
      cdp,
      `
      const d = document.querySelector('#test-under-dialog');
      for (let i = 0; i < 40; i++) {
        if (!d?.open) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      const closed = !d?.open;
      d?.remove();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return closed;
      `,
    )) as boolean;
    assert.equal(dClosed, true, 'second Escape closes underlying <imp-dialog>');
    assert.equal((await getTriggerCenter(cdp)).hitIsTrigger, true, 'topbar feedback button is clickable once modal closes');

    // (b) Open <imp-popover> with cyan sentinel: clicking fixed topbar feedback button keeps popover open & captured -> Escape keeps open.
    const popSentinel = (await evalJson(
      cdp,
      `
      await import('@imp/components/popover.js');
      const anc = document.createElement('button');
      anc.id = 'test-pop-anchor';
      anc.textContent = 'Open Pop';
      anc.style.position = 'fixed';
      anc.style.left = '120px';
      anc.style.top = '120px';
      const pop = document.createElement('imp-popover');
      pop.id = 'test-popover';
      pop.setAttribute('anchor', 'test-pop-anchor');
      const sw = document.createElement('div');
      sw.id = 'test-pop-sentinel';
      sw.style.width = '140px';
      sw.style.height = '90px';
      sw.style.backgroundColor = 'rgb(0, 210, 240)';
      pop.append(sw);
      document.body.append(anc, pop);
      anc.focus();
      pop.show();
      await new Promise((r) => setTimeout(r, 220));
      const r = sw.getBoundingClientRect();
      return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
      `,
    )) as { cx: number; cy: number };
    const btnOverPop = await getTriggerCenter(cdp);
    assert.equal(btnOverPop.hitIsTrigger, true, 'topbar feedback button must be hit-testable with open popover');
    await mouseClick(cdp, btnOverPop.x, btnOverPop.y);
    await waitFeedbackOpen(cdp, true);

    // Click inside the feedback modal summary input to prove [data-imp-preserve-overlays] also guards modal interactions.
    const sumPt = (await evalJson(
      cdp,
      `
      const r = document.querySelector('#workbench-feedback-dialog imp-input input').getBoundingClientRect();
      return { x: r.left + 20, y: r.top + r.height / 2 };
      `,
    )) as { x: number; y: number };
    await mouseClick(cdp, sumPt.x, sumPt.y);

    const popRgb = await sampleCapturedRgb(cdp, popSentinel.cx, popSentinel.cy);
    assert.ok(popRgb.r < 60 && popRgb.g > 160 && popRgb.b > 190, `captured PNG must include open popover sentinel, got ${JSON.stringify(popRgb)}`);
    assert.equal((await evalJson(cdp, 'return Boolean(document.querySelector("#test-popover")?.open);')) as boolean, true);
    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    assert.equal((await evalJson(cdp, 'return Boolean(document.querySelector("#test-popover")?.open);')) as boolean, true, 'Escape must keep popover open');

    // Trigger via feedback keyboard shortcut (Ctrl+Shift+F) while popover is open.
    await pressKey(cdp, 'F', 'KeyF', 70, 2 | 8);
    await waitFeedbackOpen(cdp, false);
    assert.equal((await evalJson(cdp, 'return Boolean(document.querySelector("#test-popover")?.open);')) as boolean, true, 'shortcut must keep popover open');
    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    assert.equal((await evalJson(cdp, 'return Boolean(document.querySelector("#test-popover")?.open);')) as boolean, true);
    await evalJson(cdp, 'document.querySelector("#test-popover")?.remove(); document.querySelector("#test-pop-anchor")?.remove();');

    // (c) Open <imp-select> and <imp-menu>.
    for (const kind of ['select', 'menu'] as const) {
      const opened = (await evalJson(
        cdp,
        kind === 'select'
          ? `
            await import('@imp/components/select.js');
            const sel = document.createElement('imp-select');
            sel.id = 'test-overlay-ctrl';
            sel.style.position = 'fixed';
            sel.style.left = '140px';
            sel.style.top = '140px';
            sel.options = [{ value: 'a', label: 'Alpha Option' }, { value: 'b', label: 'Beta Option' }];
            document.body.append(sel);
            sel.show();
            await new Promise((r) => setTimeout(r, 200));
            const pop = sel.querySelector(':popover-open');
            const r = pop.getBoundingClientRect();
            return { open: Boolean(sel.open && pop), cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
            `
          : `
            await import('@imp/components/menu.js');
            const anc = document.createElement('button');
            anc.id = 'test-menu-anc';
            anc.textContent = 'Menu';
            anc.style.position = 'fixed';
            anc.style.left = '140px';
            anc.style.top = '140px';
            const menu = document.createElement('imp-menu');
            menu.id = 'test-overlay-ctrl';
            menu.setAttribute('anchor', 'test-menu-anc');
            menu.items = [{ id: 'one', label: 'First Action' }, { id: 'two', label: 'Second Action' }];
            document.body.append(anc, menu);
            menu.show();
            await new Promise((r) => setTimeout(r, 200));
            const r = menu.getBoundingClientRect();
            return { open: Boolean(menu.open && menu.matches(':popover-open')), cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
            `,
      )) as { open: boolean; cx: number; cy: number };
      assert.equal(opened.open, true, `test ${kind} failed to open`);
      const fc = await getTriggerCenter(cdp);
      await mouseClick(cdp, fc.x, fc.y);
      await waitFeedbackOpen(cdp, false);
      assert.equal(
        (await evalJson(cdp, 'return Boolean(document.querySelector("#test-overlay-ctrl")?.open);')) as boolean,
        true,
        `<imp-${kind}> must stay open when opening feedback modal`,
      );
      await pressEscape(cdp);
      await waitFeedbackClosed(cdp);
      assert.equal(
        (await evalJson(cdp, 'return Boolean(document.querySelector("#test-overlay-ctrl")?.open);')) as boolean,
        true,
        `<imp-${kind}> must stay open after Escape closes feedback modal`,
      );
      await evalJson(cdp, 'document.querySelector("#test-overlay-ctrl")?.remove(); document.querySelector("#test-menu-anc")?.remove();');
    }

    // (d) Open <imp-omnibox> `/` and `@` suggestion popups: clicking feedback trigger keeps popup open, Escape closes only feedback modal.
    for (const trig of ['/', '@'] as const) {
      const omniOpened = (await evalJson(
        cdp,
        `
        const omni = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox') || document.querySelector('imp-omnibox');
        if (!omni) return { ok: false, info: 'no imp-omnibox' };
        if (${JSON.stringify(trig)} === '@' && !omni.providers.some((p) => p.trigger === '@')) {
          omni.providers = [...omni.providers, { id: 'test-mentions', trigger: '@', label: 'Agents', query: () => [{ id: 'lead', label: 'lead', description: 'Lead agent' }] }];
        }
        if (${JSON.stringify(trig)} === '/' && !omni.providers.some((p) => p.trigger === '/')) {
          omni.providers = [...omni.providers, { id: 'test-cmds', trigger: '/', label: 'Commands', query: () => [{ id: 'help', label: 'help', description: 'Show help' }] }];
        }
        omni.openAndFocus();
        omni.value = '';
        omni.openBrowse(${JSON.stringify(trig)});
        for (let i = 0; i < 40; i++) {
          if (omni.popupOpen && omni.querySelector(':popover-open')) return { ok: true, info: 'open' };
          await new Promise((r) => setTimeout(r, 25));
        }
        return { ok: false, info: JSON.stringify({ popupOpen: omni.popupOpen, hasPop: Boolean(omni.querySelector(':popover-open')), val: omni.value, provs: omni.providers.map((p) => p.trigger) }) };
        `,
      )) as { ok: boolean; info: string };
      assert.equal(omniOpened.ok, true, `omnibox '${trig}' popup should open: ${omniOpened.info}`);
      const fcOmni = await getTriggerCenter(cdp);
      await mouseClick(cdp, fcOmni.x, fcOmni.y);
      await waitFeedbackOpen(cdp, false);
      assert.equal(
        (await evalJson(cdp, 'const o = document.querySelector("imp-omnibox"); return Boolean(o?.popupOpen && o.querySelector(":popover-open"));')) as boolean,
        true,
        `omnibox '${trig}' popup must remain open while feedback modal is open`,
      );
      await pressEscape(cdp);
      await waitFeedbackClosed(cdp);
      assert.equal(
        (await evalJson(cdp, 'const o = document.querySelector("imp-omnibox"); return Boolean(o?.popupOpen && o.querySelector(":popover-open"));')) as boolean,
        true,
        `Escape must close feedback modal, not inert omnibox '${trig}' popup`,
      );
      // A second Escape (now that feedback modal is gone) dismisses the omnibox popup normally.
      await pressEscape(cdp);
      await evalJson(cdp, 'await new Promise((r) => setTimeout(r, 80));');
      assert.equal(
        (await evalJson(cdp, 'return Boolean(document.querySelector("imp-omnibox")?.popupOpen);')) as boolean,
        false,
        `second Escape should dismiss omnibox '${trig}' popup normally`,
      );
    }
  });

  it('2. fits 100% of screenshot with zero clipping/distortion and a single-line non-overflowing toolbar across 6 viewports', async () => {
    const viewports = [
      { name: '851x785', w: 851, h: 785, dpr: 2.44, mobile: true },
      { name: '600x800', w: 600, h: 800, dpr: 2, mobile: true },
      { name: '443x862', w: 443, h: 862, dpr: 2.44, mobile: true },
      { name: '375x812', w: 375, h: 812, dpr: 2, mobile: true },
      { name: '851x488', w: 851, h: 488, dpr: 2, mobile: true },
      { name: '1440x900', w: 1440, h: 900, dpr: 1, mobile: false },
    ] as const;

    for (const vp of viewports) {
      await freshWorkbench(vp.w, vp.h, vp.dpr, vp.mobile);
      // Place 4 vivid corner markers on the viewport to visually confirm all 4 corners fit in screenshots.
      await evalJson(
        cdp,
        `
        const corners = [
          ['0', 'auto', 'auto', '0', 'rgb(255,0,0)'],
          ['0', '0', 'auto', 'auto', 'rgb(0,180,0)'],
          ['auto', 'auto', '0', '0', 'rgb(0,90,255)'],
          ['auto', '0', '0', 'auto', 'rgb(255,160,0)'],
        ];
        for (const [t, r, b, l, bg] of corners) {
          const el = document.createElement('div');
          el.className = 'test-corner-mark';
          el.style.position = 'fixed';
          el.style.top = t; el.style.right = r; el.style.bottom = b; el.style.left = l;
          el.style.width = '18px'; el.style.height = '18px';
          el.style.backgroundColor = bg;
          el.style.pointerEvents = 'none';
          el.style.zIndex = '9999';
          document.body.append(el);
        }
        `,
      );
      const fc = await getTriggerCenter(cdp);
      await mouseClick(cdp, fc.x, fc.y);
      await waitFeedbackOpen(cdp, true);

      const m = (await evalJson(
        cdp,
        `
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const surf = dlg.dialogElement.getBoundingClientRect();
        const hdr = dlg.querySelector('.imp-dialog-chrome').getBoundingClientRect();
        const ftr = dlg.querySelector('.imp-wb-fb-footer').getBoundingClientRect();
        const formEl = dlg.querySelector('.imp-wb-fb-form');
        const form = formEl.getBoundingClientRect();
        const outer = dlg.querySelector('.imp-wb-fb-stage').getBoundingClientRect();
        const annot = dlg.querySelector('imp-canvas-annotator');
        const inner = annot.querySelector('[data-part="stage"]').getBoundingClientRect();
        const cv = annot.querySelector('[data-part="canvas"]').getBoundingClientRect();
        const inside = (a, b, tol = 1.5) =>
          a.left >= b.left - tol && a.top >= b.top - tol && a.right <= b.right + tol && a.bottom <= b.bottom + tol;
        const vpRect = { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight };
        const natRatio = annot.naturalWidth / annot.naturalHeight;
        const cvRatio = cv.width / cv.height;

        const wrap = dlg.querySelector('.imp-wb-fb-toolbar-wrap');
        const tools = dlg.querySelector('.imp-wb-fb-tools');
        const zoom = dlg.querySelector('.imp-wb-fb-zoom');
        const visBtns = (root) => [...root.querySelectorAll('imp-button, button')].filter((b) => b.getBoundingClientRect().width > 0);
        const rowsOf = (root) => new Set(visBtns(root).map((b) => Math.round(b.getBoundingClientRect().top / 2))).size;
        const isCoarse = matchMedia('(any-pointer: coarse)').matches;
        const minInline = window.innerWidth <= 440 ? 35.5 : 43.5;
        const wrapRect = wrap.getBoundingClientRect();
        const unlabeled = [];
        const smallTargets = [];
        const clipped = [];
        for (const b of visBtns(wrap)) {
          const lbl = (b.getAttribute('aria-label') || b.textContent || '').trim();
          if (!lbl) unlabeled.push(b.outerHTML.slice(0, 60));
          const br = b.getBoundingClientRect();
          const reqW = b.dataset.action === 'toggle-zoom' ? 43.5 : minInline;
          if (isCoarse && (br.width < reqW || br.height < 43.5)) {
            smallTargets.push(lbl + ':' + br.width.toFixed(1) + 'x' + br.height.toFixed(1));
          }
          if (!inside(br, wrapRect, 1)) clipped.push(lbl);
        }
        return {
          hdrInVp: inside(hdr, vpRect),
          ftrInVp: inside(ftr, vpRect),
          formScrollH: formEl.scrollHeight,
          formClientH: formEl.clientHeight,
          cvInInner: inside(cv, inner),
          cvInOuter: inside(cv, outer),
          cvInForm: inside(cv, form),
          cvInSurf: inside(cv, surf),
          aspectErr: Math.abs(cvRatio - natRatio) / natRatio,
          cvW: cv.width,
          cvH: cv.height,
          natW: annot.naturalWidth,
          natH: annot.naturalHeight,
          toolsOverflow: tools.scrollWidth - tools.clientWidth,
          toolsRows: rowsOf(tools),
          zoomOverflow: zoom.scrollWidth - zoom.clientWidth,
          zoomRows: rowsOf(zoom),
          wrapOverflow: wrap.scrollWidth - wrap.clientWidth,
          wrapRows: rowsOf(wrap),
          wrapBtnCount: visBtns(wrap).length,
          isCoarse,
          unlabeled,
          smallTargets,
          clipped,
          zoomText: (dlg.querySelector('.imp-wb-fb-zoom-label')?.textContent || '').trim(),
        };
        `,
      )) as {
        hdrInVp: boolean;
        ftrInVp: boolean;
        formScrollH: number;
        formClientH: number;
        cvInInner: boolean;
        cvInOuter: boolean;
        cvInForm: boolean;
        cvInSurf: boolean;
        aspectErr: number;
        cvW: number;
        cvH: number;
        natW: number;
        natH: number;
        toolsOverflow: number;
        toolsRows: number;
        zoomOverflow: number;
        zoomRows: number;
        wrapOverflow: number;
        wrapRows: number;
        wrapBtnCount: number;
        isCoarse: boolean;
        unlabeled: string[];
        smallTargets: string[];
        clipped: string[];
        zoomText: string;
      };

      await saveShot(cdp, `fit-${vp.name}.png`);
      if (vp.name === '443x862') {
        await evalJson(cdp, `
          document.documentElement.dataset.scheme = 'light';
          document.documentElement.style.colorScheme = 'light';
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        await saveShot(cdp, 'fit-443x862-light.png');
        await evalJson(cdp, `
          document.documentElement.dataset.scheme = 'dark';
          document.documentElement.style.colorScheme = 'dark';
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        await saveShot(cdp, 'fit-443x862-dark.png');
        const popOpen = (await evalJson(cdp, `
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const toggle = dlg.querySelector('[data-action="toggle-zoom"]');
          const pop = dlg.querySelector('.imp-wb-fb-zoom-popover');
          toggle.focus();
          toggle.click();
          for (let i = 0; i < 30; i++) {
            if (pop.dataset.state === 'open' && pop.getAnimations().length === 0) break;
            await new Promise((r) => setTimeout(r, 20));
          }
          const btns = [...pop.querySelectorAll('imp-button')];
          const small = btns.filter((b) => {
            const r = b.getBoundingClientRect();
            return r.width < 43.5 || r.height < 43.5;
          }).map((b) => b.getAttribute('aria-label'));
          const pr = pop.getBoundingClientRect();
          const cvr = dlg.querySelector('imp-canvas-annotator [data-part="canvas"]').getBoundingClientRect();
          const inVp = pr.left >= 0 && pr.right <= window.innerWidth && pr.top >= 0 && pr.bottom <= window.innerHeight;
          const clearsCanvasTop = pr.bottom <= cvr.top;
          const focusedInside = pop.contains(document.activeElement);
          dlg.querySelector('[data-action="zoom-in"]').click();
          const afterIn = {
            label: toggle.querySelector('.imp-wb-fb-zoom-toggle-label').textContent.trim(),
            active: toggle.dataset.active,
            aria: toggle.getAttribute('aria-label'),
          };
          dlg.querySelector('[data-action="pan"]').click();
          const afterPan = {
            iconShown: !toggle.querySelector('.imp-wb-fb-zoom-toggle-icon').hasAttribute('hidden'),
            labelHidden: toggle.querySelector('.imp-wb-fb-zoom-toggle-label').hidden,
            aria: toggle.getAttribute('aria-label'),
          };
          return {
            open: pop.open && pop.matches(':popover-open'),
            expanded: toggle.getAttribute('aria-expanded'),
            count: btns.length,
            small,
            inVp,
            clearsCanvasTop,
            popBottom: Math.round(pr.bottom),
            cvTop: Math.round(cvr.top),
            focusedInside,
            afterIn,
            afterPan,
          };
        `)) as {
          open: boolean;
          expanded: string | null;
          count: number;
          small: Array<string | null>;
          inVp: boolean;
          clearsCanvasTop: boolean;
          popBottom: number;
          cvTop: number;
          focusedInside: boolean;
          afterIn: { label: string; active: string; aria: string | null };
          afterPan: { iconShown: boolean; labelHidden: boolean; aria: string | null };
        };
        await saveShot(cdp, 'fit-443x862-dark-zoom-popover.png');
        assert.equal(popOpen.open, true, '443x862: zoom popover must open in top layer');
        assert.equal(popOpen.expanded, 'true', '443x862: zoom toggle aria-expanded');
        assert.equal(popOpen.count, 4, '443x862: popover exposes pan, zoom-out, reset, zoom-in');
        assert.deepEqual(popOpen.small, [], '443x862: popover buttons must stay >= 44x44px');
        assert.equal(popOpen.inVp, true, '443x862: zoom popover must stay inside viewport');
        assert.equal(
          popOpen.clearsCanvasTop,
          true,
          `443x862: zoom popover must not cover top of screenshot (popBottom=${popOpen.popBottom}, cvTop=${popOpen.cvTop})`,
        );
        assert.equal(popOpen.focusedInside, true, '443x862: opening zoom popover moves focus inside');
        assert.deepEqual(popOpen.afterIn, { label: '125%', active: 'true', aria: 'Zoom and pan (125%)' });
        assert.deepEqual(popOpen.afterPan, { iconShown: true, labelHidden: true, aria: 'Zoom and pan (125%, pan active)' });

        await evalJson(cdp, `
          const dlg = document.querySelector('#workbench-feedback-dialog');
          dlg.querySelector('[data-action="pan"]').click();
          dlg.querySelector('[data-action="zoom-reset"]').click();
        `);
        await pressEscape(cdp);
        const afterPopEsc = (await evalJson(cdp, `
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const toggle = dlg?.querySelector('[data-action="toggle-zoom"]');
          const pop = dlg?.querySelector('.imp-wb-fb-zoom-popover');
          for (let i = 0; i < 40; i++) {
            if (pop && !pop.open && !pop.matches(':popover-open')) break;
            await new Promise((r) => setTimeout(r, 20));
          }
          return {
            dlgOpen: Boolean(dlg?.open && dlg.dialogElement?.open),
            popOpen: Boolean(pop?.open || pop?.matches(':popover-open')),
            expanded: toggle?.getAttribute('aria-expanded'),
            active: toggle?.dataset.active,
            focusRestored: document.activeElement === toggle,
          };
        `)) as { dlgOpen: boolean; popOpen: boolean; expanded: string | null; active: string; focusRestored: boolean };
        assert.deepEqual(afterPopEsc, { dlgOpen: true, popOpen: false, expanded: 'false', active: 'false', focusRestored: true });
        // Keyboard Enter/Space and 2nd click toggle manual zoom popover on upgraded <imp-button> (task-fw-4f60ea782c3c85ed).
        await pressKey(cdp, 'Enter', 'Enter', 13);
        assert.equal(await evalJson(cdp, `return Boolean(document.querySelector('#workbench-feedback-dialog .imp-wb-fb-zoom-popover')?.open);`), true, 'Enter opens zoom popover');
        await evalJson(cdp, `document.querySelector('#workbench-feedback-dialog [data-action="toggle-zoom"]').focus();`);
        await pressKey(cdp, ' ', 'Space', 32);
        assert.equal(await evalJson(cdp, `return Boolean(document.querySelector('#workbench-feedback-dialog .imp-wb-fb-zoom-popover')?.open);`), false, 'Space closes zoom popover');
        // Re-open popover and resize across 52rem: popover closes and zoom controls return inline, then back.
        await evalJson(cdp, `document.querySelector('#workbench-feedback-dialog [data-action="toggle-zoom"]').click();`);
        await setViewport(cdp, 1024, 768, 1, false);
        const wideReflow = (await evalJson(cdp, `
          const dlg = document.querySelector('#workbench-feedback-dialog');
          return {
            popOpen: dlg.querySelector('.imp-wb-fb-zoom-popover').open,
            toggleHidden: dlg.querySelector('[data-action="toggle-zoom"]').hidden,
            inline: Boolean(dlg.querySelector('.imp-wb-fb-zoom > .imp-wb-fb-zoom-items')),
          };
        `)) as { popOpen: boolean; toggleHidden: boolean; inline: boolean };
        assert.deepEqual(wideReflow, { popOpen: false, toggleHidden: true, inline: true });
        await setViewport(cdp, 443, 862, 2.44, true);
        const narrowReflow = (await evalJson(cdp, `
          const dlg = document.querySelector('#workbench-feedback-dialog');
          return {
            toggleHidden: dlg.querySelector('[data-action="toggle-zoom"]').hidden,
            inPop: Boolean(dlg.querySelector('.imp-wb-fb-zoom-popover > .imp-wb-fb-zoom-items')),
          };
        `)) as { toggleHidden: boolean; inPop: boolean };
        assert.deepEqual(narrowReflow, { toggleHidden: false, inPop: true });
        // Full trusted-input round-trip on the <imp-button> zoom trigger (re-tap,
        // reopen, Escape, Enter + Escape, Space + Escape, aria-expanded, focus).
        const zoomRt = await auditOverlayRoundtrip(cdp, {
          label: 'feedback-zoom-toggle@m443',
          triggerSelector: '#workbench-feedback-dialog [data-action="toggle-zoom"]',
          overlaySelector: '#workbench-feedback-dialog .imp-wb-fb-zoom-popover[open]',
          modality: 'touch',
          retap: true,
          outsideTap: false,
          requireAriaExpanded: true,
        });
        assert.equal(zoomRt.ok, true, formatRoundtripReport(zoomRt));
        assert.equal(
          await evalJson(cdp, `return Boolean(document.querySelector('#workbench-feedback-dialog')?.open);`),
          true,
          'zoom popover round-trip must keep parent feedback dialog open',
        );
        await pressEscape(cdp);
        await waitFeedbackClosed(cdp);
      }

      assert.equal(m.hdrInVp, true, `${vp.name}: modal header must stay in viewport`);
      assert.equal(m.ftrInVp, true, `${vp.name}: modal footer must stay in viewport`);
      assert.ok(m.formScrollH <= m.formClientH + 1, `${vp.name}: form should not clip/scroll screenshot (${m.formScrollH} > ${m.formClientH})`);
      assert.equal(m.cvInInner && m.cvInOuter && m.cvInForm && m.cvInSurf, true, `${vp.name}: all 4 canvas corners must be visible (${JSON.stringify(m)})`);
      assert.ok(m.cvW >= 80 && m.cvH >= 80, `${vp.name}: canvas preview too small (${m.cvW}x${m.cvH})`);
      assert.ok(m.aspectErr < 0.015, `${vp.name}: aspect ratio distortion ${m.aspectErr}`);
      assert.ok(m.toolsOverflow <= 1, `${vp.name}: .imp-wb-fb-tools overflow ${m.toolsOverflow}px`);
      assert.equal(m.toolsRows, 1, `${vp.name}: .imp-wb-fb-tools must be 1 row`);
      assert.ok(m.zoomOverflow <= 1, `${vp.name}: .imp-wb-fb-zoom overflow ${m.zoomOverflow}px`);
      assert.equal(m.zoomRows, 1, `${vp.name}: .imp-wb-fb-zoom must be 1 row`);
      assert.ok(m.wrapOverflow <= 1, `${vp.name}: .imp-wb-fb-toolbar-wrap overflow ${m.wrapOverflow}px`);
      assert.equal(m.wrapRows, 1, `${vp.name}: .imp-wb-fb-toolbar-wrap must fit on 1 single row`);
      assert.equal(m.wrapBtnCount, vp.w >= 832 ? 14 : 8, `${vp.name}: expected inline toolbar control count`);
      assert.deepEqual(m.clipped, [], `${vp.name}: clipped toolbar controls`);
      assert.deepEqual(m.unlabeled, [], `${vp.name}: unlabeled toolbar controls`);
      assert.deepEqual(m.smallTargets, [], `${vp.name}: coarse touch targets below floor`);
      assert.equal(m.zoomText, '100%', `${vp.name}: initial zoom readout`);
    }

    // Mobile virtual-keyboard-open floor (390x844 shrunk to 450px visualViewport): form stays scrollable.
    await freshWorkbench(390, 844, 2, true);
    const vkFab = await getTriggerCenter(cdp);
    await mouseClick(cdp, vkFab.x, vkFab.y);
    await waitFeedbackOpen(cdp, true);
    const vkScroll = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      dlg.dialogElement.style.setProperty('--_dlg-vv-h', '450px');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const form = dlg.querySelector('.imp-wb-fb-form');
      return { scrollH: form.scrollHeight, clientH: form.clientHeight };
      `,
    )) as { scrollH: number; clientH: number };
    assert.ok(vkScroll.scrollH > vkScroll.clientH + 20, `VK-open form must stay scrollable (${vkScroll.scrollH} vs ${vkScroll.clientH})`);
  });

  it('3. supports zoom/pan controls, clamping, cursor-centered wheel, and <=1.5px annotation accuracy at 2.5x + dpr=2.44', async () => {
    await freshWorkbench(851, 785, 2.44, false);
    // Paint a clean light backdrop so drawn ink/redact pixels are unambiguous in the exported PNG.
    await evalJson(
      cdp,
      `
      const bg = document.createElement('div');
      bg.id = 'test-white-canvas-bg';
      bg.style.position = 'fixed';
      bg.style.inset = '0';
      bg.style.backgroundColor = 'rgb(245, 245, 245)';
      bg.style.pointerEvents = 'none';
      bg.style.zIndex = '5';
      document.body.append(bg);
      `,
    );

    const fc = await getTriggerCenter(cdp);
    await mouseClick(cdp, fc.x, fc.y);
    await waitFeedbackOpen(cdp, true);

    // Initial disabled states + shortcuts must NOT trigger while typing inside Summary input.
    const initState = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const outDis = dlg.querySelector('[data-action="zoom-out"]').disabled;
      const resetDis = dlg.querySelector('[data-action="zoom-reset"]').disabled;
      const inDis = dlg.querySelector('[data-action="zoom-in"]').disabled;
      const inp = dlg.querySelector('imp-input input');
      inp.focus();
      for (const k of ['+', '=', '-', '0', 'h']) {
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
      }
      return {
        outDis,
        resetDis,
        inDis,
        zoomAfterTyping: dlg.querySelector('.imp-wb-fb-stage').dataset.zoom,
        val: inp.value,
      };
      `,
    )) as { outDis: boolean; resetDis: boolean; inDis: boolean; zoomAfterTyping: string; val: string };
    assert.equal(initState.outDis, true);
    assert.equal(initState.resetDis, true);
    assert.equal(initState.inDis, false);
    assert.equal(initState.zoomAfterTyping, '1');

    // Cursor-centered wheel zoom (zoom to 2.5x first so image fills stage, then zoom 2.5x -> ~3.3x at off-center cursor).
    const wheelCheck = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const stage = dlg.querySelector('.imp-wb-fb-stage');
      const annot = dlg.querySelector('imp-canvas-annotator');
      const cv = annot.querySelector('[data-part="canvas"]');
      const st = annot.querySelector('[data-part="stage"]');
      const sr = st.getBoundingClientRect();
      const cx = sr.left + sr.width / 2;
      const cy = sr.top + sr.height / 2;

      // Zoom in until canvas exceeds stage in both axes.
      for (let i = 0; i < 6; i++) {
        stage.dispatchEvent(new WheelEvent('wheel', { deltaY: -100, clientX: cx, clientY: cy, bubbles: true, cancelable: true }));
      }
      const fx = cx + 45;
      const fy = cy - 30;
      const r0 = cv.getBoundingClientRect();
      const u0 = (fx - r0.left) / r0.width;
      const v0 = (fy - r0.top) / r0.height;
      stage.dispatchEvent(new WheelEvent('wheel', { deltaY: -80, clientX: fx, clientY: fy, bubbles: true, cancelable: true }));
      const r1 = cv.getBoundingClientRect();
      const px1 = r1.left + u0 * r1.width;
      const py1 = r1.top + v0 * r1.height;
      const driftCss = Math.hypot(px1 - fx, py1 - fy);

      // Clamp to 5x max.
      for (let i = 0; i < 20; i++) {
        stage.dispatchEvent(new WheelEvent('wheel', { deltaY: -200, clientX: cx, clientY: cy, bubbles: true, cancelable: true }));
      }
      const maxZoom = Number(stage.dataset.zoom);
      const maxInDis = dlg.querySelector('[data-action="zoom-in"]').disabled;

      // Clamp back to 1x min with zero pan.
      for (let i = 0; i < 25; i++) {
        stage.dispatchEvent(new WheelEvent('wheel', { deltaY: 200, clientX: cx, clientY: cy, bubbles: true, cancelable: true }));
      }
      return {
        driftCss,
        maxZoom,
        maxInDis,
        minZoom: Number(stage.dataset.zoom),
        minPanX: Number(stage.dataset.panX),
        minPanY: Number(stage.dataset.panY),
      };
      `,
    )) as { driftCss: number; maxZoom: number; maxInDis: boolean; minZoom: number; minPanX: number; minPanY: number };
    assert.ok(wheelCheck.driftCss <= 1.5, `cursor-centered wheel zoom drifted ${wheelCheck.driftCss}px`);
    assert.equal(wheelCheck.maxZoom, 5);
    assert.equal(wheelCheck.maxInDis, true);
    assert.equal(wheelCheck.minZoom, 1);
    assert.equal(wheelCheck.minPanX, 0);
    assert.equal(wheelCheck.minPanY, 0);

    // Zoom to exact 2.5x using ctrlKey wheel (factor = exp(-dy * 0.01); dy = -Math.log(2.5) / 0.01 ≈ -91.629).
    const stageCenter = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const stage = dlg.querySelector('.imp-wb-fb-stage');
      const st = dlg.querySelector('imp-canvas-annotator [data-part="stage"]');
      const sr = st.getBoundingClientRect();
      const cx = sr.left + sr.width / 2;
      const cy = sr.top + sr.height / 2;
      stage.dispatchEvent(new WheelEvent('wheel', { deltaY: -Math.log(2.5) / 0.01, ctrlKey: true, clientX: cx, clientY: cy, bubbles: true, cancelable: true }));
      return { cx, cy, zoom: Number(stage.dataset.zoom), label: dlg.querySelector('.imp-wb-fb-zoom-label').textContent.trim() };
      `,
    )) as { cx: number; cy: number; zoom: number; label: string };
    assert.ok(Math.abs(stageCenter.zoom - 2.5) < 0.02, `expected 2.5x zoom, got ${stageCenter.zoom}`);
    assert.equal(stageCenter.label, '250%');

    // Pan via Pan button, Space+drag, and middle-drag; verify bounds clamp and 0 stray strokes.
    await evalJson(cdp, 'document.querySelector("#workbench-feedback-dialog [data-action=\\"pan\\"]").click();');
    await mouseDrag(cdp, stageCenter.cx, stageCenter.cy, stageCenter.cx + 400, stageCenter.cy + 400, 'left', 4);
    const clampedPan = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const stage = dlg.querySelector('.imp-wb-fb-stage');
      const annot = dlg.querySelector('imp-canvas-annotator');
      const sr = annot.querySelector('[data-part="stage"]').getBoundingClientRect();
      const cr = annot.querySelector('[data-part="canvas"]').getBoundingClientRect();
      const okX = cr.width >= sr.width ? (cr.left <= sr.left + 1 && cr.right >= sr.right - 1) : Math.abs((cr.left + cr.right) / 2 - (sr.left + sr.right) / 2) <= 1;
      const okY = cr.height >= sr.height ? (cr.top <= sr.top + 1 && cr.bottom >= sr.bottom - 1) : Math.abs((cr.top + cr.bottom) / 2 - (sr.top + sr.bottom) / 2) <= 1;
      return { panX: Number(stage.dataset.panX), panY: Number(stage.dataset.panY), clampedOk: okX && okY, count: annot.annotations.length };
      `,
    )) as { panX: number; panY: number; clampedOk: boolean; count: number };
    assert.equal(clampedPan.clampedOk, true, 'pan must stay clamped to stage/image bounds');
    assert.ok(clampedPan.panY > 20, `expected positive panY after dragging down, got ${clampedPan.panY}`);
    assert.equal(clampedPan.count, 0, 'pan mode must not draw strokes');

    // Switch back to box, test Space+drag and middle-drag.
    await evalJson(cdp, `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      dlg.querySelector('[data-tool="box"]').click();
      dlg.querySelector('imp-canvas-annotator [data-part="canvas"]').focus();
    `);
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: ' ', code: 'Space', windowsVirtualKeyCode: 32 });
    await mouseDrag(cdp, stageCenter.cx, stageCenter.cy, stageCenter.cx - 35, stageCenter.cy - 45, 'left', 3);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', windowsVirtualKeyCode: 32 });
    const afterSpace = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      return { panY: Number(dlg.querySelector('.imp-wb-fb-stage').dataset.panY), count: dlg.querySelector('imp-canvas-annotator').annotations.length };
      `,
    )) as { panY: number; count: number };
    assert.ok(afterSpace.panY < clampedPan.panY - 20, `Space+drag should pan up (${afterSpace.panY} vs ${clampedPan.panY})`);
    assert.equal(afterSpace.count, 0, 'Space+drag must not draw strokes');

    await mouseDrag(cdp, stageCenter.cx, stageCenter.cy, stageCenter.cx - 25, stageCenter.cy - 30, 'middle', 3);
    const afterMid = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const st = dlg.querySelector('.imp-wb-fb-stage');
      return { panX: Number(st.dataset.panX), panY: Number(st.dataset.panY), count: dlg.querySelector('imp-canvas-annotator').annotations.length };
      `,
    )) as { panX: number; panY: number; count: number };
    assert.ok(afterMid.panY < afterSpace.panY - 15, `middle-drag should pan up (${afterMid.panY} vs ${afterSpace.panY})`);
    assert.equal(afterMid.count, 0, 'middle-drag must not draw strokes');
    assert.ok(Math.abs(afterMid.panX) > 1 || Math.abs(afterMid.panY) > 1, 'pan offset must be non-zero for accuracy check');

    // Draw box, arrow, pen, and redact at 2.5x zoom + non-zero pan + dpr=2.44 and check <= 1.5px image-pixel accuracy!
    const toExpectedImgPt = async (vx: number, vy: number): Promise<[number, number]> =>
      (await evalJson(
        cdp,
        `
        const annot = document.querySelector('#workbench-feedback-dialog imp-canvas-annotator');
        const r = annot.querySelector('[data-part="canvas"]').getBoundingClientRect();
        return [((${vx} - r.left) / r.width) * annot.naturalWidth, ((${vy} - r.top) / r.height) * annot.naturalHeight];
        `,
      )) as [number, number];

    const cx = Math.round(stageCenter.cx);
    const cy = Math.round(stageCenter.cy);
    const strokes = [
      { tool: 'box', x0: cx - 110, y0: cy - 60, x1: cx - 40, y1: cy - 10 },
      { tool: 'arrow', x0: cx + 10, y0: cy - 60, x1: cx + 90, y1: cy - 10 },
      { tool: 'pen', x0: cx - 110, y0: cy + 25, x1: cx - 40, y1: cy + 65 },
      { tool: 'redact', x0: cx + 10, y0: cy + 20, x1: cx + 90, y1: cy + 65 },
    ] as const;

    const expected: Array<{ tool: string; p0: [number, number]; p1: [number, number] }> = [];
    for (const s of strokes) {
      await evalJson(cdp, `document.querySelector('#workbench-feedback-dialog [data-tool="${s.tool}"]').click();`);
      const p0 = await toExpectedImgPt(s.x0, s.y0);
      const p1 = await toExpectedImgPt(s.x1, s.y1);
      expected.push({ tool: s.tool, p0, p1 });
      await mouseDrag(cdp, s.x0, s.y0, s.x1, s.y1, 'left', 5);
    }

    const recorded = (await evalJson(
      cdp,
      'return document.querySelector("#workbench-feedback-dialog imp-canvas-annotator").annotations;',
    )) as Array<Record<string, unknown>>;
    assert.equal(recorded.length, 4, 'all 4 annotation strokes must be recorded');

    const box = recorded[0]!;
    assert.ok(Math.abs(Number(box['x']) - expected[0]!.p0[0]) <= 1.5, `box.x err: ${box['x']} vs ${expected[0]!.p0[0]}`);
    assert.ok(Math.abs(Number(box['y']) - expected[0]!.p0[1]) <= 1.5, `box.y err: ${box['y']} vs ${expected[0]!.p0[1]}`);
    assert.ok(Math.abs(Number(box['x']) + Number(box['w']) - expected[0]!.p1[0]) <= 1.5, 'box.x2 err');
    assert.ok(Math.abs(Number(box['y']) + Number(box['h']) - expected[0]!.p1[1]) <= 1.5, 'box.y2 err');

    const arrow = recorded[1]!;
    assert.ok(Math.abs(Number(arrow['x1']) - expected[1]!.p0[0]) <= 1.5, 'arrow.x1 err');
    assert.ok(Math.abs(Number(arrow['y1']) - expected[1]!.p0[1]) <= 1.5, 'arrow.y1 err');
    assert.ok(Math.abs(Number(arrow['x2']) - expected[1]!.p1[0]) <= 1.5, 'arrow.x2 err');
    assert.ok(Math.abs(Number(arrow['y2']) - expected[1]!.p1[1]) <= 1.5, 'arrow.y2 err');

    const penPts = recorded[2]!['points'] as Array<[number, number]>;
    assert.ok(Math.abs(penPts[0]![0] - expected[2]!.p0[0]) <= 1.5, 'pen start x err');
    assert.ok(Math.abs(penPts[0]![1] - expected[2]!.p0[1]) <= 1.5, 'pen start y err');
    assert.ok(Math.abs(penPts[penPts.length - 1]![0] - expected[2]!.p1[0]) <= 1.5, 'pen end x err');
    assert.ok(Math.abs(penPts[penPts.length - 1]![1] - expected[2]!.p1[1]) <= 1.5, 'pen end y err');

    const redact = recorded[3]!;
    assert.ok(Math.abs(Number(redact['x']) - expected[3]!.p0[0]) <= 1.5, 'redact.x err');
    assert.ok(Math.abs(Number(redact['y']) - expected[3]!.p0[1]) <= 1.5, 'redact.y err');
    assert.ok(Math.abs(Number(redact['x']) + Number(redact['w']) - expected[3]!.p1[0]) <= 1.5, 'redact.x2 err');
    assert.ok(Math.abs(Number(redact['y']) + Number(redact['h']) - expected[3]!.p1[1]) <= 1.5, 'redact.y2 err');

    // Verify exported flattened PNG matches the exact drawn box edge & redact fill (and outside stays light).
    const pngCheck = (await evalJson(
      cdp,
      `
      const annot = document.querySelector('#workbench-feedback-dialog imp-canvas-annotator');
      const blob = await annot.exportBlob('image/png');
      const bmp = await createImageBitmap(blob);
      const cv = document.createElement('canvas');
      cv.width = bmp.width; cv.height = bmp.height;
      const ctx = cv.getContext('2d');
      ctx.drawImage(bmp, 0, 0);
      const sx = bmp.width / annot.naturalWidth;
      const sy = bmp.height / annot.naturalHeight;
      const px = (ix, iy) => ctx.getImageData(Math.round(ix * sx), Math.round(iy * sy), 1, 1).data;
      const b = px(${(expected[0]!.p0[0] + expected[0]!.p1[0]) / 2}, ${expected[0]!.p0[1]});
      const r = px(${(expected[3]!.p0[0] + expected[3]!.p1[0]) / 2}, ${(expected[3]!.p0[1] + expected[3]!.p1[1]) / 2});
      const o = px(${expected[3]!.p0[0] - 25}, ${(expected[3]!.p0[1] + expected[3]!.p1[1]) / 2});
      const liveCv = annot.querySelector('[data-part="canvas"]');
      const lctx = liveCv.getContext('2d');
      const lr = lctx.getImageData(
        Math.round(${(expected[3]!.p0[0] + expected[3]!.p1[0]) / 2} * (liveCv.width / annot.naturalWidth)),
        Math.round(${(expected[3]!.p0[1] + expected[3]!.p1[1]) / 2} * (liveCv.height / annot.naturalHeight)),
        1, 1,
      ).data;
      return {
        boxEdgeChanged: Math.abs(b[0] - 245) + Math.abs(b[1] - 245) + Math.abs(b[2] - 245) > 60,
        // Default terminal-one-dark dark --imp-bg redact fill is #21252b (rgb(33, 37, 43)).
        redactDark: r[0] < 48 && r[1] < 48 && r[2] < 48,
        outsideLight: o[0] > 220 && o[1] > 220 && o[2] > 220,
        liveRedactDark: lr[0] < 48 && lr[1] < 48 && lr[2] < 48,
      };
      `,
    )) as { boxEdgeChanged: boolean; redactDark: boolean; outsideLight: boolean; liveRedactDark: boolean };
    assert.deepEqual(pngCheck, { boxEdgeChanged: true, redactDark: true, outsideLight: true, liveRedactDark: true });

    await saveShot(cdp, 'zoomed-851x785.png');

    // Switching Pan <-> Draw preserves strokes; Undo & Clear work; Reset / Retake / Remove reset zoom/pan to 1x (0, 0).
    const historyAndReset = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const stage = dlg.querySelector('.imp-wb-fb-stage');
      const annot = dlg.querySelector('imp-canvas-annotator');
      dlg.querySelector('[data-action="pan"]').click();
      dlg.querySelector('[data-tool="box"]').click();
      const afterPanToggle = annot.annotations.length;
      dlg.querySelector('[data-action="undo"]').click();
      const afterUndo = annot.annotations.length;
      dlg.querySelector('[data-action="clear"]').click();
      const afterClear = annot.annotations.length;

      dlg.querySelector('[data-action="zoom-reset"]').click();
      const afterReset = [stage.dataset.zoom, stage.dataset.panX, stage.dataset.panY];

      // Zoom in again, then Retake -> must reset to 1x (0, 0).
      dlg.querySelector('[data-action="zoom-in"]').click();
      dlg.querySelector('[data-action="zoom-in"]').click();
      dlg.querySelector('[data-action="retake"]').click();
      for (let i = 0; i < 100; i++) {
        if (stage.dataset.zoom === '1' && !dlg.dataset.capturing) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      await new Promise((r) => setTimeout(r, 120));
      const afterRetake = [stage.dataset.zoom, stage.dataset.panX, stage.dataset.panY];

      // Zoom in + enable pan mode, then Remove -> must reset zoom and clear panMode.
      dlg.querySelector('[data-action="zoom-in"]').click();
      dlg.querySelector('[data-action="pan"]').click();
      dlg.querySelector('[data-action="remove-screenshot"]').click();
      const afterRemove = { zoom: stage.dataset.zoom, panMode: stage.dataset.panMode || '' };
      return { afterPanToggle, afterUndo, afterClear, afterReset, afterRetake, afterRemove };
      `,
    )) as {
      afterPanToggle: number;
      afterUndo: number;
      afterClear: number;
      afterReset: string[];
      afterRetake: string[];
      afterRemove: { zoom: string; panMode: string };
    };
    assert.equal(historyAndReset.afterPanToggle, 4);
    assert.equal(historyAndReset.afterUndo, 3);
    assert.equal(historyAndReset.afterClear, 0);
    assert.deepEqual(historyAndReset.afterReset, ['1', '0', '0']);
    assert.deepEqual(historyAndReset.afterRetake, ['1', '0', '0']);
    assert.deepEqual(historyAndReset.afterRemove, { zoom: '1', panMode: '' });

    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
  });

  it('4. handles 2-finger touch pinch/pan (aborting 1st-finger draft stroke) and keeps mobile topbar feedback button fixed', async () => {
    for (const vp of [
      { w: 375, h: 812, dpr: 2 },
      { w: 851, h: 785, dpr: 2.44 },
    ]) {
      await freshWorkbench(vp.w, vp.h, vp.dpr, true);
      const fc = await getTriggerCenter(cdp);
      await mouseClick(cdp, fc.x, fc.y);
      await waitFeedbackOpen(cdp, true);

      const pinchRes = (await evalJson(
        cdp,
        `
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const stage = dlg.querySelector('.imp-wb-fb-stage');
        const annot = dlg.querySelector('imp-canvas-annotator');
        const cv = annot.querySelector('[data-part="canvas"]');
        dlg.querySelector('[data-tool="pen"]').click();
        const r = cv.getBoundingClientRect();
        const cx = r.left + r.width / 2;
        const cy = r.top + r.height / 2;
        const fire = (type, id, x, y) =>
          cv.dispatchEvent(new PointerEvent(type, { pointerId: id, pointerType: 'touch', isPrimary: id === 11, clientX: x, clientY: y, buttons: type === 'pointerup' ? 0 : 1, bubbles: true, cancelable: true }));

        // Finger 1 starts a slight draft stroke, then finger 2 lands -> pinch-out + translate midpoint down.
        fire('pointerdown', 11, cx - 20, cy);
        fire('pointermove', 11, cx - 24, cy + 4);
        fire('pointerdown', 12, cx + 20, cy);
        fire('pointermove', 11, cx - 55, cy + 25);
        fire('pointermove', 12, cx + 55, cy + 25);
        const zoomed = Number(stage.dataset.zoom);
        const pannedY = Number(stage.dataset.panY);
        // Lift finger 2, move finger 1 (must stay suppressed!), lift finger 1.
        fire('pointerup', 12, cx + 55, cy + 25);
        fire('pointermove', 11, cx - 10, cy + 50);
        fire('pointerup', 11, cx - 10, cy + 50);
        const strokesAfterPinch = annot.annotations.length;

        // Pinch back in past 1x -> clamps cleanly to 1x (0, 0).
        fire('pointerdown', 21, cx - 70, cy);
        fire('pointerdown', 22, cx + 70, cy);
        fire('pointermove', 21, cx - 12, cy);
        fire('pointermove', 22, cx + 12, cy);
        fire('pointerup', 21, cx - 12, cy);
        fire('pointerup', 22, cx + 12, cy);
        const resetZoom = Number(stage.dataset.zoom);
        const resetPanX = Number(stage.dataset.panX);
        const resetPanY = Number(stage.dataset.panY);

        // Subsequent single-finger touch draws normally.
        fire('pointerdown', 31, cx - 20, cy - 10);
        fire('pointermove', 31, cx + 20, cy + 15);
        fire('pointerup', 31, cx + 20, cy + 15);
        const strokesAfterSingle = annot.annotations.length;

        // Letterbox touch (outside <canvas>) that slides off stage and lifts/cancels outside stage
        // must NOT leak in activeTouches or wedge the next 1-finger touch into a phantom pinch-zoom.
        const sr = stage.getBoundingClientRect();
        const outer = dlg.querySelector('.imp-wb-fb-actions') || dlg;
        const or = outer.getBoundingClientRect();
        const lx = sr.left + 4;
        const ly = sr.top + sr.height / 2;
        const letterboxTarget = lx < r.left - 1 ? stage : annot.querySelector('[data-part="stage"]');
        letterboxTarget.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 41, pointerType: 'touch', isPrimary: true, clientX: lx, clientY: ly, buttons: 1, bubbles: true, cancelable: true }));
        outer.dispatchEvent(new PointerEvent('pointermove', { pointerId: 41, pointerType: 'touch', isPrimary: true, clientX: or.left + 10, clientY: or.top + 10, buttons: 1, bubbles: true, cancelable: true }));
        outer.dispatchEvent(new PointerEvent('pointerup', { pointerId: 41, pointerType: 'touch', isPrimary: true, clientX: or.left + 10, clientY: or.top + 10, buttons: 0, bubbles: true, cancelable: true }));
        letterboxTarget.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 42, pointerType: 'touch', isPrimary: true, clientX: lx, clientY: ly, buttons: 1, bubbles: true, cancelable: true }));
        outer.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 42, pointerType: 'touch', isPrimary: true, clientX: or.left + 10, clientY: or.top + 10, buttons: 0, bubbles: true, cancelable: false }));

        fire('pointerdown', 43, cx - 15, cy + 10);
        fire('pointermove', 43, cx + 25, cy - 15);
        fire('pointerup', 43, cx + 25, cy - 15);
        return {
          zoomed,
          pannedY,
          strokesAfterPinch,
          resetZoom,
          resetPanX,
          resetPanY,
          strokesAfterSingle,
          zoomAfterLetterbox: Number(stage.dataset.zoom),
          panningAfterLetterbox: Boolean(stage.dataset.panning),
          strokesAfterLetterbox: annot.annotations.length,
        };
        `,
      )) as {
        zoomed: number;
        pannedY: number;
        strokesAfterPinch: number;
        resetZoom: number;
        resetPanX: number;
        resetPanY: number;
        strokesAfterSingle: number;
        zoomAfterLetterbox: number;
        panningAfterLetterbox: boolean;
        strokesAfterLetterbox: number;
      };
      assert.ok(pinchRes.zoomed > 2.0, `${vp.w}x${vp.h}: pinch should zoom in, got ${pinchRes.zoomed}`);
      assert.ok(pinchRes.pannedY > 5, `${vp.w}x${vp.h}: 2-finger pinch should pan midpoint, got ${pinchRes.pannedY}`);
      assert.equal(pinchRes.strokesAfterPinch, 0, `${vp.w}x${vp.h}: pinch must abort stray 1st-finger stroke`);
      assert.equal(pinchRes.resetZoom, 1, `${vp.w}x${vp.h}: pinch-in must clamp to 1x`);
      assert.equal(pinchRes.resetPanX, 0);
      assert.equal(pinchRes.resetPanY, 0);
      assert.equal(pinchRes.strokesAfterSingle, 1, `${vp.w}x${vp.h}: single-finger touch must draw after pinch ends`);
      assert.equal(pinchRes.zoomAfterLetterbox, 1, `${vp.w}x${vp.h}: letterbox touch lifting outside stage must not trigger phantom pinch`);
      assert.equal(pinchRes.panningAfterLetterbox, false, `${vp.w}x${vp.h}: stage must not stay stuck in panning state`);
      assert.equal(pinchRes.strokesAfterLetterbox, 2, `${vp.w}x${vp.h}: 1-finger touch must draw after letterbox touch lifts outside stage`);

      await pressEscape(cdp);
      await waitFeedbackClosed(cdp);
    }

    // Mobile touch-drag on the fixed topbar feedback button does not move it or set legacy drag attrs.
    await freshWorkbench(375, 812, 2, true);
    const fixedRes = (await evalJson(
      cdp,
      `
      const btn = document.querySelector('#imp-wb-feedback-btn');
      const r0 = btn.getBoundingClientRect();
      const x = r0.left + r0.width / 2;
      const y = r0.top + r0.height / 2;
      btn.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'touch', clientX: x, clientY: y, buttons: 1, bubbles: true, cancelable: true }));
      btn.dispatchEvent(new PointerEvent('pointermove', { pointerId: 1, pointerType: 'touch', clientX: x - 40, clientY: y + 30, buttons: 1, bubbles: true, cancelable: true }));
      btn.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, pointerType: 'touch', clientX: x - 40, clientY: y + 30, buttons: 0, bubbles: true, cancelable: true }));
      const r1 = btn.getBoundingClientRect();
      return {
        dx: Math.abs(r1.left - r0.left),
        dy: Math.abs(r1.top - r0.top),
        w: r1.width,
        h: r1.height,
        touchAnim: btn.getAttribute('data-touch-anim'),
        dragging: btn.getAttribute('data-dragging'),
      };
      `,
    )) as { dx: number; dy: number; w: number; h: number; touchAnim: string | null; dragging: string | null };
    assert.ok(fixedRes.dx < 0.5 && fixedRes.dy < 0.5, 'mobile feedback button must stay fixed on touch drag');
    assert.ok(fixedRes.w >= 44 && fixedRes.h >= 44, `mobile feedback button must be >= 44px, got ${fixedRes.w}x${fixedRes.h}`);
    assert.equal(fixedRes.touchAnim, null);
    assert.equal(fixedRes.dragging, null);
  });

  it('5. stays interactive over <imp-confirm-gate>, captures <imp-drawer>/<imp-sheet> via shortcut without floating topbar button, and skips inert <imp-tooltip> Escape', async () => {
    // Clear persisted omnibox draft (test 1) before loading.
    await cdp.send('Page.navigate', { url: 'about:blank' });
    await cdp.send('Storage.clearDataForOrigin', { origin: baseUrl, storageTypes: 'local_storage,indexeddb' });
    await freshWorkbench(1280, 800, 1, false);
    await evalJson(
      cdp,
      `
      const omni = document.querySelector('imp-omnibox');
      if (omni) {
        omni.value = '';
        omni.closePopup?.();
        const pop = omni.querySelector('.imp-omnibox-popup:popover-open');
        if (pop) { try { pop.hidePopover(); } catch {} }
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `,
    );

    // (a) Open <imp-confirm-gate> (layer: 'confirm', rank 6): Feedback must NOT open author-inert,
    // must trap Tab & accept input, and Escape must close ONLY Feedback and restore focus inside confirm-gate.
    await evalJson(
      cdp,
      `
      await import('@imp/components/confirm_gate.js');
      const cg = document.createElement('imp-confirm-gate');
      cg.id = 'test-confirm-gate';
      cg.title = 'Delete workspace?';
      cg.description = 'This action cannot be undone.';
      cg.confirmLabel = 'Delete';
      cg.tone = 'danger';
      document.body.append(cg);
      cg.open = true;
      await new Promise((r) => setTimeout(r, 220));
      `,
    );
    const btnDuringCg = await getTriggerCenter(cdp);
    assert.equal(btnDuringCg.parentClass, 'imp-wb-topbar-right', 'feedback button stays anchored in topbar over <imp-confirm-gate>');
    assert.equal(btnDuringCg.hasPopover, false);
    await pressKey(cdp, 'F', 'KeyF', 70, 2 | 8);
    await waitFeedbackOpen(cdp, false);

    const cgFbState = (await evalJson(
      cdp,
      `
      const { isElementInert } = await import('@imp/core/focus.js');
      const fb = document.querySelector('#workbench-feedback-dialog');
      const cg = document.querySelector('#test-confirm-gate');
      const sum = fb.querySelector('imp-input input');
      const ae = document.activeElement;
      return {
        fbInert: isElementInert(fb) || isElementInert(fb.dialogElement),
        cgOpen: Boolean(cg?.open),
        cgInert: isElementInert(cg),
        focusedInsideFb: Boolean(fb.contains(ae)),
        sumFocused: ae === sum,
      };
      `,
    )) as { fbInert: boolean; cgOpen: boolean; cgInert: boolean; focusedInsideFb: boolean; sumFocused: boolean };
    assert.equal(cgFbState.fbInert, false, 'feedback dialog must not be author-inert over <imp-confirm-gate>');
    assert.equal(cgFbState.cgOpen, true, '<imp-confirm-gate> must remain open underneath feedback');
    assert.equal(cgFbState.cgInert, true, '<imp-confirm-gate> should be inert while feedback is topmost');
    assert.equal(cgFbState.focusedInsideFb, true, 'focus must land inside feedback dialog over <imp-confirm-gate>');
    assert.equal(cgFbState.sumFocused, true, 'summary input should receive initial focus over <imp-confirm-gate>');

    await cdp.send('Input.insertText', { text: 'confirm gate check' });
    await pressKey(cdp, 'Tab', 'Tab', 9);
    await pressKey(cdp, 'Tab', 'Tab', 9, 8); // Shift+Tab
    const afterTypeAndTab = (await evalJson(
      cdp,
      `
      const fb = document.querySelector('#workbench-feedback-dialog');
      const sum = fb.querySelector('imp-input input');
      const val = sum?.value || '';
      const inside = Boolean(fb.contains(document.activeElement));
      // Clear text so Escape does not save a draft toast over subsequent checks.
      if (sum) { sum.value = ''; sum.dispatchEvent(new Event('input', { bubbles: true })); }
      return { val, inside };
      `,
    )) as { val: string; inside: boolean };
    assert.equal(afterTypeAndTab.val, 'confirm gate check', 'summary input must accept typing over <imp-confirm-gate>');
    assert.equal(afterTypeAndTab.inside, true, 'Tab/Shift+Tab must stay trapped inside feedback over <imp-confirm-gate>');

    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    const afterCgEsc = (await evalJson(
      cdp,
      `
      const { isElementInert } = await import('@imp/core/focus.js');
      const cg = document.querySelector('#test-confirm-gate');
      const res = {
        open: Boolean(cg?.open),
        inert: isElementInert(cg),
        focusInside: Boolean(cg?.contains(document.activeElement)),
      };
      cg?.remove();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return res;
      `,
    )) as { open: boolean; inert: boolean; focusInside: boolean };
    assert.deepEqual(afterCgEsc, { open: true, inert: false, focusInside: true }, 'Escape must close only feedback and restore focus inside <imp-confirm-gate>');

    // (b) Open modal <imp-drawer> (end & start): fixed topbar feedback button stays inside topbar
    // (never floating over an end drawer's top-right header/close button), and Ctrl+Shift+F captures it.
    for (const side of ['end', 'start'] as const) {
      const drwSentinel = (await evalJson(
        cdp,
        `
        await import('@imp/components/drawer.js');
        const host = document.getElementById('imp-root') || document.body;
        const drw = document.createElement('imp-drawer');
        drw.id = 'test-drawer';
        drw.setAttribute('side', ${JSON.stringify(side)});
        drw.setAttribute('size', 'md');
        drw.title = 'Inspector';
        const box = document.createElement('div');
        box.style.width = '120px';
        box.style.height = '120px';
        box.style.backgroundColor = 'rgb(255, 140, 0)';
        drw.append(box);
        host.append(drw);
        drw.show();
        await new Promise((r) => setTimeout(r, 420));
        const r = box.getBoundingClientRect();
        const btn = document.querySelector('#imp-wb-feedback-btn');
        return { cx: r.left + r.width / 2, cy: r.top + r.height / 2, hasPopover: btn.hasAttribute('popover'), inTopbar: btn.parentElement?.className === 'imp-wb-topbar-right' };
        `,
      )) as { cx: number; cy: number; hasPopover: boolean; inTopbar: boolean };
      assert.equal(drwSentinel.hasPopover, false, `drawer side=${side}: fixed topbar button must not promote to popover`);
      assert.equal(drwSentinel.inTopbar, true, `drawer side=${side}: fixed topbar button stays in topbar`);

      await pressKey(cdp, 'F', 'KeyF', 70, 2 | 8);
      await waitFeedbackOpen(cdp, side === 'end');
      assert.equal(
        (await evalJson(cdp, 'return Boolean(document.querySelector("#test-drawer")?.open);')) as boolean,
        true,
        `drawer side=${side}: opening feedback must not dismiss drawer`,
      );
      if (side === 'end') {
        const drwRgb = await sampleCapturedRgb(cdp, drwSentinel.cx, drwSentinel.cy);
        assert.ok(drwRgb.r > 200 && drwRgb.g > 90 && drwRgb.b < 60, `captured PNG must include open drawer sentinel, got ${JSON.stringify(drwRgb)}`);
      }
      await pressEscape(cdp);
      await waitFeedbackClosed(cdp);
      assert.equal(
        (await evalJson(cdp, 'return Boolean(document.querySelector("#test-drawer")?.open);')) as boolean,
        true,
        `drawer side=${side}: first Escape must close only feedback`,
      );
      await pressEscape(cdp);
      const drwClosed = (await evalJson(
        cdp,
        `
        const drw = document.querySelector('#test-drawer');
        for (let i = 0; i < 40; i++) {
          if (!drw?.open) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        const closed = !drw?.open;
        drw?.remove();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return closed;
        `,
      )) as boolean;
      assert.equal(drwClosed, true, `drawer side=${side}: second Escape closes drawer`);
    }

    // (c) Open modal <imp-sheet>: stays captured in PNG via Ctrl+Shift+F; first Escape closes only Feedback, second closes sheet.
    const sheetSentinel = (await evalJson(
      cdp,
      `
      await import('@imp/components/sheet.js');
      const host = document.getElementById('imp-root') || document.body;
      const sh = document.createElement('imp-sheet');
      sh.id = 'test-sheet';
      sh.setAttribute('modal', 'true');
      sh.title = 'Details Sheet';
      const box = document.createElement('div');
      box.style.width = '140px';
      box.style.height = '100px';
      box.style.backgroundColor = 'rgb(120, 40, 240)';
      sh.append(box);
      host.append(sh);
      sh.show();
      await new Promise((r) => setTimeout(r, 420));
      const r = box.getBoundingClientRect();
      const btn = document.querySelector('#imp-wb-feedback-btn');
      return { cx: r.left + r.width / 2, cy: r.top + r.height / 2, hasPopover: btn.hasAttribute('popover') };
      `,
    )) as { cx: number; cy: number; hasPopover: boolean };
    assert.equal(sheetSentinel.hasPopover, false, 'sheet: fixed topbar button must not promote to popover');

    await pressKey(cdp, 'F', 'KeyF', 70, 2 | 8);
    await waitFeedbackOpen(cdp, true);
    assert.equal(
      (await evalJson(cdp, 'return Boolean(document.querySelector("#test-sheet")?.open);')) as boolean,
      true,
      'sheet: opening feedback must not dismiss sheet',
    );
    const sheetRgb = await sampleCapturedRgb(cdp, sheetSentinel.cx, sheetSentinel.cy);
    assert.ok(sheetRgb.b > 190 && sheetRgb.r > 70 && sheetRgb.g < 90, `captured PNG must include open sheet sentinel, got ${JSON.stringify(sheetRgb)}`);

    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    assert.equal(
      (await evalJson(cdp, 'return Boolean(document.querySelector("#test-sheet")?.open);')) as boolean,
      true,
      'sheet: first Escape must close only feedback',
    );
    await pressEscape(cdp);
    const sheetClosed = (await evalJson(
      cdp,
      `
      const sh = document.querySelector('#test-sheet');
      for (let i = 0; i < 40; i++) {
        if (!sh?.open) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      const closed = !sh?.open;
      sh?.remove();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return closed;
      `,
    )) as boolean;
    assert.equal(sheetClosed, true, 'sheet: second Escape must close sheet');

    // (d) Open <imp-tooltip> underneath Feedback must not swallow the first Escape.
    await evalJson(
      cdp,
      `
      await import('@imp/components/tooltip.js');
      const anc = document.createElement('button');
      anc.id = 'test-tip-anchor';
      anc.textContent = 'Hint';
      anc.style.position = 'fixed';
      anc.style.left = '140px';
      anc.style.top = '140px';
      const tip = document.createElement('imp-tooltip');
      tip.id = 'test-tooltip';
      tip.setAttribute('anchor', 'test-tip-anchor');
      tip.text = 'Stay open behind feedback';
      document.body.append(anc, tip);
      tip.open = true;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `,
    );
    const fabOverTip = await getTriggerCenter(cdp);
    await mouseClick(cdp, fabOverTip.x, fabOverTip.y);
    await waitFeedbackOpen(cdp, false);
    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    const tipStillOpen = (await evalJson(
      cdp,
      `
      const tip = document.querySelector('#test-tooltip');
      const open = Boolean(tip?.open);
      tip?.remove();
      document.querySelector('#test-tip-anchor')?.remove();
      return open;
      `,
    )) as boolean;
    assert.equal(tipStillOpen, true, 'inert <imp-tooltip> must not swallow Escape meant for feedback dialog');

    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
    assert.deepEqual(badHttp, [], `unexpected HTTP >= 400: ${JSON.stringify(badHttp)}`);
  });

  it('6. renders desktop icon + shortcut footer buttons (macOS & Linux), guards Cmd/Ctrl+Enter & Escape, and adapts cleanly on mobile/coarse viewports (task-5)', async () => {
    pageErrors.length = 0;
    consoleErrors.length = 0;
    badHttp.length = 0;

    // Intercept direct-store feedback POST /api/v1/commit via CDP Fetch so we observe exact submit counts
    // without polluting the Chat feed for subsequent capture tests.
    const fbSubmits: Array<{ title?: string; body?: string }> = [];
    let interceptFb = true;
    cdp.on('Fetch.requestPaused', (params) => {
      if (!interceptFb) return;
      const requestId = String(params['requestId'] ?? '');
      const req = (params['request'] ?? {}) as { url?: string; method?: string; postData?: string };
      const fbCommit = (req.method ?? '').toUpperCase() === 'POST' ? dsParseFeedbackCommit(req.postData) : null;
      if (fbCommit) {
        fbSubmits.push({ title: fbCommit.title, body: fbCommit.body });
        const payload = JSON.stringify({ ok: true, head_seq: fbSubmits.length, nodes: [] });
        void cdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 200,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body: Buffer.from(payload, 'utf8').toString('base64'),
        });
        return;
      }
      void cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
    });
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/v1/commit', requestStage: 'Request' }] });
    const waitSubmits = async (expected: number): Promise<void> => {
      for (let i = 0; i < 60; i++) {
        if (fbSubmits.length >= expected) break;
        await new Promise((r) => setTimeout(r, 25));
      }
    };

    try {
    await freshWorkbench(1440, 900, 2, false);

    const inspectFooter = async () =>
      (await evalJson(
        cdp,
        `
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const surface = dlg.querySelector('.imp-dialog-surface');
        // Wait for dialog enter opacity/scale transition to settle before measuring rects or capturing PNGs.
        for (let i = 0; i < 40; i++) {
          const anims = surface.getAnimations().filter((a) => a.playState === 'running');
          const scs = getComputedStyle(surface);
          if (anims.length === 0 && parseFloat(scs.opacity) >= 0.999 && (scs.transform === 'none' || scs.transform === 'matrix(1, 0, 0, 1, 0, 0)')) {
            break;
          }
          await new Promise((r) => setTimeout(r, 25));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const footer = dlg.querySelector('.imp-wb-fb-footer');
        const cancel = dlg.querySelector('[data-action="cancel"]');
        const send = dlg.querySelector('[data-action="submit"]');
        const readBtn = (btn) => {
          const icon = btn.querySelector('imp-icon.imp-wb-fb-action-icon');
          const svg = icon?.querySelector('svg');
          const kbd = btn.querySelector('kbd.imp-wb-fb-kbd');
          const label = btn.querySelector('.imp-wb-fb-action-label');
          const r = btn.getBoundingClientRect();
          const vis = (el) => {
            if (!el) return false;
            const cs = getComputedStyle(el);
            const er = el.getBoundingClientRect();
            return cs.display !== 'none' && cs.visibility !== 'hidden' && er.width > 0 && er.height > 0;
          };
          const kbdCs = kbd ? getComputedStyle(kbd) : null;
          return {
            ariaLabel: btn.getAttribute('aria-label'),
            title: btn.getAttribute('title'),
            keyShortcuts: btn.getAttribute('aria-keyshortcuts'),
            platform: btn.dataset.platform,
            part: btn.dataset.part ?? null,
            disabled: Boolean(btn.disabled),
            ready: btn.hasAttribute('data-ready'),
            iconName: icon?.getAttribute('name') ?? null,
            iconSize: icon?.getAttribute('size') ?? null,
            iconVisible: vis(icon) && Boolean(svg),
            kbdText: kbd?.textContent ?? null,
            kbdVisible: vis(kbd),
            kbdFontPx: kbdCs ? parseFloat(kbdCs.fontSize) : 0,
            kbdColor: kbdCs?.color ?? '',
            kbdBg: kbdCs?.backgroundColor ?? '',
            labelText: label?.textContent ?? null,
            labelVisible: vis(label),
            width: r.width,
            height: r.height,
          };
        };
        const toLin = (c) => {
          const s = c / 255;
          return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
        };
        const parseRgb = (cssColor) => {
          const cv = document.createElement('canvas');
          cv.width = 1; cv.height = 1;
          const ctx = cv.getContext('2d');
          ctx.fillStyle = cssColor;
          ctx.fillRect(0, 0, 1, 1);
          const d = ctx.getImageData(0, 0, 1, 1).data;
          return [d[0], d[1], d[2]];
        };
        const contrast = (fg, bg) => {
          const [r1, g1, b1] = parseRgb(fg);
          const [r2, g2, b2] = parseRgb(bg);
          const l1 = 0.2126 * toLin(r1) + 0.7152 * toLin(g1) + 0.0722 * toLin(b1);
          const l2 = 0.2126 * toLin(r2) + 0.7152 * toLin(g2) + 0.0722 * toLin(b2);
          return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
        };
        const c = readBtn(cancel);
        const s = readBtn(send);
        return {
          cancel: c,
          send: s,
          cancelContrast: c.kbdVisible ? contrast(c.kbdColor, c.kbdBg) : null,
          sendContrast: s.kbdVisible ? contrast(s.kbdColor, s.kbdBg) : null,
          footerOverflow: footer.scrollWidth > footer.clientWidth + 1,
          surfaceOverflow: surface.scrollWidth > surface.clientWidth + 1,
          docOverflow: document.documentElement.scrollWidth > document.documentElement.clientWidth + 1,
          coarseMatch: matchMedia('(pointer: coarse)').matches,
        };
        `,
      )) as {
        cancel: {
          ariaLabel: string | null; title: string | null; keyShortcuts: string | null; platform: string;
          part: string | null; disabled: boolean; ready: boolean;
          iconName: string | null; iconSize: string | null; iconVisible: boolean; kbdText: string | null; kbdVisible: boolean;
          kbdFontPx: number; labelText: string | null; labelVisible: boolean; width: number; height: number;
        };
        send: {
          ariaLabel: string | null; title: string | null; keyShortcuts: string | null; platform: string;
          part: string | null; disabled: boolean; ready: boolean;
          iconName: string | null; iconSize: string | null; iconVisible: boolean; kbdText: string | null; kbdVisible: boolean;
          kbdFontPx: number; labelText: string | null; labelVisible: boolean; width: number; height: number;
        };
        cancelContrast: number | null;
        sendContrast: number | null;
        footerOverflow: boolean;
        surfaceOverflow: boolean;
        docOverflow: boolean;
        coarseMatch: boolean;
      };

    // (a) Non-macOS desktop in terminal light & dark: icon + Ctrl+↵ and icon + Esc, WCAG AA >= 4.5:1.
    await evalJson(
      cdp,
      `
      document.documentElement.dataset.theme = 'terminal';
      document.documentElement.dataset.scheme = 'light';
      document.documentElement.style.colorScheme = 'light';
      document.querySelector('#imp-wb-feedback-btn').focus();
      document.querySelector('#imp-wb-feedback-btn').click();
      `,
    );
    await waitFeedbackOpen(cdp, false);
    const linuxLight = await inspectFooter();
    assert.equal(linuxLight.send.part, 'send');
    assert.equal(linuxLight.send.disabled, true, 'empty summary must disable Send like omnibox');
    assert.equal(linuxLight.send.ready, false);
    assert.equal(linuxLight.send.iconName, 'arrow-up');
    assert.equal(linuxLight.send.iconSize, 'md');
    assert.equal(linuxLight.send.iconVisible, true);
    assert.equal(linuxLight.send.kbdText, 'Ctrl+↵');
    assert.equal(linuxLight.send.kbdVisible, true);
    assert.equal(linuxLight.send.labelText, null);
    assert.equal(linuxLight.send.labelVisible, false);
    assert.equal(linuxLight.send.ariaLabel, 'Send feedback (Ctrl+Enter)');
    assert.equal(linuxLight.send.title, 'Send feedback (Ctrl+↵)');
    assert.equal(linuxLight.send.keyShortcuts, 'Control+Enter');
    assert.ok(linuxLight.send.kbdFontPx >= 11, `kbd font size must be >= 11px, got ${linuxLight.send.kbdFontPx}`);
    assert.equal(linuxLight.cancel.part, 'cancel');
    assert.equal(linuxLight.cancel.iconName, 'x');
    assert.equal(linuxLight.cancel.iconSize, 'md');
    assert.equal(linuxLight.cancel.iconVisible, true);
    assert.equal(linuxLight.cancel.kbdText, 'Esc');
    assert.equal(linuxLight.cancel.kbdVisible, true);
    assert.equal(linuxLight.cancel.labelText, null);
    assert.equal(linuxLight.cancel.labelVisible, false);
    assert.equal(linuxLight.cancel.ariaLabel, 'Cancel feedback (Escape)');
    assert.equal(linuxLight.cancel.title, 'Cancel feedback (Esc)');
    assert.equal(linuxLight.cancel.keyShortcuts, 'Escape');
    assert.ok((linuxLight.sendContrast ?? 0) >= 4.5, `terminal light send kbd contrast < 4.5: ${linuxLight.sendContrast}`);
    assert.ok((linuxLight.cancelContrast ?? 0) >= 4.5, `terminal light cancel kbd contrast < 4.5: ${linuxLight.cancelContrast}`);
    assert.equal(linuxLight.footerOverflow, false);
    assert.equal(linuxLight.surfaceOverflow, false);
    // Also verify ready (accent primary) Send kbd contrast in terminal light & dark, then restore empty.
    const setSummary = async (val: string) => {
      await evalJson(
        cdp,
        `
        const sum = document.querySelector('#workbench-feedback-dialog imp-input[aria-label="Summary"] input');
        sum.value = ${JSON.stringify(val)};
        sum.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => requestAnimationFrame(r));
        `,
      );
    };
    await setSummary('Ready check');
    const linuxLightReady = await inspectFooter();
    assert.equal(linuxLightReady.send.disabled, false);
    assert.equal(linuxLightReady.send.ready, true);
    assert.ok((linuxLightReady.sendContrast ?? 0) >= 4.5, `terminal light ready send kbd contrast < 4.5: ${linuxLightReady.sendContrast}`);
    await saveShot(cdp, 'task5-desktop-linux-terminal-light.png');

    // Zero layout jump when toggling loading/busy state on submit button.
    const loadingShift = (await evalJson(
      cdp,
      `
      const send = document.querySelector('#workbench-feedback-dialog [data-action="submit"]');
      const before = send.getBoundingClientRect();
      send.loading = true;
      send.setAttribute('data-loading-shown', '');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const during = send.getBoundingClientRect();
      const busy = send.getAttribute('aria-busy');
      const ariaDis = send.getAttribute('aria-disabled');
      send.loading = false;
      send.removeAttribute('data-loading-shown');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { dw: Math.abs(during.width - before.width), dh: Math.abs(during.height - before.height), busy, ariaDis };
      `,
    )) as { dw: number; dh: number; busy: string | null; ariaDis: string | null };
    assert.equal(loadingShift.busy, 'true');
    assert.equal(loadingShift.ariaDis, 'true');
    assert.ok(loadingShift.dw < 0.5 && loadingShift.dh < 0.5, `loading state shifted button box: ${JSON.stringify(loadingShift)}`);

    // Switch to terminal dark and verify WCAG contrast + screenshot.
    await evalJson(
      cdp,
      `
      document.documentElement.dataset.scheme = 'dark';
      document.documentElement.style.colorScheme = 'dark';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `,
    );
    const linuxDark = await inspectFooter();
    assert.equal(linuxDark.send.ready, true);
    assert.ok((linuxDark.sendContrast ?? 0) >= 4.5, `terminal dark ready send kbd contrast < 4.5: ${linuxDark.sendContrast}`);
    assert.ok((linuxDark.cancelContrast ?? 0) >= 4.5, `terminal dark cancel kbd contrast < 4.5: ${linuxDark.cancelContrast}`);
    await saveShot(cdp, 'task5-desktop-linux-terminal-dark.png');
    await setSummary('');
    const linuxDarkEmpty = await inspectFooter();
    assert.equal(linuxDarkEmpty.send.disabled, true);
    assert.equal(linuxDarkEmpty.send.ready, false);
    assert.ok((linuxDarkEmpty.sendContrast ?? 0) >= 4.5, `terminal dark empty send kbd contrast < 4.5: ${linuxDarkEmpty.sendContrast}`);

    // (b) Keyboard guards: empty summary, IME composition (Enter & Escape), disabled button, plain Enter newline, Ctrl+Enter submit + no double-submit.
    const guardRes = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      dlg.querySelector('[data-destination="impromptu"]')?.click();
      const sumHost = dlg.querySelector('imp-input[aria-label="Summary"]');
      const sum = sumHost.querySelector('input');
      const detHost = dlg.querySelector('imp-textarea[aria-label="Details"]');
      const det = detHost.querySelector('textarea');
      const send = dlg.querySelector('[data-action="submit"]');
      const cancel = dlg.querySelector('[data-action="cancel"]');

      // Empty summary -> does not submit, surfaces validation alert, keeps dialog open.
      sum.focus();
      sum.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      const emptyOpen = dlg.open;
      const emptyErr = dlg.querySelector('[data-part="error"]')?.textContent?.trim() || '';

      // Fill summary & details.
      sum.value = 'Shortcut submit test';
      sum.dispatchEvent(new Event('input', { bubbles: true }));
      det.focus();
      det.value = 'Line 1';
      det.dispatchEvent(new Event('input', { bubbles: true }));

      // Active IME composition blocks Ctrl+Enter, Cmd+Enter, and Escape.
      det.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, isComposing: true, bubbles: true, cancelable: true }));
      det.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, keyCode: 229, bubbles: true, cancelable: true }));
      det.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
      det.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      det.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true, cancelable: true }));
      det.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
      const afterImeOpen = dlg.open;

      // Disabled submit button blocks Ctrl+Enter.
      send.disabled = true;
      det.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      const afterDisabledOpen = dlg.open;
      send.disabled = false;

      // Focus textarea for real plain Enter newline check.
      det.focus();
      det.setSelectionRange(det.value.length, det.value.length);
      return { emptyOpen, emptyErr, afterImeOpen, afterDisabledOpen, cancelDisabled: cancel.disabled };
      `,
    )) as {
      emptyOpen: boolean; emptyErr: string;
      afterImeOpen: boolean;
      afterDisabledOpen: boolean;
      cancelDisabled: boolean;
    };
    assert.equal(guardRes.emptyOpen, true);
    assert.match(guardRes.emptyErr, /summary/i);
    assert.equal(guardRes.afterImeOpen, true);
    assert.equal(guardRes.afterDisabledOpen, true);
    assert.equal(fbSubmits.length, 0);

    // Plain Enter in Details textarea inserts a newline and does NOT submit.
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
    await cdp.send('Input.dispatchKeyEvent', { type: 'char', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    await cdp.send('Input.insertText', { text: 'Line 2' });
    const afterPlainEnter = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const det = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
      return { open: dlg.open, val: det.value };
      `,
    )) as { open: boolean; val: string };
    assert.equal(afterPlainEnter.open, true);
    assert.equal(afterPlainEnter.val, 'Line 1\nLine 2');
    assert.equal(fbSubmits.length, 0);

    // Ctrl+Enter + immediate duplicate Ctrl+Enter + click submits exactly once and sets busy/disabled states.
    const ctrlSubmitState = (await evalJson(
      cdp,
      `
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const det = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
      const send = dlg.querySelector('[data-action="submit"]');
      const cancel = dlg.querySelector('[data-action="cancel"]');
      det.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      det.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      send.click();
      return { sendLoading: send.loading, sendBusy: send.getAttribute('aria-busy'), cancelDisabled: cancel.disabled, open: dlg.open };
      `,
    )) as { sendLoading: boolean; sendBusy: string | null; cancelDisabled: boolean; open: boolean };
    assert.equal(ctrlSubmitState.sendLoading, true);
    assert.equal(ctrlSubmitState.sendBusy, 'true');
    assert.equal(ctrlSubmitState.cancelDisabled, true);
    assert.equal(ctrlSubmitState.open, false);
    await waitFeedbackClosed(cdp);
    await waitSubmits(1);
    assert.deepEqual(
      { count: fbSubmits.length, title: fbSubmits[0]?.title, body: fbSubmits[0]?.body },
      { count: 1, title: 'Shortcut submit test', body: 'Line 1\nLine 2' },
    );

    // (c) macOS desktop platform override: shows ⌘↵ + Esc, submits on Cmd+Enter (even from Summary input).
    await evalJson(
      cdp,
      `
      document.documentElement.dataset.scheme = 'light';
      document.documentElement.style.colorScheme = 'light';
      Object.defineProperty(navigator, 'platform', { value: 'MacIntel', configurable: true });
      Object.defineProperty(navigator, 'userAgent', { value: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)', configurable: true });
      document.querySelector('#imp-wb-feedback-btn').focus();
      document.querySelector('#imp-wb-feedback-btn').click();
      `,
    );
    await waitFeedbackOpen(cdp, false);
    const macLight = await inspectFooter();
    assert.equal(macLight.send.platform, 'mac');
    assert.equal(macLight.send.iconVisible, true);
    assert.equal(macLight.send.kbdText, '⌘↵');
    assert.equal(macLight.send.kbdVisible, true);
    assert.equal(macLight.send.labelVisible, false);
    assert.equal(macLight.send.ariaLabel, 'Send feedback (Command+Enter)');
    assert.equal(macLight.send.title, 'Send feedback (⌘↵)');
    assert.equal(macLight.send.keyShortcuts, 'Meta+Enter');
    assert.equal(macLight.cancel.kbdText, 'Esc');
    assert.equal(macLight.cancel.ariaLabel, 'Cancel feedback (Escape)');
    await saveShot(cdp, 'task5-desktop-mac-terminal-light.png');

    await evalJson(
      cdp,
      `
      document.querySelector('#workbench-feedback-dialog [data-destination="impromptu"]')?.click();
      const sum = document.querySelector('#workbench-feedback-dialog imp-input[aria-label="Summary"] input');
      sum.focus();
      sum.value = 'Mac Cmd+Enter test';
      sum.dispatchEvent(new Event('input', { bubbles: true }));
      `,
    );
    // CDP modifier bitmask: 4 = Meta (Command).
    await pressKey(cdp, 'Enter', 'Enter', 13, 4);
    await waitFeedbackClosed(cdp);
    await waitSubmits(2);
    assert.deepEqual(
      { count: fbSubmits.length, title: fbSubmits[1]?.title },
      { count: 2, title: 'Mac Cmd+Enter test' },
    );

    // (d) Mobile 375x812 (coarse pointer) and wide coarse-pointer tablet (1024x768): hide <kbd>, show matching >=44x44 icon-only Cancel/Send, 0 overflow, Escape restores focus.
    await setViewport(cdp, 375, 812, 2, true);
    await evalJson(
      cdp,
      `
      const fab = document.querySelector('#imp-wb-feedback-btn');
      fab.focus();
      fab.click();
      `,
    );
    await waitFeedbackOpen(cdp, false);
    const mobileLight = await inspectFooter();
    assert.equal(mobileLight.send.kbdVisible, false);
    assert.equal(mobileLight.send.iconVisible, true);
    assert.equal(mobileLight.send.iconName, 'arrow-up');
    assert.equal(mobileLight.send.labelText, null);
    assert.equal(mobileLight.send.labelVisible, false);
    assert.equal(mobileLight.send.ariaLabel, 'Send feedback');
    assert.equal(mobileLight.send.disabled, true);
    assert.equal(mobileLight.cancel.kbdVisible, false);
    assert.equal(mobileLight.cancel.iconVisible, true);
    assert.equal(mobileLight.cancel.iconName, 'x');
    assert.equal(mobileLight.cancel.labelText, null);
    assert.equal(mobileLight.cancel.labelVisible, false);
    assert.equal(mobileLight.cancel.ariaLabel, 'Cancel feedback');
    assert.ok(
      mobileLight.send.width >= 44 && mobileLight.send.height >= 44 &&
      mobileLight.cancel.width >= 44 && mobileLight.cancel.height >= 44,
      `mobile touch target < 44px: send=${mobileLight.send.width}x${mobileLight.send.height}, cancel=${mobileLight.cancel.width}x${mobileLight.cancel.height}`,
    );
    assert.equal(mobileLight.footerOverflow, false, '375x812 footer must not overflow horizontally');
    assert.equal(mobileLight.surfaceOverflow, false, '375x812 dialog surface must not overflow horizontally');
    assert.equal(mobileLight.docOverflow, false, '375x812 document must not overflow horizontally');
    await saveShot(cdp, 'task5-mobile-375x812-terminal-light.png');

    await evalJson(
      cdp,
      `
      document.documentElement.dataset.scheme = 'dark';
      document.documentElement.style.colorScheme = 'dark';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `,
    );
    await saveShot(cdp, 'task5-mobile-375x812-terminal-dark.png');

    await setViewport(cdp, 1024, 768, 2, true);
    const tabletCoarse = await inspectFooter();
    assert.equal(tabletCoarse.coarseMatch, true, 'expected CDP mobile touch emulation to match (pointer: coarse)');
    assert.equal(tabletCoarse.send.kbdVisible, false, 'coarse-pointer tablet must hide desktop shortcut badge');
    assert.equal(tabletCoarse.cancel.kbdVisible, false, 'coarse-pointer tablet must hide Esc shortcut badge');
    assert.equal(tabletCoarse.send.iconVisible, true);
    assert.equal(tabletCoarse.cancel.iconVisible, true);
    assert.equal(tabletCoarse.send.labelVisible, false);
    assert.equal(tabletCoarse.cancel.labelVisible, false);
    assert.equal(tabletCoarse.send.ariaLabel, 'Send feedback');

    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    const focusRestored = (await evalJson(
      cdp,
      `
      const fab = document.querySelector('#imp-wb-feedback-btn');
      return document.activeElement === fab && !document.querySelector('dialog[open]');
      `,
    )) as boolean;
    assert.equal(focusRestored, true, 'Escape must restore focus to opener and leave no open dialog/backdrop');

    // Restore desktop viewport cleanly.
    await setViewport(cdp, 1280, 800, 1, false);
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
    assert.deepEqual(badHttp, [], `unexpected HTTP >= 400: ${JSON.stringify(badHttp)}`);
    } finally {
      interceptFb = false;
      await cdp.send('Fetch.disable').catch(() => {});
    }
  });

  it('7. keeps top of scrolled screenshot intact: skips/downsamples large media and preserves overlay-scrollbar scroll offset (task-fw-3af257c34e2d8a6c)', async () => {
    await freshWorkbench(443, 862, 2.44, true);

    // (a) Primary foreignObject capture with loaded 3000x4000 images (hidden pane, offscreen above
    // viewport, scrolled into y=10..70 above a y=90 scroller, visible 54x54 cover thumb inside an
    // open popover nested in a clipped ancestor) + offscreen canvas + overlay scrollbar-gutter: stable.
    const primary = (await evalJson(
      cdp,
      `
      const mkBlobUrl = async (w, h, color) => {
        const c = document.createElement('canvas');
        c.width = w; c.height = h;
        const ctx = c.getContext('2d');
        ctx.fillStyle = color;
        ctx.fillRect(0, 0, w, h);
        const blob = await new Promise((r) => c.toBlob(r, 'image/png'));
        return URL.createObjectURL(blob);
      };
      const bigUrl = await mkBlobUrl(3000, 4000, 'rgb(0, 220, 120)');
      const waitImg = (img) => img.complete && img.naturalWidth > 0
        ? Promise.resolve()
        : new Promise((res, rej) => { img.onload = res; img.onerror = rej; });

      const host = document.createElement('div');
      host.id = 'fb-cap-host';
      host.style.cssText = 'position:fixed;inset:0;z-index:500;pointer-events:none;background:rgb(20,24,30);';

      // Hidden ancestor pane (display:none) with loaded 3000x4000 image (0x0 rect).
      const hiddenPane = document.createElement('div');
      hiddenPane.style.display = 'none';
      const hiddenImg = document.createElement('img');
      hiddenImg.src = bigUrl;
      hiddenPane.append(hiddenImg);
      host.append(hiddenPane);

      // Solid dark-blue topbar strip (y=0..90), leaving top-right feedback button clickable via pointer-events:none.
      const header = document.createElement('div');
      header.style.cssText = 'height:90px;background:rgb(16,32,64);display:flex;align-items:center;padding-left:12px;';
      const svgIcon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      svgIcon.setAttribute('width', '24');
      svgIcon.setAttribute('height', '24');
      const svgRect = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
      svgRect.setAttribute('width', '24');
      svgRect.setAttribute('height', '24');
      svgRect.setAttribute('fill', 'rgb(0, 255, 255)');
      svgIcon.append(svgRect);
      header.append(svgIcon);
      host.append(header);

      // Scrolled container at y=90..590 with scrollbar-gutter: stable (0px overlay gutter on mobile).
      const scroller = document.createElement('div');
      scroller.id = 'fb-cap-scroller';
      scroller.style.cssText = 'height:500px;overflow-x:hidden;overflow-y:auto;scrollbar-gutter:stable;background:rgb(20,24,30);';

      // Offscreen 3000x4000 image (y < 0 once scrolled) whose 180px height must stay preserved.
      const offImg = document.createElement('img');
      offImg.src = bigUrl;
      offImg.style.cssText = 'display:block;width:286px;height:180px;object-fit:cover;';
      scroller.append(offImg);

      // Offscreen canvas (y < 0 once scrolled) whose 40px height must stay preserved.
      const offCanvas = document.createElement('canvas');
      offCanvas.width = 400; offCanvas.height = 400;
      offCanvas.style.cssText = 'display:block;width:100px;height:40px;';
      scroller.append(offCanvas);

      // Tightly-fitted wrapping line: fits in 443px but wraps if foreignObject steals a 15px gutter.
      const tight = document.createElement('div');
      tight.style.cssText = 'display:flex;flex-wrap:wrap;width:100%;';
      const t1 = document.createElement('div');
      t1.style.cssText = 'width:430px;height:20px;flex:0 0 auto;';
      const t2 = document.createElement('div');
      t2.style.cssText = 'width:10px;height:20px;flex:0 0 auto;';
      tight.append(t1, t2);
      scroller.append(tight);

      // Image scrolled into y=10..70 (inside viewport, but clipped above scroller top y=90).
      const clippedImg = document.createElement('img');
      clippedImg.src = bigUrl;
      clippedImg.style.cssText = 'display:block;width:200px;height:60px;object-fit:cover;';
      scroller.append(clippedImg);

      // 20px gap -> total before marker = 180 + 40 + 20 + 60 + 20 = 320px.
      const gap = document.createElement('div');
      gap.style.cssText = 'height:20px;';
      scroller.append(gap);

      // Exact-y marker at scrollTop=320 -> sits at y=90..110 (clippedImg sits at y=10..70).
      const marker = document.createElement('div');
      marker.style.cssText = 'height:20px;background:rgb(255,0,200);';
      scroller.append(marker);

      const tail = document.createElement('div');
      tail.style.cssText = 'height:900px;';
      scroller.append(tail);
      host.append(scroller);

      // Open top-layer popover nested inside a tiny overflow:hidden box, holding a 54x54 3000x4000 cover thumb.
      const tinyClip = document.createElement('div');
      tinyClip.style.cssText = 'position:relative;width:4px;height:4px;overflow:hidden;';
      const pop = document.createElement('div');
      pop.setAttribute('popover', 'manual');
      pop.style.cssText = 'position:fixed;inset:auto;left:20px;top:640px;margin:0;padding:0;border:0;width:54px;height:54px;overflow:hidden;background:rgb(0,0,0);';
      const popImg = document.createElement('img');
      popImg.src = bigUrl;
      popImg.style.cssText = 'display:block;width:54px;height:54px;object-fit:cover;';
      pop.append(popImg);
      tinyClip.append(pop);
      host.append(tinyClip);

      document.body.append(host);
      pop.showPopover();
      await Promise.all([hiddenImg, offImg, clippedImg, popImg].map(waitImg));
      scroller.scrollTop = 320;
      const clippedRect = clippedImg.getBoundingClientRect();
      const markerRect = marker.getBoundingClientRect();

      const syncCalls = [];
      const calls = [];
      const origToDataURL = HTMLCanvasElement.prototype.toDataURL;
      const origToBlob = HTMLCanvasElement.prototype.toBlob;
      HTMLCanvasElement.prototype.toDataURL = function(type, quality) {
        const out = origToDataURL.call(this, type, quality);
        syncCalls.push({ w: this.width, h: this.height, type: type || 'image/png', actual: out.slice(0, 16) });
        return out;
      };
      HTMLCanvasElement.prototype.toBlob = function(cb, type, quality) {
        const entry = { w: this.width, h: this.height, type: type || 'image/png', actual: '' };
        calls.push(entry);
        return origToBlob.call(this, (blob) => { entry.actual = blob?.type ?? ''; cb(blob); }, type, quality);
      };
      try {
        document.getElementById('imp-wb-feedback-btn').click();
        for (let i = 0; i < 120; i++) {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const card = dlg?.querySelector('[data-part="screenshot-card"]');
          if (dlg?.querySelector('dialog[open]') && card?.dataset.capturing !== 'true') break;
          await new Promise((r) => setTimeout(r, 40));
        }
      } finally {
        HTMLCanvasElement.prototype.toDataURL = origToDataURL;
        HTMLCanvasElement.prototype.toBlob = origToBlob;
      }
      return {
        syncCalls,
        calls,
        clippedTop: Math.round(clippedRect.top),
        clippedBottom: Math.round(clippedRect.bottom),
        markerTop: Math.round(markerRect.top),
        scrollerGutter: scroller.offsetWidth - scroller.clientWidth,
        bigUrl,
      };
      `,
    )) as {
      syncCalls: Array<{ w: number; h: number; type: string; actual: string }>;
      calls: Array<{ w: number; h: number; type: string; actual: string }>;
      clippedTop: number;
      clippedBottom: number;
      markerTop: number;
      scrollerGutter: number;
      bigUrl: string;
    };
    await waitFeedbackOpen(cdp, true);

    assert.equal(primary.clippedTop, 10);
    assert.equal(primary.clippedBottom, 70);
    assert.equal(primary.markerTop, 90);
    assert.equal(primary.scrollerGutter, 0);
    assert.deepEqual(primary.syncCalls, [], `capture must not invoke sync toDataURL, got ${JSON.stringify(primary.syncCalls)}`);
    assert.deepEqual(
      primary.calls.map((c) => [c.w, c.h, c.type]),
      [[108, 144, 'image/webp'], [886, 1724, 'image/png']],
      `only the visible 54x54 popover thumb (108x144 webp) and final viewport (886x1724 png) should encode, got ${JSON.stringify(primary.calls)}`,
    );

    const svgPx = await sampleCapturedRgb(cdp, 24, 45);
    assert.ok(svgPx.r < 30 && svgPx.g > 220 && svgPx.b > 220, `expected foreignObject SVG icon at topbar, got ${JSON.stringify(svgPx)}`);
    const markerPx = await sampleCapturedRgb(cdp, 100, 95);
    assert.ok(markerPx.r > 220 && markerPx.g < 30 && markerPx.b > 170, `expected scrolled marker at exact y=95 (no spacer/gutter shift), got ${JSON.stringify(markerPx)}`);
    const belowMarkerPx = await sampleCapturedRgb(cdp, 100, 120);
    assert.ok(belowMarkerPx.r < 40 && belowMarkerPx.b < 50, `expected no shifted marker at y=120, got ${JSON.stringify(belowMarkerPx)}`);
    const popPx = await sampleCapturedRgb(cdp, 47, 667);
    assert.ok(popPx.r < 30 && popPx.g > 190 && popPx.b > 90, `expected visible popover thumb captured, got ${JSON.stringify(popPx)}`);

    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    await evalJson(
      cdp,
      `
      URL.revokeObjectURL(${JSON.stringify(primary.bigUrl)});
      document.getElementById('fb-cap-host')?.remove();
      `,
    );
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
    assert.deepEqual(badHttp, [], `unexpected HTTP >= 400: ${JSON.stringify(badHttp)}`);
  });

  it('8. clips fallback 2D capture to ancestor overflow, raw borders, sticky/fixed layers, and true line boxes (task-fw-3af257c34e2d8a6c)', async () => {
    await freshWorkbench(443, 862, 2.44, true);

    // Forced fallback 2D (SVG data: decode blocked): verifies ancestor overflow clipping
    // (top, bottom, horizontal), zero phantom border-top at clip edge, border-right painted,
    // sticky header above scrolled sibling, fixed escaping non-containing scroller vs contained
    // by transform, inline text after <strong> not overlapping <strong>, no clamped-to-0 text
    // restart, and secret scrubbing/masking (including tokens straddling the 2,000-char cap).
    const fb = (await evalJson(
      cdp,
      `
      const host = document.createElement('div');
      host.id = 'fb-fb2d-host';
      host.style.cssText = 'position:fixed;left:0;top:0;width:443px;height:862px;z-index:500;pointer-events:none;background:rgb(10,10,10);';

      // Topbar y=0..90 in solid rgb(16,32,64) with a bordered pill at x=20..100, y=20..50.
      const topbar = document.createElement('div');
      topbar.style.cssText = 'position:relative;height:90px;background:rgb(16,32,64);';
      const pill = document.createElement('div');
      pill.style.cssText = 'position:absolute;left:20px;top:20px;width:80px;height:30px;box-sizing:border-box;border:2px solid rgb(0,255,0);background:rgb(16,32,64);';
      topbar.append(pill);
      host.append(topbar);

      // Non-containing (position:static) scroller at y=90..390.
      const scroller = document.createElement('div');
      scroller.style.cssText = 'height:300px;overflow-x:hidden;overflow-y:auto;background:rgb(10,10,10);';

      // Sticky header inside scroller (y=90..114 when scrolled), painted only on x=260..420 so
      // x=0..250 exposes the partially-scrolled red block directly at y=90 (to test phantom border-top).
      const sticky = document.createElement('div');
      sticky.style.cssText = 'position:sticky;top:0;margin-left:260px;width:160px;height:24px;background:rgb(0,200,255);';
      scroller.append(sticky);

      // Tall block straddling y=90 (scrolled up so raw.top = 10, raw.bottom = 170) with bright
      // yellow border-top (must NOT appear as a phantom border at y=90), red bg, and magenta text
      // spanning 7 lines (line 1 at y=12 is scrolled off; later lines sit below y=90).
      const straddle = document.createElement('div');
      straddle.style.cssText = 'height:160px;box-sizing:border-box;border-top:2px solid rgb(255,255,0);background:rgb(255,0,0);color:rgb(255,0,255);font:16px/20px monospace;';
      straddle.textContent = 'TOPOFFSENTINEL ' + 'word '.repeat(48) + 'VISIBLETAILSENTINEL';
      scroller.append(straddle);

      // Inline-sibling wrapped text: invisible-ink <strong> (matches bg) followed by bright magenta
      // text that wraps onto line 2; magenta must NOT paint inside <strong>'s rect!
      const inlineRow = document.createElement('div');
      inlineRow.style.cssText = 'width:320px;margin:16px 0 0 16px;font:16px/22px monospace;color:rgb(255,0,255);background:rgb(10,10,10);';
      const lead = document.createElement('strong');
      lead.style.cssText = 'color:rgb(10,10,10);';
      lead.textContent = 'PREFIXLABEL:';
      inlineRow.append(lead, document.createTextNode(' alpha beta gamma delta epsilon zeta eta theta iota kappa'));
      scroller.append(inlineRow);

      // Transform-contained fixed badge trying to poke above scroller into y=0..89 (must be clipped!).
      const tfBox = document.createElement('div');
      tfBox.style.cssText = 'transform:translateZ(0);height:10px;';
      const trappedFixed = document.createElement('div');
      trappedFixed.style.cssText = 'position:fixed;left:350px;top:-250px;width:40px;height:300px;background:rgb(255,128,0);';
      tfBox.append(trappedFixed);
      scroller.append(tfBox);

      // Block straddling bottom of scroller (y=390) in bright red (must NOT leak below y=390).
      const botSpacer = document.createElement('div');
      botSpacer.style.cssText = 'height:80px;';
      scroller.append(botSpacer);
      const botRed = document.createElement('div');
      botRed.style.cssText = 'height:200px;background:rgb(255,0,0);';
      scroller.append(botRed);

      // Viewport-fixed badge inside non-containing scroller (must escape to x=300..330, y=10..40).
      const escFixed = document.createElement('div');
      escFixed.style.cssText = 'position:fixed;left:300px;top:10px;width:30px;height:30px;background:rgb(0,255,180);';
      scroller.append(escFixed);

      host.append(scroller);

      // Horizontal overflow-x:auto row at x=20..120, y=440..480 with a 300px-wide red child.
      const hRow = document.createElement('div');
      hRow.style.cssText = 'margin:50px 0 0 20px;width:100px;height:40px;overflow-x:auto;overflow-y:hidden;background:rgb(10,10,10);';
      const hChild = document.createElement('div');
      hChild.style.cssText = 'width:300px;height:40px;background:rgb(255,0,0);';
      hRow.append(hChild);
      host.append(hRow);

      // Secret element at x=20..140, y=520..560 in bright magenta (must stay masked in fallback 2D).
      const secret = document.createElement('div');
      secret.setAttribute('data-secret', 'true');
      secret.style.cssText = 'position:absolute;left:20px;top:520px;width:120px;height:40px;background:rgb(255,0,255);';
      secret.textContent = 'sk-supersecret123456';
      host.append(secret);

      // Single-line text node with a secret token straddling the 2,000-char fallback truncation cap.
      const longSecret = document.createElement('div');
      longSecret.style.cssText = 'position:absolute;left:20px;top:580px;width:200px;height:20px;overflow:hidden;white-space:nowrap;font:12px/16px monospace;color:rgb(200,200,200);';
      longSecret.textContent = 'a '.repeat(998) + 'sk-straddle987654321';
      host.append(longSecret);

      document.body.append(host);
      // sticky (24) + 80px into straddle -> scrollTop = 104 puts straddle.top at y=10, bottom at y=170.
      scroller.scrollTop = 104;

      const leadRect = lead.getBoundingClientRect();
      const straddleRect = straddle.getBoundingClientRect();
      const botRedRect = botRed.getBoundingClientRect();
      const trappedRect = trappedFixed.getBoundingClientRect();

      // Force SVG foreignObject decode to fail so paintViewportFallback2d runs deterministically.
      const drawnText = [];
      const origFillText = CanvasRenderingContext2D.prototype.fillText;
      CanvasRenderingContext2D.prototype.fillText = function(text, ...rest) {
        drawnText.push(String(text));
        return origFillText.call(this, text, ...rest);
      };
      const desc = Object.getOwnPropertyDescriptor(HTMLImageElement.prototype, 'src');
      Object.defineProperty(HTMLImageElement.prototype, 'src', {
        ...desc,
        set(v) {
          if (typeof v === 'string' && v.startsWith('data:image/svg+xml')) {
            queueMicrotask(() => this.dispatchEvent(new Event('error')));
            return;
          }
          return desc.set.call(this, v);
        },
      });
      try {
        document.getElementById('imp-wb-feedback-btn').click();
        for (let i = 0; i < 120; i++) {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const card = dlg?.querySelector('[data-part="screenshot-card"]');
          if (dlg?.querySelector('dialog[open]') && card?.dataset.capturing !== 'true') break;
          await new Promise((r) => setTimeout(r, 40));
        }
      } finally {
        Object.defineProperty(HTMLImageElement.prototype, 'src', desc);
        CanvasRenderingContext2D.prototype.fillText = origFillText;
      }
      return {
        straddle: [Math.round(straddleRect.top), Math.round(straddleRect.bottom)],
        botRed: [Math.round(botRedRect.top), Math.round(botRedRect.bottom)],
        trapped: [Math.round(trappedRect.top), Math.round(trappedRect.bottom)],
        lead: [Math.round(leadRect.left), Math.round(leadRect.top), Math.round(leadRect.right), Math.round(leadRect.bottom)],
        drewTopOff: drawnText.some((t) => t.includes('TOPOFFSENTINEL')),
        drewVisibleTail: drawnText.some((t) => t.includes('VISIBLETAILSENTINEL')),
        leakedSk: drawnText.some((t) => t.includes('sk-')),
        drewLongRedacted: drawnText.some((t) => t.startsWith('a a a ') && t.includes('[RED')),
      };
      `,
    )) as {
      straddle: [number, number];
      botRed: [number, number];
      trapped: [number, number];
      lead: [number, number, number, number];
      drewTopOff: boolean;
      drewVisibleTail: boolean;
      leakedSk: boolean;
      drewLongRedacted: boolean;
    };
    await waitFeedbackOpen(cdp, true);

    assert.equal(fb.straddle[0], 10);
    assert.ok(fb.botRed[0] < 390 && fb.botRed[1] > 420, `botRed must straddle y=390: ${JSON.stringify(fb.botRed)}`);
    assert.ok(fb.trapped[0] < 80, `trappedFixed must extend above y=90: ${JSON.stringify(fb.trapped)}`);

    const scan = (await evalJson(
      cdp,
      `
      const annot = document.querySelector('#workbench-feedback-dialog imp-canvas-annotator');
      const blob = await annot.exportBlob('image/png');
      const bmp = await createImageBitmap(blob);
      const cv = document.createElement('canvas');
      cv.width = bmp.width; cv.height = bmp.height;
      const ctx = cv.getContext('2d');
      ctx.drawImage(bmp, 0, 0);
      const sx = bmp.width / window.innerWidth;
      const sy = bmp.height / window.innerHeight;
      const countIn = (x0, y0, x1, y1, pred) => {
        const px0 = Math.max(0, Math.floor(x0 * sx)), py0 = Math.max(0, Math.floor(y0 * sy));
        const px1 = Math.min(bmp.width, Math.ceil(x1 * sx)), py1 = Math.min(bmp.height, Math.ceil(y1 * sy));
        const d = ctx.getImageData(px0, py0, Math.max(1, px1 - px0), Math.max(1, py1 - py0)).data;
        let n = 0;
        for (let i = 0; i < d.length; i += 4) if (pred(d[i], d[i + 1], d[i + 2])) n++;
        return n;
      };
      const [lx0, ly0, lx1, ly1] = ${JSON.stringify(fb.lead)};
      return {
        topbarRed: countIn(0, 0, 443, 89, (r, g, b) => r > 150 && g < 60 && b < 60),
        topbarMagenta: countIn(0, 0, 443, 89, (r, g, b) => r > 150 && g < 60 && b > 150),
        topbarOrange: countIn(345, 0, 395, 89, (r, g, b) => r > 200 && g > 80 && g < 180 && b < 50),
        phantomYellow: countIn(10, 89, 170, 95, (r, g, b) => r > 200 && g > 200 && b < 60),
        visibleRed: countIn(20, 100, 120, 150, (r, g, b) => r > 200 && g < 40 && b < 40),
        stickyCyan: countIn(280, 94, 400, 110, (r, g, b) => r < 40 && g > 160 && b > 200),
        botRedLeak: countIn(0, 391, 443, 430, (r, g, b) => r > 150 && g < 60 && b < 60),
        hRedInside: countIn(30, 445, 110, 475, (r, g, b) => r > 200 && g < 40 && b < 40),
        hRedLeak: countIn(122, 440, 300, 480, (r, g, b) => r > 150 && g < 60 && b < 60),
        pillRightGreen: countIn(97, 25, 101, 45, (r, g, b) => r < 40 && g > 200 && b < 40),
        escFixedMint: countIn(305, 15, 325, 35, (r, g, b) => r < 40 && g > 200 && b > 140),
        leadOverlapMagenta: countIn(lx0 + 2, ly0 + 1, lx1 - 2, ly1 - 1, (r, g, b) => r > 150 && g < 60 && b > 150),
        afterLeadMagenta: countIn(lx1 + 2, ly0, 336, ly1 + 2, (r, g, b) => r > 150 && g < 60 && b > 150),
        line2Magenta: countIn(lx0, ly1 + 2, lx1, ly1 + 26, (r, g, b) => r > 150 && g < 60 && b > 150),
        secretMagenta: countIn(20, 520, 140, 560, (r, g, b) => r > 200 && g < 40 && b > 200),
      };
      `,
    )) as Record<string, number>;

    assert.equal(scan['topbarRed'], 0, `scrolled-past red must not leak into topbar: ${JSON.stringify(scan)}`);
    assert.equal(scan['topbarMagenta'], 0, `scrolled-past text must not leak into topbar: ${JSON.stringify(scan)}`);
    assert.equal(fb.drewTopOff, false, 'scrolled-off first line must not restart at clip top');
    assert.equal(fb.drewVisibleTail, true, 'visible tail of straddling text node must still paint');
    assert.equal(fb.leakedSk, false, 'secret token straddling truncation cap must be scrubbed before slicing');
    assert.equal(fb.drewLongRedacted, true, 'straddling secret must be replaced with [REDACTED] before slicing');
    assert.equal(scan['topbarOrange'], 0, `transform-contained fixed child must not leak into topbar: ${JSON.stringify(scan)}`);
    assert.equal(scan['phantomYellow'], 0, `clipped element must not draw phantom border-top at y=90: ${JSON.stringify(scan)}`);
    assert.ok((scan['visibleRed'] ?? 0) > 1000, `visible portion of straddling block must paint: ${JSON.stringify(scan)}`);
    assert.ok((scan['stickyCyan'] ?? 0) > 500, `sticky header must paint above scrolled sibling: ${JSON.stringify(scan)}`);
    assert.equal(scan['botRedLeak'], 0, `scrolled-below red must not leak past y=390: ${JSON.stringify(scan)}`);
    assert.ok((scan['hRedInside'] ?? 0) > 500, `horizontal scroller interior must paint: ${JSON.stringify(scan)}`);
    assert.equal(scan['hRedLeak'], 0, `horizontal scroller must clip past x=120: ${JSON.stringify(scan)}`);
    assert.ok((scan['pillRightGreen'] ?? 0) > 20, `fallback 2D must paint border-right: ${JSON.stringify(scan)}`);
    assert.ok((scan['escFixedMint'] ?? 0) > 200, `viewport-fixed child must escape non-containing scroller: ${JSON.stringify(scan)}`);
    assert.equal(scan['leadOverlapMagenta'], 0, `wrapped text after <strong> must not overlap <strong>: ${JSON.stringify(scan)}`);
    assert.ok((scan['afterLeadMagenta'] ?? 0) > 20, `text after <strong> must start on line 1: ${JSON.stringify(scan)}`);
    assert.ok((scan['line2Magenta'] ?? 0) > 20, `text after <strong> must wrap to line 2 left edge: ${JSON.stringify(scan)}`);
    assert.equal(scan['secretMagenta'], 0, `secret region must remain masked in fallback 2D: ${JSON.stringify(scan)}`);

    await pressEscape(cdp);
    await waitFeedbackClosed(cdp);
    await evalJson(cdp, `document.getElementById('fb-fb2d-host')?.remove();`);
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
    assert.deepEqual(badHttp, [], `unexpected HTTP >= 400: ${JSON.stringify(badHttp)}`);
  });
});
