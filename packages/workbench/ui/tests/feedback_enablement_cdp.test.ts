// Real-server CDP regression test verifying `#imp-wb-feedback-btn` stays visible,
// aligned, keyboard-focusable, and submits screenshots end-to-end when
// `[plugins.feedback]` is disabled and only `[ui.feedback].channel` is set, then
// hides cleanly once `ui.feedback.channel` is cleared (task-191).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsPatchSettings, dsRead, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_FB_SHOT_DIR']?.trim() || '';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;
const CACHE_KEY = 'imp.wb.feedback_destination.v1';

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

describe('channel-only feedback button visibility and submit (task-191)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvPort = 0;
  let cfgPath = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const errors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const stopSrv = async (): Promise<void> => {
    if (srv && srv.exitCode === null) {
      srv.kill('SIGTERM');
      await Promise.race([new Promise((r) => srv!.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
      if (srv.exitCode === null) {
        srv.kill('SIGKILL');
        await Promise.race([new Promise((r) => srv!.once('exit', r)), new Promise((r) => setTimeout(r, 1000))]);
      }
    }
    srv = null;
  };
  const startSrv = async (): Promise<void> => {
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    const proc = spawn(IMP_BIN!, ['serve', 'ui', '--config', cfgPath, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(srvPort), '--no-auth', '--no-hot-reload'], {
      cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    srv = proc;
    proc.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    proc.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 120 && !ready; i++) {
      if (proc.exitCode !== null) throw new Error(`server exited ${proc.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);
  };
  const setVp = async (width: number, height: number, dpr: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: dpr, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };
  const reloadFresh = async (): Promise<void> => {
    await ev('window.__fbPrevDoc = true;');
    const nav = new Promise<void>((res) => {
      let done = false;
      cdp.on('Page.frameNavigated', (p) => {
        const frame = p['frame'] as { parentId?: string } | undefined;
        if (!done && !frame?.parentId) { done = true; res(); }
      });
    });
    await cdp.send('Page.reload', { ignoreCache: true });
    await nav;
  };
  const waitSettings = async (): Promise<void> => {
    const ok = await ev<boolean>(`
      for (let i = 0; i < 150; i++) {
        if (!window.__fbPrevDoc && window.__impWorkbench?.settingsSnapshot.peek()) return true;
        await new Promise((r) => setTimeout(r, 40));
      }
      return false;
    `);
    assert.equal(ok, true, 'workbench hydrated /api/settings');
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    srvPort = await allocPort();
    baseUrl = `http://127.0.0.1:${srvPort}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fb-en-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    cfgPath = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfgPath, [
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      '[ui.feedback]',
      'channel = "imp::flywheel"',
      'timeout_secs = 20',
      '[plugins.feedback]',
      'enabled = false',
      '[plugins.flywheel]',
      'enabled = true',
      '',
    ].join('\n'), { mode: 0o600 });
    await startSrv();

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fb-en-c-'));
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
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable'), cdp.send('Log.enable')]);
    // Bypass the Service Worker from the start (matching sibling server-backed CDP suites)
    // so SW clients.claim() and server restart cannot abort in-flight plugin-asset fetches.
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
    cdp.on('Log.entryAdded', (p) => {
      const e = p['entry'] as { source?: string; level?: string; text?: string; url?: string } | undefined;
      if (e && (e.source === 'security' || e.level === 'error')) {
        errors.push(`log(${e.source}/${e.level}): ${e.text ?? ''} ${e.url ?? ''}`.trim());
      }
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 400) errors.push(`http ${r.status}: ${r.url}`);
    });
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

  it('renders across all views & viewports, submits screenshot to channel, and hides when channel is unset', async () => {
    const mvp = (await (await fetch(`${baseUrl}/api/mvp/plugins`)).json()) as {
      enabled?: Array<{ name?: string }>;
      disabled: string[];
      feedback_destination?: boolean;
      feedback_channel?: string;
    };
    assert.ok(mvp.disabled.includes('feedback'), `expected feedback disabled: ${JSON.stringify(mvp.disabled)}`);
    assert.equal(mvp.feedback_destination, true, 'expected SSR/API manifest to report feedback_destination=true');
    assert.equal(mvp.feedback_channel, 'imp::flywheel');
    const hostCfg = (await (await fetch(`${baseUrl}/config.json`)).json()) as { feedback_channel?: string };
    assert.equal(hostCfg.feedback_channel, 'imp::flywheel');

    // Seed one message thread, one task, and one agent so detail routes render cleanly.
    const { id: threadId } = await dsSeedReply(baseUrl, { body: 'Seed root message', channel: 'main' });
    const { id: taskId } = await dsSeedTask(baseUrl, { title: 'Seed task for topbar check' });
    await dsCommit(baseUrl, [
      { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { name: 'lead', meta: { status: 'idle' } } } },
    ]);
    assert.ok(threadId && taskId, `missing seeded ids: thread=${threadId} task=${taskId}`);

    await setVp(443, 862, 2, true);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    // Cold first load with empty localStorage: `#imp-wb-feedback-btn` must render immediately
    // from SSR `#imp-mvp-plugins` (`feedback_destination: true`) without waiting for `/api/settings`.
    const coldFrame0 = await ev<{ hasBtn: boolean; reserved: string | null }>(`
      for (let i = 0; i < 150; i++) {
        if (window.__impWorkbench) break;
        await new Promise((r) => setTimeout(r, 15));
      }
      return {
        hasBtn: Boolean(document.querySelector('#imp-wb-feedback-btn')),
        reserved: document.querySelector('.imp-wb-topbar-right')?.dataset?.feedbackReserved ?? null,
      };
    `);
    assert.equal(coldFrame0.hasBtn, true, 'cold load must mount #imp-wb-feedback-btn immediately from SSR manifest');
    assert.equal(coldFrame0.reserved, null, 'must not leave empty reserved slot when SSR confirms feedback destination');
    await waitSettings();

    const routes: Array<{ view: string; extra?: Record<string, string>; label: string }> = [
      { view: 'chat', label: 'chat' },
      { view: 'chat', extra: { thread: threadId }, label: 'chat-thread' },
      ...(mvp.enabled?.some((e) => e.name === 'views') ? [{ view: 'views', label: 'views' }] : []),
      { view: 'tasks', label: 'tasks' },
      { view: 'tasks', extra: { task: taskId }, label: 'task-detail' },
      { view: 'agents', label: 'agents' },
      { view: 'agents', extra: { agent: 'lead' }, label: 'agent-detail' },
      { view: 'flywheel', label: 'flywheel' },
      { view: 'quota', label: 'quota' },
      { view: 'settings', label: 'settings' },
    ];
    for (const vp of [
      { w: 443, h: 862, dpr: 2, mobile: true },
      { w: 375, h: 812, dpr: 2, mobile: true },
      { w: 1440, h: 900, dpr: 1, mobile: false },
    ]) {
      await setVp(vp.w, vp.h, vp.dpr, vp.mobile);
      for (const dir of ['ltr', 'rtl'] as const) {
        await ev(`document.documentElement.dir = ${JSON.stringify(dir)};`);
        for (const route of routes) {
          const m = await ev<Record<string, unknown>>(`
            window.__impWorkbench.navigateView(${JSON.stringify(route.view)}, ${JSON.stringify(route.extra ?? {})});
            await new Promise((r) => setTimeout(r, 60));
            for (let i = 0; i < 50; i++) {
              const sh = document.getElementById('shell');
              const b = document.querySelector('#pane-topbar .imp-wb-topbar-right #imp-wb-feedback-btn');
              if (sh && !sh.hasAttribute('data-styles-pending') && b && getComputedStyle(b).visibility === 'visible') break;
              await new Promise((r) => setTimeout(r, 40));
            }
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
            const right = bar?.querySelector('.imp-wb-topbar-right');
            const btn = right?.querySelector('#imp-wb-feedback-btn');
            if (!bar || !right || !btn) return { present: false };
            const br = bar.getBoundingClientRect();
            const r = btn.getBoundingClientRect();
            const svg = btn.querySelector('svg.imp-wb-fb-bug-svg')?.getBoundingClientRect();
            const cs = getComputedStyle(btn);
            const sibs = [...right.querySelectorAll('button')].filter((b) => b !== btn && !b.hidden && getComputedStyle(b).display !== 'none' && b.getBoundingClientRect().width > 0);
            const isRtl = getComputedStyle(bar).direction === 'rtl';
            const noOverlap = sibs.every((b) => {
              const sr = b.getBoundingClientRect();
              return isRtl ? r.right <= sr.left + 0.5 : r.left >= sr.right - 0.5;
            });
            const lastSib = sibs[sibs.length - 1]?.getBoundingClientRect();
            return {
              present: true,
              display: cs.display,
              visibility: cs.visibility,
              ariaLabel: btn.getAttribute('aria-label'),
              isLast: right.lastElementChild === btn,
              w: r.width, h: r.height, left: r.left, right: r.right,
              barLeft: br.left, barRight: br.right, innerW: innerWidth,
              svgW: svg?.width ?? 0, svgH: svg?.height ?? 0,
              noOverlap,
              alignedY: !lastSib || Math.abs((r.top + r.height / 2) - (lastSib.top + lastSib.height / 2)) <= 1,
              overflow: document.documentElement.scrollWidth - innerWidth,
            };
          `);
          const tag = `${vp.w}x${vp.h} ${dir} ${route.label}`;
          assert.equal(m['present'], true, `missing #imp-wb-feedback-btn on ${tag}`);
          assert.notEqual(m['display'], 'none', tag);
          assert.equal(m['visibility'], 'visible', tag);
          assert.equal(m['ariaLabel'], 'Send feedback', tag);
          assert.equal(m['isLast'], true, `not trailing on ${tag}`);
          assert.ok(Number(m['svgW']) > 0 && Number(m['svgH']) > 0, `empty bug SVG on ${tag}: ${JSON.stringify(m)}`);
          assert.ok(Number(m['w']) >= (vp.mobile ? 44 : 28) && Number(m['h']) >= (vp.mobile ? 44 : 28), `small target on ${tag}: ${JSON.stringify(m)}`);
          assert.ok(Number(m['left']) >= Number(m['barLeft']) - 0.5 && Number(m['left']) >= -0.5 && Number(m['right']) <= Number(m['barRight']) + 0.5 && Number(m['right']) <= Number(m['innerW']) + 0.5, `clipped on ${tag}: ${JSON.stringify(m)}`);
          assert.equal(m['noOverlap'], true, `overlaps sibling on ${tag}`);
          assert.equal(m['alignedY'], true, `misaligned with sibling on ${tag}`);
          assert.ok(Number(m['overflow']) <= 0, `horizontal overflow on ${tag}: ${m['overflow']}`);
        }
      }
    }
    await ev(`document.documentElement.dir = 'ltr';`);

    // Verify :focus-visible ring via keyboard Tab from sibling reload button, plus cached hint across reload.
    await ev(`window.__impWorkbench.navigateView('chat'); await new Promise((r) => requestAnimationFrame(r)); document.querySelector('#pane-topbar [data-action="reload-ui"]').focus();`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    const focusInfo = await ev<{ id: string; fv: boolean; style: string; width: number; cached: string | null }>(`
      const el = document.activeElement;
      const cs = el ? getComputedStyle(el) : null;
      return { id: el?.id ?? '', fv: Boolean(el?.matches(':focus-visible')), style: cs?.outlineStyle ?? '', width: parseFloat(cs?.outlineWidth ?? '0'), cached: localStorage.getItem(${JSON.stringify(CACHE_KEY)}) };
    `);
    assert.equal(focusInfo.id, 'imp-wb-feedback-btn');
    assert.equal(focusInfo.fv, true);
    assert.notEqual(focusInfo.style, 'none');
    assert.ok(focusInfo.width >= 2, `expected >= 2px focus ring: ${JSON.stringify(focusInfo)}`);
    assert.equal(focusInfo.cached, '1');

    // Reload at 443x862, tap #imp-wb-feedback-btn, verify screenshot capture + real POST /api/feedback submit.
    await setVp(443, 862, 2, true);
    await ev(`localStorage.setItem('imp.wb.feedback_script.v1', '1');`);
    await reloadFresh();
    const preOrPost = await ev<boolean>(`
      for (let i = 0; i < 150; i++) {
        if (!window.__fbPrevDoc && window.__impWorkbench) return Boolean(document.querySelector('#imp-wb-feedback-btn'));
        await new Promise((r) => setTimeout(r, 20));
      }
      return false;
    `);
    assert.equal(preOrPost, true, 'cached destination hint keeps button mounted immediately on reload');
    await waitSettings();
    assert.equal(await ev<string | null>(`return localStorage.getItem('imp.wb.feedback_script.v1');`), null);

    // Symmetric close audit on mobile: × button, Cancel, Escape (restoring focus), and mobile Back (popstate).
    const symRes = await ev<{
      cspViolations: string[];
      afterEsc: { open: boolean; inert: number; scrollLocked: boolean; activeId: string };
      afterCloseBtn: { open: boolean; inert: number; scrollLocked: boolean };
      afterCancel: { open: boolean; inert: number; scrollLocked: boolean };
      afterBack: { open: boolean; inert: number; scrollLocked: boolean };
      draftRecovered: string;
    }>(`
      const cspViolations = [];
      document.addEventListener('securitypolicyviolation', (e) => {
        cspViolations.push(e.effectiveDirective + ':' + e.blockedURI);
      });
      const baselineInert = document.querySelectorAll('[inert]').length;
      const waitClosed = async () => {
        for (let i = 0; i < 80; i++) {
          if (
            !document.querySelector('imp-dialog[data-widget="workbench.feedback"]') &&
            !document.querySelector('[data-imp-toast-region] imp-toast[data-state="exiting"]')
          ) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const btn = document.querySelector('#imp-wb-feedback-btn');
        return {
          open: Boolean(document.querySelector('imp-dialog[data-widget="workbench.feedback"]')),
          inert: Math.max(0, document.querySelectorAll('[inert]').length - baselineInert) + (btn?.closest('[inert]') ? 1 : 0),
          scrollLocked: document.documentElement.hasAttribute('data-imp-scroll-lock'),
          activeId: document.activeElement?.id ?? '',
        };
      };
      const openViaBtn = async () => {
        const b = document.querySelector('#imp-wb-feedback-btn');
        b.focus();
        b.click();
        for (let i = 0; i < 80; i++) {
          const d = document.querySelector('#workbench-feedback-dialog');
          if (d?.open && d.dialogElement?.open) return d;
          await new Promise((r) => setTimeout(r, 25));
        }
        throw new Error('feedback modal did not open');
      };
      // 1. Escape closes and restores focus + saves draft when text entered.
      let dlg = await openViaBtn();
      const sInp = dlg.querySelector('imp-input[aria-label="Summary"]');
      sInp.value = 'Draft across escape';
      sInp.dispatchEvent(new Event('input', { bubbles: true }));
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const afterEsc = await waitClosed();
      // Reopen via toast Reopen action to verify draft recovery.
      const reopenBtn = [...document.querySelectorAll('[data-imp-toast-region] button')].find((b) => b.textContent?.trim() === 'Reopen');
      if (reopenBtn) {
        reopenBtn.click();
        for (let i = 0; i < 80; i++) {
          dlg = document.querySelector('#workbench-feedback-dialog');
          if (dlg?.open) break;
          await new Promise((r) => setTimeout(r, 25));
        }
      } else {
        dlg = await openViaBtn();
      }
      const draftRecovered = dlg?.querySelector('imp-input[aria-label="Summary"]')?.value ?? '';
      // 2. × close button dismisses cleanly.
      dlg.querySelector('.imp-dialog-close').click();
      const afterCloseBtn = await waitClosed();
      // 3. Cancel button dismisses cleanly.
      dlg = await openViaBtn();
      dlg.querySelector('[data-action="cancel"]')?.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
      const afterCancel = await waitClosed();
      // 4. Mobile browser Back (popstate) dismisses cleanly with 0 stuck inert/scroll-lock.
      history.pushState(null, '', '/?view=tasks');
      dlg = await openViaBtn();
      history.back();
      const afterBack = await waitClosed();
      return { cspViolations, afterEsc, afterCloseBtn, afterCancel, afterBack, draftRecovered };
    `);
    assert.deepEqual(symRes.cspViolations, [], 'zero CSP violations during feedback open/capture/close');
    assert.equal(symRes.afterEsc.open, false);
    assert.equal(symRes.afterEsc.inert, 0);
    assert.equal(symRes.afterEsc.scrollLocked, false);
    assert.equal(symRes.afterEsc.activeId, 'imp-wb-feedback-btn', 'Escape must restore focus to #imp-wb-feedback-btn');
    assert.equal(symRes.draftRecovered, 'Draft across escape', 'draft must recover cleanly');
    assert.equal(symRes.afterCloseBtn.open, false);
    assert.equal(symRes.afterCloseBtn.inert, 0);
    assert.equal(symRes.afterCancel.open, false);
    assert.equal(symRes.afterCancel.inert, 0);
    assert.equal(symRes.afterBack.open, false, 'mobile Back (popstate) must close feedback modal');
    assert.equal(symRes.afterBack.inert, 0);
    assert.equal(symRes.afterBack.scrollLocked, false);

    // Annotate (box + redact) & submit end-to-end on mobile 443x862.
    const pt = await ev<{ x: number; y: number }>(`const r = document.querySelector('#imp-wb-feedback-btn').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 };`);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: pt.x, y: pt.y, id: 1 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    const modal = await ev<{ open: boolean; hasPng: boolean; annotW: number; shapes: number }>(`
      let d = null;
      for (let i = 0; i < 150; i++) {
        d = document.querySelector('#workbench-feedback-dialog');
        if (d?.open && d.dialogElement?.open) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      if (!d?.open) return { open: false, hasPng: false, annotW: 0, shapes: 0 };
      const t = d.querySelector('[data-action="toggle-screenshot"]');
      if (t && t.getAttribute('aria-expanded') !== 'true') t.click();
      let annot = null;
      let annotW = 0;
      for (let i = 0; i < 120; i++) {
        annot = d.querySelector('imp-canvas-annotator');
        annotW = annot?.naturalWidth ?? 0;
        if (annotW > 0) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      if (annot && annotW > 0) {
        annot.addShape({ kind: 'box', x: 16, y: 16, w: 80, h: 48 });
        annot.addShape({ kind: 'redact', x: 24, y: 80, w: 96, h: 32 });
      }
      const cap = window.__impWorkbench.feedback.lastCapture.peek();
      return {
        open: true,
        hasPng: typeof cap?.dataUrl === 'string' && cap.dataUrl.startsWith('data:image/png;base64,'),
        annotW,
        shapes: annot?.annotations?.length ?? 0,
      };
    `);
    assert.equal(modal.open, true, 'tapping #imp-wb-feedback-btn must open feedback modal');
    assert.equal(modal.hasPng, true, 'feedback modal must capture viewport PNG');
    assert.ok(modal.annotW > 0, 'annotator must load captured viewport screenshot');
    assert.equal(modal.shapes, 2, 'annotator must accept box + redact annotations');
    if (SHOT_DIR) {
      mkdirSync(SHOT_DIR, { recursive: true });
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(SHOT_DIR, 'feedback_modal_443x862.png'), Buffer.from(String(shot['data'] ?? ''), 'base64'));
    }

    const submitPt = await ev<{ x: number; y: number }>(`
      const d = document.querySelector('#workbench-feedback-dialog');
      d.querySelector('[data-destination="impromptu"]')?.click();
      const host = d.querySelector('imp-input[aria-label="Summary"]');
      host.value = 'Channel-only feedback smoke';
      host.dispatchEvent(new Event('input', { bubbles: true }));
      const btn = d.querySelector('[data-action="submit"]');
      const r = btn.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: submitPt.x, y: submitPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: submitPt.x, y: submitPt.y, button: 'left', buttons: 0, clickCount: 1 });

    let submitted: Record<string, unknown> | undefined;
    for (let i = 0; i < 100 && !submitted; i++) {
      const rd = await dsRead<{ Nodes?: Array<Record<string, unknown>> }>(baseUrl, {
        Nodes: { tags: ['message', 'channel:imp::flywheel'], limit: 50 },
      });
      submitted = rd.Nodes?.find((p) => (p['body'] as { title?: string } | undefined)?.title === 'Channel-only feedback smoke');
      if (!submitted) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(submitted, 'submitted feedback must land in imp::flywheel');
    const atts = ((submitted['body'] as { attachments?: Array<{ mime_type?: string }> })?.attachments) ?? [];
    assert.ok(atts.some((a) => a.mime_type === 'image/png'), `expected PNG attachment: ${JSON.stringify(atts)}`);

    // Clearing ui.feedback.channel while plugins.feedback is disabled hides the button and clears cache.
    await dsPatchSettings(baseUrl, { 'ui.feedback.channel': '' }, { clientOpId: 'op-unset-fb-channel-1' });
    const detached = await ev<{ gone: boolean; cached: string | null }>(`
      for (let i = 0; i < 100; i++) {
        if (!document.querySelector('#imp-wb-feedback-btn')) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      return { gone: !document.querySelector('#imp-wb-feedback-btn'), cached: localStorage.getItem(${JSON.stringify(CACHE_KEY)}) };
    `);
    assert.equal(detached.gone, true, 'button must detach after clearing ui.feedback.channel');
    assert.equal(detached.cached, null, 'cached destination hint must clear');

    await reloadFresh();
    await waitSettings();
    // Direct-Store reload first seeds the cached empty-sections `policy:store.settings`
    // snapshot before the live `/api/v1/read` populates `ui.feedback.channel`; wait for
    // live values hydration, then assert the button stays hidden.
    const goneAfterReload = await ev<{ hydrated: boolean; gone: boolean }>(`
      let hydrated = false;
      for (let i = 0; i < 150; i++) {
        const s = window.__impWorkbench?.settingsSnapshot.peek();
        if (s?.sections?.some((sec) => sec.fields?.some((f) => f.path === 'ui.feedback.channel'))) {
          hydrated = true;
          break;
        }
        await new Promise((r) => setTimeout(r, 40));
      }
      await new Promise((r) => requestAnimationFrame(r));
      return { hydrated, gone: !document.querySelector('#imp-wb-feedback-btn') };
    `);
    assert.equal(goneAfterReload.hydrated, true, 'live ui.feedback.channel setting must hydrate after reload');
    assert.equal(goneAfterReload.gone, true, 'button must stay hidden after reload once ui.feedback.channel is cleared');

    // Re-enabling [plugins.feedback].enabled = true (with channel still unset) restores the button & submit path.
    writeFileSync(cfgPath, [
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      '[plugins.feedback]',
      'enabled = true',
      '[plugins.flywheel]',
      'enabled = true',
      '',
    ].join('\n'), { mode: 0o600 });
    // Park the tab on about:blank across the restart so background SSE/poll reconnects
    // do not log transient ERR_CONNECTION_REFUSED while the server socket is down.
    const blankNav = new Promise<void>((res) => {
      let done = false;
      cdp.on('Page.frameNavigated', (p) => {
        const frame = p['frame'] as { parentId?: string; url?: string } | undefined;
        if (!done && !frame?.parentId && frame?.url === 'about:blank') { done = true; res(); }
      });
    });
    await cdp.send('Page.navigate', { url: 'about:blank' });
    await blankNav;
    await stopSrv();
    await startSrv();
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitSettings();
    const reenabled = await ev<boolean>(`
      for (let i = 0; i < 100; i++) {
        if (document.querySelector('#imp-wb-feedback-btn')) return true;
        await new Promise((r) => setTimeout(r, 40));
      }
      return false;
    `);
    assert.equal(reenabled, true, 'button must render when [plugins.feedback].enabled = true');
    assert.deepEqual(errors, []);
  });
});
