// Real-server CDP regression test for unified layered Escape-to-close detail and
// responsive side-by-side list-detail panes across Chat, Tasks, Agents (agent +
// human), Quota, Flywheel, Settings, and ui_construct (task-334).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  dsCommit,
  dsEnabledPlugins,
  dsEnsureTables,
  dsRead,
  dsSampleSettingsSections,
  dsSeedChannel,
  dsSeedReply,
  dsSeedTask,
  MODELS_TABLE_SPEC,
  QUOTA_PROFILES_TABLE_SPEC,
  QUOTA_SNAPSHOTS_TABLE_SPEC,
} from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;
const SHOTS_DIR = process.env['IMP_SAVE_SHOTS_DIR']?.trim() || '';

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

type SqlJson = { Int: number } | { Real: number } | { Text: string } | { Bool: boolean } | { Json: unknown } | 'Null';
const sqlRow = (obj: Record<string, unknown>): Record<string, SqlJson> => {
  const out: Record<string, SqlJson> = {};
  for (const [k, v] of Object.entries(obj)) {
    if (v === null || v === undefined) out[k] = 'Null';
    else if ((k === 'meta' || k === 'constraints' || k === 'health_signals') && typeof v === 'string') out[k] = { Json: JSON.parse(v) };
    else if (typeof v === 'boolean') out[k] = { Bool: v };
    else if (typeof v === 'number') out[k] = k === 'quota_pct' || !Number.isInteger(v) ? { Real: v } : { Int: v };
    else out[k] = { Text: String(v) };
  }
  return out;
};

interface SplitGeom {
  hidden: boolean;
  lw: number;
  dw: number;
  sideBySide: boolean;
  drawerAttr: string;
  mobileAttr: string;
  pos: string;
  scrims: number;
  primaryInert: boolean;
  ov: number;
}

describe('Unified Escape & responsive list-detail panes CDP (task-334)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const errors: string[] = [];
  let threadId = '';
  let parentTaskId = '';
  let childTaskId = '';
  let secondTaskId = '';

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const waitFor = async (expr: string, label: string, ms = 8000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = Date.now() + ${ms};
      while (Date.now() < end) { if (${expr}) return true; await new Promise((r) => setTimeout(r, 30)); }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };
  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('document.querySelector("#shell")?.measure?.(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };
  const pressEscape = async (modifiers = 0): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, modifiers });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, modifiers });
  };
  const clickEl = async (sel: string): Promise<void> => {
    const pt = await ev<{ x: number; y: number }>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) throw new Error('missing element: ' + ${JSON.stringify(sel)});
      el.scrollIntoView({ block: 'center', inline: 'nearest' });
      await new Promise((r) => requestAnimationFrame(r));
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  };
  const saveShot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    await ev('await new Promise((r) => setTimeout(r, 220));');
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    const data = res['data'];
    if (typeof data === 'string') writeFileSync(join(SHOTS_DIR, `${name}.png`), Buffer.from(data, 'base64'));
  };
  const measureSplit = (splitSel: string, leftSel: string, rightSel: string): Promise<SplitGeom> =>
    ev<SplitGeom>(`
      const sp = document.querySelector(${JSON.stringify(splitSel)});
      const lp = document.querySelector(${JSON.stringify(leftSel)});
      const dp = document.querySelector(${JSON.stringify(rightSel)});
      const lr = lp.getBoundingClientRect(), dr = dp.getBoundingClientRect();
      return {
        hidden: Boolean(dp.hidden),
        lw: Math.round(lr.width),
        dw: Math.round(dr.width),
        sideBySide: dr.width > 0 && lr.width > 0 && dr.left >= lr.right - 1,
        drawerAttr: sp.dataset.drawerDetail ?? '',
        mobileAttr: sp.dataset.mobileDetail ?? '',
        pos: getComputedStyle(dp).position,
        scrims: document.querySelectorAll('.imp-drawer-scrim').length,
        primaryInert: Boolean(lp.inert),
        ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);
  const navigate = async (path: string): Promise<void> => {
    await cdp.send('Page.navigate', { url: `${baseUrl}${path}` });
    await waitFor('Boolean(window.__impWorkbench)', `workbench ready at ${path}`);
  };
  const openTempPopover = async (hostSel: string): Promise<void> => {
    await ev(`
      if (!customElements.get('imp-popover')) await import('@imp/components/popover.js');
      const host = document.querySelector(${JSON.stringify(hostSel)});
      document.getElementById('t334-pop')?.remove();
      const pop = document.createElement('imp-popover');
      pop.id = 't334-pop';
      pop.anchor = host;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.textContent = 'Inside popover';
      pop.append(btn);
      host.append(pop);
      pop.show();
      await new Promise((r) => requestAnimationFrame(r));
      btn.focus();
    `);
    await waitFor(`Boolean(document.getElementById('t334-pop')?.open)`, 'temp popover open');
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-des-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n\n[plugins.flywheel]\nenabled = true\n', { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'), XDG_CONFIG_HOME: join(srvTmp, 'xdg'), XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    srv = spawn(IMP_BIN, ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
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

    // Seed chat thread, tasks (parent + child + sibling), agents, and 2 quota pools with many models for scroll.
    const now = Date.now();
    threadId = (await dsSeedReply(baseUrl, { body: 'Anchor thread for Escape parity', channel: 'main' })).id;
    assert.ok(threadId, 'missing threadId');
    await dsSeedReply(baseUrl, { body: 'First reply inside thread', channel: 'main', thread_id: threadId });

    parentTaskId = (await dsSeedTask(baseUrl, { title: 'Parent workstream Escape', status: 'in_progress', owner: 'agent:alpha' })).id;
    childTaskId = (await dsSeedTask(baseUrl, { title: 'Child task alpha', status: 'in_progress', owner: 'agent:alpha', parent_id: parentTaskId })).id;
    secondTaskId = (await dsSeedTask(baseUrl, { title: 'Sibling task beta', status: 'todo', owner: 'agent:beta' })).id;

    await dsEnsureTables(baseUrl, [MODELS_TABLE_SPEC, QUOTA_PROFILES_TABLE_SPEC, QUOTA_SNAPSHOTS_TABLE_SPEC]);

    const models: Array<Record<string, unknown>> = [];
    const alphaMembers: string[] = [];
    const betaMembers: string[] = [];
    for (let i = 1; i <= 18; i++) {
      const isAlpha = i <= 12;
      const id = isAlpha ? `acme-alpha-${i}` : `acme-beta-${i - 12}`;
      (isAlpha ? alphaMembers : betaMembers).push(id);
      const bucketId = isAlpha ? 'alpha-pool' : 'beta-pool';
      const bucketKey = `acme:api:${bucketId}`;
      models.push({
        id,
        provider: 'acme',
        tier: isAlpha ? 'flagship' : 'balanced',
        display_name: isAlpha ? `Acme Alpha ${i}` : `Acme Beta ${i - 12}`,
        status: 'ready',
        available: true,
        quota_pct: isAlpha ? 74.0 : 38.0,
        bucket_id: bucketId,
        bucket_display_name: isAlpha ? 'Acme Alpha Pool' : 'Acme Beta Pool',
        surface: 'api',
        sharing_scope: 'isolated',
        capacity: 1000,
        capacity_unit: 'requests',
        window: '5h',
        no_limit: false,
        remaining_units_est: isAlpha ? 740 : 380,
        meta: JSON.stringify({ context_window: 200_000, bucket_key: bucketKey }),
        max_tokens: 200_000,
      });
    }
    const profiles = [
      { bucket_key: 'acme:api:alpha-pool', bucket_id: 'alpha-pool', display_name: 'Acme Alpha Pool', rem: 740, frac: 0.74, members: alphaMembers },
      { bucket_key: 'acme:api:beta-pool', bucket_id: 'beta-pool', display_name: 'Acme Beta Pool', rem: 380, frac: 0.38, members: betaMembers },
      ...Array.from({ length: 6 }, (_, idx) => ({
        bucket_key: `acme:api:slot-${idx + 3}`,
        bucket_id: `slot-${idx + 3}`,
        display_name: `Acme Slot ${idx + 3}`,
        rem: 800,
        frac: 0.8,
        members: [] as string[],
      })),
    ];
    await dsCommit(
      baseUrl,
      [
        ...models.map((m) => ({ TablePut: { table: 'models', pk: { Text: String(m['id']) }, values: sqlRow(m) } })),
        ...profiles.map((p) => ({
          TablePut: {
            table: 'quota_profiles',
            pk: { Text: p.bucket_key },
            values: sqlRow({
              bucket_key: p.bucket_key,
              provider: 'acme',
              surface: 'api',
              bucket_id: p.bucket_id,
              display_name: p.display_name,
              pool_kind: 'slot',
              sharing_scope: 'shared_pool',
              stale_after_ms: 900_000,
              errors_429_tracked: true,
              constraints: JSON.stringify([{
                kind: 'rolling_budget', id: 'primary', window_ms: 5 * 3_600_000, unit: 'requests',
                limit_units: 1000, remaining_units: p.rem, remaining_fraction: p.frac,
                reset_at_ms: now + 3 * 3_600_000, burn_pct_per_hr: 5.2,
              }]),
              health_signals: JSON.stringify({ errors_429_tracked: true, user_quota_429_count_1h: 0 }),
              meta: JSON.stringify({ member_models: p.members }),
              updated_ms: now - 15_000,
            }),
          },
        })),
        {
          PutNode: {
            id: 'agent:alpha',
            tags: ['actor', 'agent', 'role:lead'],
            body: { name: 'alpha', spec: { role: 'lead', model: 'acme-alpha-1' }, meta: { status: 'working', active_form: 'Checking panes', heartbeat_ms: now } },
          },
        },
        {
          PutNode: {
            id: 'agent:beta',
            tags: ['actor', 'agent', 'role:worker'],
            body: { name: 'beta', spec: { role: 'worker', model: 'acme-beta-1' }, meta: { status: 'idle', heartbeat_ms: now } },
          },
        },
      ],
      { clientOpId: `t334-seed-${now}` },
    );
    const qpRead = await dsRead<{ TableRows?: unknown[] }>(baseUrl, {
      TableQuery: { table: 'quota_profiles', query: { filters: [], order_by: [], limit: 200 } },
    });
    assert.equal(qpRead.TableRows?.length, 8, `expected 8 seeded quota_profiles, got ${JSON.stringify(qpRead)}`);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-des-c-'));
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
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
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

  it('1. unifies layered Escape & focus restore on Chat, Tasks, Agents (agent + human), Flywheel, Settings & ui_construct', async () => {
    await setVp(1440, 900, false);

    // --- Chat: side-by-side, IME/Shift guard, popover/omnibox precedence, empty composer, draft preservation, list focus ---
    await navigate('/?view=chat');
    await waitFor(`Boolean(document.querySelector('#pane-chat article[data-message-id="${threadId}"] .swarm-reply-bar'))`, 'chat root msg');
    await ev(`
      const trig = document.querySelector('#pane-chat article[data-message-id="${threadId}"] .swarm-reply-bar');
      trig.focus();
      window.__impWorkbench.openThread(${JSON.stringify(threadId)});
    `);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"] article[data-message-id]'))`, 'chat thread open');
    const chatG = await measureSplit('#chat', '#pane-chat', '#pane-chat-detail');
    assert.ok(!chatG.hidden && chatG.sideBySide && chatG.lw >= 360 && chatG.dw >= 300 && chatG.ov <= 0, `chat 1440: ${JSON.stringify(chatG)}`);
    await setVp(1024, 768, false);
    const chat1024 = await measureSplit('#chat', '#pane-chat', '#pane-chat-detail');
    assert.ok(chat1024.drawerAttr === 'true' && chat1024.dw === 380 && chat1024.ov <= 0, `chat 1024: ${JSON.stringify(chat1024)}`);
    await setVp(375, 812, true);
    const chat375 = await measureSplit('#chat', '#pane-chat', '#pane-chat-detail');
    assert.ok(chat375.mobileAttr === 'true' && chat375.lw === 0 && chat375.dw >= 373 && chat375.ov <= 0, `chat 375: ${JSON.stringify(chat375)}`);
    await setVp(1440, 900, false);

    // IME composition & Shift+Escape must not close thread.
    await ev(`
      const th = document.querySelector('#pane-chat-detail .swarm-thread');
      th.focus();
      th.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
      th.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', keyCode: 229, bubbles: true, cancelable: true }));
    `);
    await pressEscape(8); // Shift+Escape
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().thread;`), threadId, 'IME/Shift Escape keeps thread');

    // Inner popover closes first without double-closing thread (and blocks forwarded imp-frame-chord Escape).
    await openTempPopover('#pane-chat-detail .swarm-thread');
    await ev(`document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-test', chord: 'Escape', dir: 'prev' } }));`);
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().thread;`), threadId, 'imp-frame-chord blocked by popover');
    await pressEscape();
    await waitFor(`!document.getElementById('t334-pop')?.open`, 'popover closed on 1st Escape');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().thread;`), threadId, 'thread stays open after popover Escape');
    await ev(`document.getElementById('t334-pop')?.remove();`);

    // Omnibox '/' trigger popup closes first; clearing to empty composer then Escape closes thread & restores trigger focus.
    await ev(`
      const box = document.querySelector('#pane-bottombar imp-omnibox');
      box.openAndFocus();
    `);
    await cdp.send('Input.insertText', { text: '/' });
    await waitFor(`Boolean(document.querySelector('#pane-bottombar imp-omnibox')?.popupOpen)`, 'omnibox / popup open');
    await pressEscape();
    await waitFor(`!document.querySelector('#pane-bottombar imp-omnibox')?.popupOpen`, 'omnibox / popup closed');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().thread;`), threadId, 'thread stays open after / popup Escape');
    await pressEscape(); // clears '/'
    await waitFor(`document.querySelector('#pane-bottombar imp-omnibox')?.value === ''`, 'omnibox cleared');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().thread;`), threadId, 'thread stays open while clearing /');
    await pressEscape(); // empty composer -> closes thread
    await waitFor(`!window.__impWorkbench.params.peek().thread && document.querySelector('#pane-chat-detail')?.hidden === true`, 'empty composer Escape closes thread');
    assert.equal(
      await ev<boolean>(`await new Promise((r) => requestAnimationFrame(r)); return Boolean(document.activeElement?.closest('article[data-message-id="${threadId}"]'));`),
      true,
      'Chat Escape restores focus to originating message trigger',
    );

    // Unsent thread draft survives Escape from read-only thread pane; list-focus Escape preserves q= filter.
    await ev(`
      window.__impWorkbench.setParams({ q: 'Anchor' }, { history: 'replace' });
      window.__impWorkbench.openThread(${JSON.stringify(threadId)});
    `);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]'))`, 'thread reopened');
    await ev(`document.querySelector('#pane-bottombar imp-omnibox').openAndFocus();`);
    await cdp.send('Input.insertText', { text: 'unsent thread note' });
    await ev(`document.querySelector('#pane-chat-detail .swarm-thread').focus();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().thread`, 'detail-pane Escape closes thread');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().q;`), 'Anchor', 'Escape preserves chat q filter');
    await ev(`window.__impWorkbench.openThread(${JSON.stringify(threadId)});`);
    await waitFor(`document.querySelector('#pane-bottombar imp-omnibox')?.value === 'unsent thread note'`, 'unsent thread draft preserved');
    await ev(`document.querySelector('#pane-chat article[data-message-id="${threadId}"] .swarm-reply-bar')?.focus();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().thread`, 'list-focus Escape closes thread');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().q;`), 'Anchor', 'list-focus Escape preserves chat q filter');

    // --- Tasks: side-by-side, open imp-select -> closed imp-select -> close + focus restore, title edit, task -> focus ---
    await navigate('/?view=tasks&tab=pipeline');
    await waitFor(`Boolean(document.querySelector('#pane-tasks [data-nav-key="task:${childTaskId}"]'))`, 'tasks list ready');
    await ev(`
      const row = document.querySelector('#pane-tasks [data-nav-key="task:${childTaskId}"]');
      row.focus();
      row.click();
    `);
    await waitFor(`Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail-title'))`, 'task detail open');
    const taskG = await measureSplit('#tasks', '#pane-tasks', '#pane-tasks-detail');
    assert.ok(!taskG.hidden && taskG.sideBySide && taskG.lw >= 340 && taskG.dw >= 320 && taskG.ov <= 0, `tasks 1440: ${JSON.stringify(taskG)}`);
    await setVp(1024, 768, false);
    const task1024 = await measureSplit('#tasks', '#pane-tasks', '#pane-tasks-detail');
    assert.ok(task1024.drawerAttr === 'true' && task1024.dw === 380 && task1024.ov <= 0, `tasks 1024: ${JSON.stringify(task1024)}`);
    await setVp(375, 812, true);
    const task375 = await measureSplit('#tasks', '#pane-tasks', '#pane-tasks-detail');
    assert.ok(task375.mobileAttr === 'true' && task375.lw === 0 && task375.dw >= 373 && task375.ov <= 0, `tasks 375: ${JSON.stringify(task375)}`);
    await setVp(1440, 900, false);

    // Switch to sibling task in place, then open status imp-select: 1st Esc closes select, 2nd Esc closes detail in 1 step.
    await ev(`
      const row2 = document.querySelector('#pane-tasks [data-nav-key="task:${secondTaskId}"]');
      row2.focus();
      row2.click();
    `);
    await waitFor(`window.__impWorkbench.params.peek().task === ${JSON.stringify(secondTaskId)} && document.querySelector('#pane-tasks-detail .imp-tasks-detail-title')?.textContent?.includes('Sibling task beta')`, 'switched to sibling task');
    await ev(`
      const sel = document.querySelector('#pane-tasks-detail imp-select');
      sel.show();
    `);
    await waitFor(`Boolean(document.querySelector('#pane-tasks-detail imp-select[open]'))`, 'task status select open');
    await pressEscape();
    await waitFor(`!document.querySelector('#pane-tasks-detail imp-select[open]')`, '1st Escape closes task select');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().task;`), secondTaskId, 'task stays open after select Escape');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().task && document.querySelector('#pane-tasks-detail')?.hidden === true`, '2nd Escape closes task detail from closed select');
    assert.equal(
      await ev<string | null>(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); return document.activeElement?.getAttribute?.('data-nav-key') ?? null;`),
      `task:${secondTaskId}`,
      'Tasks Escape restores focus to sibling task row',
    );

    // Inline title edit cancels on 1st Escape, closes detail on 2nd Escape.
    await ev(`document.querySelector('#pane-tasks [data-nav-key="task:${childTaskId}"]').click();`);
    await waitFor(`document.querySelector('#pane-tasks-detail .imp-tasks-detail-title')?.textContent?.includes('Child task alpha')`, 'child task open');
    await ev(`document.querySelector('#pane-tasks-detail .imp-tasks-detail-title').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks-detail input[aria-label="Edit task title"]'))`, 'title edit open');
    await pressEscape();
    await waitFor(`!document.querySelector('#pane-tasks-detail input[aria-label="Edit task title"]')`, '1st Escape cancels title edit');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().task;`), childTaskId, 'task stays open after cancelling title edit');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().task`, '2nd Escape closes task detail');

    // Stepwise task -> focus unwind (including forwarded imp-frame-chord Escape).
    await ev(`window.__impWorkbench.setParams({ view: 'tasks', tab: 'explore', focus: ${JSON.stringify(parentTaskId)}, task: ${JSON.stringify(childTaskId)} }, { history: 'push' });`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail-title'))`, 'explore task+focus open');
    await ev(`document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-test', chord: 'Escape', dir: 'prev' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().task && window.__impWorkbench.params.peek().focus === ${JSON.stringify(parentTaskId)}`, 'imp-frame-chord Escape closes task keeping focus');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus`, 'next Escape clears tasks focus');

    // --- Agents: agent list-focus Escape + human profile across 1440/1024/443/375 + Escape focus restore ---
    await navigate('/?view=agents');
    await waitFor(`Boolean(document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="alpha"]'))`, 'agents roster ready');
    await ev(`
      const row = document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="alpha"]');
      row.focus();
      row.click();
    `);
    await waitFor(`document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@alpha'`, 'agent alpha open');
    const agentG = await measureSplit('#agents', '#pane-agents', '#pane-agents-detail');
    assert.ok(!agentG.hidden && agentG.sideBySide && agentG.lw >= 360 && agentG.dw >= 320 && agentG.ov <= 0, `agents 1440: ${JSON.stringify(agentG)}`);
    await ev(`document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="alpha"]').focus();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().agent && document.querySelector('#pane-agents-detail')?.hidden === true`, 'agent list-focus Escape closes');

    // Open human profile from focused roster row -> docked at 1440, drawer at 1024, stack at 443/375, Escape restores focus.
    await ev(`
      document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="beta"]').focus();
      window.__impWorkbench.setParams({ view: 'agents', human: 'tester' }, { history: 'push' });
    `);
    await waitFor(`Boolean(document.querySelector('#pane-agents-detail .swarm-agent-detail[data-profile-kind="human"]:not([hidden]) header:not([hidden])'))`, 'human profile docked');
    const hum1440 = await measureSplit('#agents', '#pane-agents', '#pane-agents-detail');
    assert.ok(!hum1440.hidden && hum1440.sideBySide && hum1440.lw >= 360 && hum1440.dw >= 320 && hum1440.scrims === 0 && hum1440.ov <= 0, `human 1440: ${JSON.stringify(hum1440)}`);
    await saveShot('agents-human-1440x900-dark');

    await setVp(1024, 768, false);
    const hum1024 = await measureSplit('#agents', '#pane-agents', '#pane-agents-detail');
    assert.deepEqual(
      { drawerAttr: hum1024.drawerAttr, dw: hum1024.dw, pos: hum1024.pos, scrims: hum1024.scrims, primaryInert: hum1024.primaryInert, ov: hum1024.ov },
      { drawerAttr: 'true', dw: 380, pos: 'absolute', scrims: 0, primaryInert: false, ov: 0 },
    );
    for (const [mw, mh] of [[443, 862], [375, 812]] as const) {
      await setVp(mw, mh, true);
      const hm = await measureSplit('#agents', '#pane-agents', '#pane-agents-detail');
      assert.equal(hm.mobileAttr, 'true', `human ${mw} stack`);
      assert.equal(hm.lw, 0, `human ${mw} hides primary`);
      assert.ok(hm.dw >= mw - 2 && hm.ov <= 0, `human ${mw}: ${JSON.stringify(hm)}`);
    }
    await setVp(1440, 900, false);
    await ev(`document.querySelector('#pane-agents-detail .swarm-agent-detail header').focus();`);
    await pressEscape();
    await waitFor(`window.__impWorkbench.params.peek().view === 'agents' && !window.__impWorkbench.params.peek().human && document.querySelector('#pane-agents-detail')?.hidden === true`, 'human Escape closes');
    assert.equal(
      await ev<string | null>(`await new Promise((r) => requestAnimationFrame(r)); return document.activeElement?.closest?.('.swarm-agent-row')?.getAttribute('data-agent-id') ?? null;`),
      'beta',
      'human Escape restores focus to originating trigger',
    );

    // --- ui_construct target: 'split' (focused dismiss + focus restore, then unfocused dismiss from 'pane' layer) ---
    const openConstructSplit = (id: string): Promise<void> => ev(`
      window.__impWorkbench.constructions.handleEvent({
        session_id: ${JSON.stringify(id)}, stage: 'shell', title: 'Split Doc', status_text: 'Ready',
        target: 'split', updated_at: 1,
        ui_document: { schemaVersion: 1, id: ${JSON.stringify(id)}, title: 'Split Doc', root: { id: 'root', tag: 'imp-stack', skeleton: true, children: [] } },
        ui_patches: [],
      }, { seq: 1, source: 'sse' });
    `);
    await openConstructSplit('sess-split-1');
    await waitFor(`window.__impWorkbench.constructions.isOpen()`, 'construct split 1 open');
    await ev(`
      document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="alpha"]').focus();
      window.__impWorkbench.constructions.element.querySelector('button, imp-button')?.focus();
    `);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.constructions.isOpen()`, 'focused construct split dismissed');
    assert.equal(
      await ev<string | null>(`return document.activeElement?.closest?.('.swarm-agent-row')?.getAttribute('data-agent-id') ?? null;`),
      'alpha',
      'construct split Escape restores focus to prior outside element',
    );
    await openConstructSplit('sess-split-2');
    await waitFor(`window.__impWorkbench.constructions.isOpen()`, 'construct split 2 open');
    await ev(`document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="alpha"]').focus();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.constructions.isOpen()`, 'unfocused construct split dismissed from pane layer');

    // --- Flywheel, Settings & dynamic [[ui.pages]] filter-preserving Escape ---
    await ev(`window.__impWorkbench.setParams({ view: 'flywheel', focus: 's1', executor: 'local' }, { history: 'push' });`);
    await waitFor(`window.__impWorkbench.params.peek().view === 'flywheel' && window.__impWorkbench.params.peek().focus === 's1' && Boolean(document.querySelector('#flywheel imp-flywheel-view'))`, 'flywheel focus');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus`, 'flywheel Escape clears focus');
    assert.deepEqual(
      await ev<{ view: string; executor: string }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, executor: p.executor };`),
      { view: 'flywheel', executor: 'local' },
      'flywheel Escape stays on flywheel and keeps executor filter',
    );
    const fwHistBefore = await ev<number>('return history.length;');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().executor`, 'second Escape at flywheel root clears executor filter');
    assert.deepEqual(
      await ev<{ view: string; executor: string; histDelta: number }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, executor: p.executor, histDelta: history.length - ${fwHistBefore} };`),
      { view: 'flywheel', executor: '', histDelta: 0 },
      'second Escape at flywheel root clears executor filter via replaceState',
    );
    await pressEscape();
    assert.equal(await ev<string>('return window.__impWorkbench.params.peek().view;'), 'flywheel', 'third Escape is a no-op');

    await ev(`window.__impWorkbench.setParams({ view: 'settings', section: 'models', q: 'theme' }, { history: 'push' });`);
    await waitFor(`window.__impWorkbench.params.peek().view === 'settings' && window.__impWorkbench.params.peek().section === 'models'`, 'settings section');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().section`, 'settings Escape clears section');
    assert.deepEqual(
      await ev<{ view: string; q: string }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, q: p.q };`),
      { view: 'settings', q: 'theme' },
      'settings Escape stays on settings and keeps q filter',
    );

    await ev(`
      window.__t334Unreg = window.__impWorkbench.registerPage({
        id: 'notes', plugin: 'notes_p', title: 'Notes', icon: 'file-text', nav: 'none',
        mode: 'module', layout: 'pane', widget: 'notes_p.main',
        params: ['item', 'tag'], filterParams: ['tag'], unwindParams: ['item', 'tag'],
      });
      window.__impWorkbench.setParams({ view: 'notes', item: 'n-7', tag: 'keep' }, { history: 'push' });
    `);
    await waitFor(`window.__impWorkbench.params.peek().view === 'notes' && window.__impWorkbench.params.peek().item === 'n-7'`, 'dynamic notes detail');
    await ev(`document.getElementById('views').dispatchEvent(new CustomEvent('imp-frame-chord', { bubbles: true, detail: { frameId: 'f-notes', chord: 'Escape', dir: 'prev' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().item`, 'dynamic page imp-frame-chord Escape clears item');
    assert.deepEqual(
      await ev<{ view: string; tag: string }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, tag: p.tag };`),
      { view: 'notes', tag: 'keep' },
      'dynamic page Escape keeps filterParams',
    );
    await ev(`window.__t334Unreg?.(); delete window.__t334Unreg;`);
  });

  it('2. docks Quota detail side by side at 1440, drawer at 1024, stack at 443/375 with swap, scroll, Escape, resize persistence & swipe-back', async () => {
    await setVp(1440, 900, false);
    await navigate('/?view=quota&tab=slots');
    await waitFor(`Boolean(document.querySelector('#pane-quota [data-part="slot-card"][data-bucket-key="acme:api:alpha-pool"] [data-part="slot-title-btn"]')) && Boolean(document.querySelector('#pane-quota [data-part="slot-card"][data-bucket-key="acme:api:beta-pool"] [data-part="slot-title-btn"]'))`, 'quota slots ready');

    const closed = await measureSplit('#quota', '#pane-quota', '#pane-quota-detail');
    assert.equal(closed.hidden, true);
    assert.equal(closed.dw, 0);
    assert.equal(await ev<boolean>(`return document.getElementById('pane-quota-detail').inert;`), true);

    // Track non-input layout shift (CLS) across a real pointer click opening & settling Quota detail.
    const btnPt = await ev<{ x: number; y: number }>(`
      window.__t334Cls = 0;
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) if (!e.hadRecentInput) window.__t334Cls += e.value;
      }).observe({ type: 'layout-shift', buffered: false });
      const btn = document.querySelector('#pane-quota [data-part="slot-card"][data-bucket-key="acme:api:alpha-pool"] [data-part="slot-title-btn"]');
      btn.scrollIntoView({ block: 'center' });
      const r = btn.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: btnPt.x, y: btnPt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: btnPt.x, y: btnPt.y, button: 'left', clickCount: 1 });
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota alpha docked');
    const q1440 = await measureSplit('#quota', '#pane-quota', '#pane-quota-detail');
    assert.ok(!q1440.hidden && q1440.sideBySide && q1440.lw >= 360 && q1440.dw >= 320 && q1440.scrims === 0 && !q1440.primaryInert && q1440.ov <= 0, `quota 1440: ${JSON.stringify(q1440)}`);
    const qMeta = await ev<{ pin: string; headH: number; closeH: number; padBottom: number; reserve: number; title: string; listOvY: string; detOvY: string; listScrolled: number; detScrolled: number; listStayed: number }>(`
      const qd = document.querySelector('#pane-quota-detail imp-models-quota-drawer');
      const drw = qd.querySelector('imp-drawer');
      const list = document.querySelector('#pane-quota imp-models-quota-view');
      list.scrollTop = 120;
      const listScrolled = list.scrollTop;
      drw.scrollTop = 140;
      const detScrolled = drw.scrollTop;
      const listStayed = list.scrollTop;
      const cs = getComputedStyle(drw);
      return {
        pin: drw.pin,
        headH: Math.round(drw.querySelector(':scope > .imp-drawer-head').getBoundingClientRect().height),
        closeH: Math.round(qd.querySelector('[data-part="drawer-close"]').getBoundingClientRect().height),
        padBottom: parseFloat(cs.paddingBottom) || 0,
        reserve: parseFloat(cs.getPropertyValue('--imp-reserve-bottom')) || 0,
        title: (qd.querySelector('[data-part="title"]')?.textContent || '').trim(),
        listOvY: getComputedStyle(list).overflowY,
        detOvY: cs.overflowY,
        listScrolled,
        detScrolled,
        listStayed,
      };
    `);
    assert.equal(qMeta.pin, 'docked');
    assert.equal(qMeta.title, 'Acme Alpha Pool');
    assert.ok(qMeta.headH >= 24 && qMeta.closeH >= 24, `quota chrome: ${JSON.stringify(qMeta)}`);
    assert.ok(qMeta.padBottom >= qMeta.reserve + 16, `quota reserve-bottom clearance: ${JSON.stringify(qMeta)}`);
    assert.equal(qMeta.listOvY, 'auto');
    assert.equal(qMeta.detOvY, 'auto');
    assert.ok(qMeta.listScrolled > 0 && qMeta.detScrolled > 0 && qMeta.listStayed === qMeta.listScrolled, `independent scroll: ${JSON.stringify(qMeta)}`);
    await ev(`
      document.querySelector('#pane-quota imp-models-quota-view').scrollTop = 0;
      document.querySelector('#pane-quota-detail imp-drawer').scrollTop = 0;
    `);
    await saveShot('quota-detail-1440x900-dark');
    const cls = await ev<number>(`return window.__t334Cls || 0;`);
    assert.ok(cls <= 0.01, `quota CLS ${cls} > 0.01`);
    await ev(`document.documentElement.dataset.theme = 'default'; document.documentElement.dataset.scheme = 'light'; document.documentElement.style.colorScheme = 'light';`);
    await saveShot('quota-detail-1440x900-light');
    await ev(`document.documentElement.dataset.theme = 'terminal-one-dark'; document.documentElement.dataset.scheme = 'dark'; document.documentElement.style.colorScheme = 'dark';`);

    // Docked drawer re-emits drawer events once on the owning view (zero double-bubble to #quota).
    const relayCounts = await ev<[number, number]>(`
      const view = document.querySelector('#pane-quota imp-models-quota-view');
      const split = document.getElementById('quota');
      const qd = document.querySelector('#pane-quota-detail imp-models-quota-drawer');
      let vCount = 0, sCount = 0;
      const onV = () => { vCount++; };
      const onS = () => { sCount++; };
      view.addEventListener('imp-quota-drawer-close', onV);
      split.addEventListener('imp-quota-drawer-close', onS);
      qd.dispatchEvent(new CustomEvent('imp-quota-drawer-close', { bubbles: true, composed: true, detail: { bucketKey: 'acme:api:alpha-pool', reason: 'probe' } }));
      view.removeEventListener('imp-quota-drawer-close', onV);
      split.removeEventListener('imp-quota-drawer-close', onS);
      return [vCount, sCount];
    `);
    assert.deepEqual(relayCounts, [1, 1], 'docked drawer event relays once to owner view without double-bubbling');

    // Clicking pool B in main list swaps detail in place; inner popover + 2nd Escape closes in 1 step (not back to A) & restores focus.
    await clickEl('#pane-quota [data-part="slot-card"][data-bucket-key="acme:api:beta-pool"] [data-part="slot-title-btn"]');
    await waitFor(`document.querySelector('#pane-quota-detail imp-models-quota-drawer [data-part="title"]')?.textContent?.trim() === 'Acme Beta Pool'`, 'quota swapped to beta');
    await ev(`window.__impWorkbench.setParams({ q: 'acme' }, { history: 'replace' });`);
    await openTempPopover('#pane-quota-detail imp-drawer');
    await pressEscape();
    await waitFor(`!document.getElementById('t334-pop')?.open`, 'quota popover closed');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().focus;`), 'acme:api:beta-pool', 'quota stays open after popover Escape');
    await ev(`document.getElementById('t334-pop')?.remove(); document.querySelector('#pane-quota-detail [data-part="drawer-close"]').focus();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus && !window.__impWorkbench.params.peek().model && document.getElementById('pane-quota-detail')?.hidden === true && !document.querySelector('#quota imp-models-quota-drawer')?.open`, 'quota 1-step Escape closes');
    const afterQuotaEsc = await ev<{ dw: number; q: string; tab: string; focusedBucket: string | null }>(`
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return {
        dw: Math.round(document.getElementById('pane-quota-detail').getBoundingClientRect().width),
        q: window.__impWorkbench.params.peek().q,
        tab: window.__impWorkbench.params.peek().tab,
        focusedBucket: document.activeElement?.getAttribute('data-part') === 'slot-title-btn' ? (document.activeElement.closest('[data-part="slot-card"]')?.getAttribute('data-bucket-key') ?? null) : null,
      };
    `);
    assert.deepEqual(afterQuotaEsc, { dw: 0, q: 'acme', tab: 'slots', focusedBucket: 'acme:api:beta-pool' });

    // List-focus Escape & forwarded imp-frame-chord Escape both close Quota detail.
    const alphaBtnSel = '#pane-quota [data-part="slot-card"][data-bucket-key="acme:api:alpha-pool"] [data-part="slot-title-btn"]';
    await clickEl(alphaBtnSel);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota reopened for list Esc');
    await ev(`document.querySelector('#pane-quota [data-part="slot-card"][data-bucket-key="acme:api:alpha-pool"] [data-part="slot-title-btn"]').focus();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'quota list-focus Escape');

    await clickEl(alphaBtnSel);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota reopened for frame Esc');
    await ev(`document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-test', chord: 'Escape', dir: 'prev' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'quota imp-frame-chord Escape');

    // Resize persistence across reload, drag-collapse close, and workbench.layout.reset.
    await ev(`window.__impWorkbench.setParams({ q: '', focus: 'acme:api:alpha-pool' }, { history: 'push' });`);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota open for resize');
    const storedKey = await ev<string | null>(`
      const split = document.getElementById('quota');
      split.sizes = [0.5, 0.5];
      split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { sizes: [0.5, 0.5], collapsed: [false, false] } }));
      await new Promise((r) => requestAnimationFrame(r));
      return Object.keys(localStorage).find((k) => k.endsWith('models.quota.split')) ?? null;
    `);
    assert.ok(storedKey, 'expected persisted models.quota.split key');
    const reloaded = new Promise<void>((res) => {
      let done = false;
      cdp.on('Page.loadEventFired', () => { if (!done) { done = true; res(); } });
    });
    await cdp.send('Page.reload');
    await reloaded;
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota docked after reload');
    assert.deepEqual(await ev<number[]>(`return [...document.getElementById('quota').sizes];`), [0.5, 0.5]);
    await ev(`document.getElementById('quota').dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { sizes: [1, 0], collapsed: [false, true] } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'quota drag-collapse closes');
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.layout.reset');`);
    assert.equal(await ev<string | null>(`return localStorage.getItem(${JSON.stringify(storedKey)});`), null, 'layout.reset clears models.quota.split');

    // Medium 1024x768 trailing drawer & mobile 443x862 / 375x812 full-width stack + Back, swipe-back, Escape.
    await clickEl(alphaBtnSel);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota open for breakpoints');
    await setVp(1024, 768, false);
    const q1024 = await measureSplit('#quota', '#pane-quota', '#pane-quota-detail');
    assert.deepEqual(
      { drawerAttr: q1024.drawerAttr, dw: q1024.dw, pos: q1024.pos, scrims: q1024.scrims, primaryInert: q1024.primaryInert, ov: q1024.ov },
      { drawerAttr: 'true', dw: 380, pos: 'absolute', scrims: 0, primaryInert: false, ov: 0 },
    );
    const footerGap1024 = await ev<number>(`
      const drw = document.querySelector('#pane-quota-detail imp-drawer');
      drw.scrollTop = drw.scrollHeight;
      await new Promise((r) => requestAnimationFrame(r));
      const ft = drw.querySelector('[data-part="drawer-footer"]').getBoundingClientRect();
      const ob = document.querySelector('#pane-bottombar imp-omnibox').getBoundingClientRect();
      const gap = Math.round(ob.top - ft.bottom);
      drw.scrollTop = 0;
      return gap;
    `);
    assert.ok(footerGap1024 >= 12, `1024x768 quota drawer footer must clear floating omnibox at max scroll (gap=${footerGap1024})`);
    await saveShot('quota-detail-1024x768-dark');

    for (const [mw, mh] of [[443, 862], [375, 812]] as const) {
      await setVp(mw, mh, true);
      const qm = await measureSplit('#quota', '#pane-quota', '#pane-quota-detail');
      const mobChrome = await ev<{ headDisp: string; closeDisp: string; mobileDocked: string }>(`
        const qd = document.querySelector('#pane-quota-detail imp-models-quota-drawer');
        return {
          headDisp: getComputedStyle(qd.querySelector('imp-drawer > .imp-drawer-head')).display,
          closeDisp: getComputedStyle(qd.querySelector('[data-part="drawer-close"]')).display,
          mobileDocked: qd.dataset.mobileDocked || '',
        };
      `);
      assert.equal(qm.mobileAttr, 'true', `quota ${mw} mobileDetail`);
      assert.equal(qm.lw, 0, `quota ${mw} hides primary`);
      assert.ok(qm.dw >= mw - 2 && qm.scrims === 0 && qm.ov <= 0, `quota ${mw}: ${JSON.stringify(qm)}`);
      assert.deepEqual(mobChrome, { headDisp: 'none', closeDisp: 'none', mobileDocked: 'true' });
      await saveShot(`quota-detail-${mw}x${mh}-dark`);
    }

    // Mobile hardware-keyboard Escape closes and restores focus to trigger.
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'mobile Escape closes quota');
    assert.equal(
      await ev<string | null>(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); return document.activeElement?.getAttribute('data-part') === 'slot-title-btn' ? (document.activeElement.closest('[data-part="slot-card"]')?.getAttribute('data-bucket-key') ?? null) : null;`),
      'acme:api:alpha-pool',
      'mobile Escape restores focus to quota trigger',
    );

    // Mobile left-edge swipe-back closes quota detail.
    await clickEl(alphaBtnSel);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota reopen for swipe');
    await ev(`
      const dp = document.getElementById('pane-quota-detail');
      const r = dp.getBoundingClientRect();
      dp.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'touch', isPrimary: true, clientX: r.left + 8, clientY: r.top + 120, bubbles: true }));
      dp.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, pointerType: 'touch', isPrimary: true, clientX: r.left + 100, clientY: r.top + 124, bubbles: true }));
    `);
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'mobile swipe-back closes quota');

    // Mobile Back button closes quota detail.
    await clickEl(alphaBtnSel);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota reopen for Back');
    await ev(`document.getElementById('imp-wb-btn-back').click();`);
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'mobile Back closes quota');

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join('; ')}`);
  });

  it('3. clears active filters on Escape across views, preserves drafts/routes/focus & guards IME at 1440x900 and 443x862 (task-392)', async () => {
    const errStart = errors.length;
    const assertValidFocus = async (label: string, forbidEditable = false): Promise<void> => {
      const info = await ev<{ ok: boolean; tag: string; editable: boolean; hidden: boolean }>(`
        const ae = document.activeElement;
        if (!ae || !ae.isConnected || ae === document.body || ae === document.documentElement) {
          return { ok: false, tag: ae?.tagName ?? 'null', editable: false, hidden: false };
        }
        const hidden = Boolean(ae.hidden || ae.closest('[hidden]') || getComputedStyle(ae).display === 'none');
        const editable = ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA' || ae.isContentEditable;
        return { ok: !hidden, tag: ae.tagName, editable, hidden };
      `);
      assert.equal(info.ok, true, `${label}: focus must stay connected/visible/non-body (${JSON.stringify(info)})`);
      if (forbidEditable) assert.equal(info.editable, false, `${label}: must not auto-focus editable (${JSON.stringify(info)})`);
    };
    const assertNoopGuards = async (targetSel: string, checkExpr: string, label: string): Promise<void> => {
      await ev(`
        const t = document.querySelector(${JSON.stringify(targetSel)}) || document;
        t.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
        t.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', keyCode: 229, bubbles: true, cancelable: true }));
        t.dispatchEvent(new KeyboardEvent('keydown', { key: 'Process', code: 'Escape', bubbles: true, cancelable: true }));
        t.dispatchEvent(new KeyboardEvent('keydown', { key: 'Dead', code: 'Escape', bubbles: true, cancelable: true }));
        const prev = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
        prev.preventDefault();
        t.dispatchEvent(prev);
      `);
      for (const mod of [1, 2, 4, 8]) await pressEscape(mod); // Alt, Ctrl, Meta, Shift
      assert.equal(await ev<boolean>(`return Boolean(${checkExpr});`), true, `${label}: IME/modifier/defaultPrevented must be no-op`);
    };

    await setVp(1440, 900, false);

    // --- 1. Chat + Thread full ladder: overlay -> ? popup -> detail filter -> detail close -> primary filter -> no-op ---
    await navigate(`/?view=chat&channel=main&filter=waiting,unread&q=Anchor&thread=${encodeURIComponent(threadId)}`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"] article[data-message-id]'))`, 'chat+thread filtered ready');
    await ev(`
      const { findPageSearch } = await import('@imp/components/omnibox_search.js');
      const thSrc = findPageSearch(document.querySelector('#pane-chat-detail'));
      if (!thSrc?.applyFilter) throw new Error('missing thread PageSearchSource');
      thSrc.applyFilter('no-such-reply-xyz');
    `);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail [data-action="clear-thread-filter"]') && !document.querySelector('#pane-chat-detail [data-part="thread-filter-empty"]')?.hidden)`, 'thread empty filter visible');
    await assertNoopGuards('#pane-chat-detail .swarm-thread', `document.querySelector('#pane-chat-detail .swarm-thread')?.dataset.filterActive === 'true'`, 'thread filter');

    // Overlay closes first, keeping thread filter + thread + chat filter.
    await openTempPopover('#pane-chat-detail .swarm-thread');
    await pressEscape();
    await waitFor(`!document.getElementById('t334-pop')?.open`, 'ladder popover closed');
    await ev(`document.getElementById('t334-pop')?.remove();`);
    assert.equal(await ev<string>(`return document.querySelector('#pane-chat-detail .swarm-thread')?.dataset.filterActive ?? '';`), 'true');

    // ? page-search popup closes next, keeping thread filter + thread + chat filter.
    await ev(`document.querySelector('#pane-bottombar imp-omnibox').openBrowse('?');`);
    await waitFor(`Boolean(document.querySelector('#pane-bottombar imp-omnibox[data-page-search]'))`, 'ladder ? popup open');
    await pressEscape();
    await waitFor(`!document.querySelector('#pane-bottombar imp-omnibox[data-page-search]')`, 'ladder ? popup closed');
    assert.equal(await ev<string>(`return document.querySelector('#pane-chat-detail .swarm-thread')?.dataset.filterActive ?? '';`), 'true');

    // Focused detail filter (on Clear filter button) clears first, keeps thread open & valid focus.
    await ev(`document.querySelector('#pane-chat-detail [data-action="clear-thread-filter"]').focus();`);
    await pressEscape();
    await waitFor(`!document.querySelector('#pane-chat-detail .swarm-thread')?.dataset.filterActive`, 'ladder thread filter cleared');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().thread;`), threadId, 'thread stays open after clearing thread filter');
    await assertValidFocus('thread filter clear');

    // Next Escape closes thread, preserving primary Chat q + filter.
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().thread`, 'ladder thread closed');
    assert.deepEqual(
      await ev<{ q: string; filter: string }>(`const p = window.__impWorkbench.params.peek(); return { q: p.q, filter: p.filter };`),
      { q: 'Anchor', filter: 'waiting,unread' },
    );

    // Next Escape while focused on active-filter Clear pill clears primary Chat q + filter via replaceState & keeps valid focus.
    await waitFor(`Boolean(document.querySelector('[data-part="active-filters"]:not([hidden]) [data-action="clear-active-filter"][data-scope-id="chat"]'))`, 'chat pill visible');
    const chatHist = await ev<number>(`document.querySelector('[data-action="clear-active-filter"][data-scope-id="chat"]').focus(); return history.length;`);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('filter') && !document.querySelector('[data-part="active-filters"]:not([hidden])')`, 'ladder chat filter cleared');
    assert.equal(await ev<number>('return history.length;'), chatHist, 'chat filter clear uses replaceState');
    await assertValidFocus('chat pill Escape clear');

    // Final Escape is a strict no-op (not defaultPrevented, URL unchanged).
    const chatNoop = await ev<{ prevented: boolean; href: string }>(`
      const e = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
      document.dispatchEvent(e);
      return { prevented: e.defaultPrevented, href: location.search };
    `);
    assert.equal(chatNoop.prevented, false, 'Escape with no active filter is a no-op');

    // --- 2. Omnibox draft safety (with focus-scope preemptor already armed!) + non-filter input + channel preservation ---
    await dsSeedChannel(baseUrl, { name: 'ops', description: 'Release operations' });
    await navigate('/?view=chat&channel=ops&filter=unread&q=%23ui');
    await waitFor(`window.__impWorkbench.params.peek().channel === 'ops' && window.__impWorkbench.params.peek().q === '#ui' && window.__impWorkbench.params.peek().filter === 'unread' && Boolean(document.querySelector('#pane-chat [data-imp-page-search]'))`, 'ops channel filtered ready');
    await openTempPopover('#pane-chat');
    await pressEscape();
    await waitFor(`!document.getElementById('t334-pop')?.open`, 'ops popover closed (arms focus-scope preemptor)');
    await ev(`
      document.getElementById('t334-pop')?.remove();
      document.querySelector('#pane-bottombar imp-omnibox').openAndFocus();
    `);
    await cdp.send('Input.insertText', { text: 'keep my prose draft' });
    await waitFor(`document.querySelector('#pane-bottombar imp-omnibox')?.value === 'keep my prose draft'`, 'draft typed');
    assert.deepEqual(
      await ev<{ ch: string; q: string; filter: string }>(`const p = window.__impWorkbench.params.peek(); return { ch: p.channel, q: p.q, filter: p.filter };`),
      { ch: 'ops', q: '#ui', filter: 'unread' },
      'ops channel & filters remain set before Escape',
    );
    await pressEscape();
    const afterDraftEsc1 = await ev<{ val: string; focused: boolean; q: string; filter: string }>(`
      const box = document.querySelector('#pane-bottombar imp-omnibox');
      const p = window.__impWorkbench.params.peek();
      return { val: box.value, focused: box.contains(document.activeElement), q: p.q, filter: p.filter };
    `);
    assert.deepEqual(afterDraftEsc1, { val: 'keep my prose draft', focused: false, q: '#ui', filter: 'unread' }, '1st Escape blurs omnibox keeping draft & filter');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().q && !window.__impWorkbench.params.peek().filter`, '2nd Escape clears chat filter');
    assert.deepEqual(
      await ev<{ val: string; channel: string }>(`return { val: document.querySelector('#pane-bottombar imp-omnibox').value, channel: window.__impWorkbench.params.peek().channel };`),
      { val: 'keep my prose draft', channel: 'ops' },
      'draft & channel preserved after clearing filter',
    );
    await ev(`
      window.__impWorkbench.omnibox.flushActiveDraft();
      window.__impWorkbench.drafts.flush();
      await new Promise((r) => setTimeout(r, 150));
    `);

    // Forwarded imp-frame-chord Escape clears Chat filter.
    await ev(`window.__impWorkbench.setParams({ view: 'chat', channel: 'ops', q: 'framed' }, { history: 'replace' });`);
    await waitFor(`window.__impWorkbench.params.peek().q === 'framed'`, 'framed q set');
    await ev(`document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-test', chord: 'Escape', dir: 'prev' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().q`, 'imp-frame-chord cleared chat q');

    // --- 3. Tasks: task detail -> q/status/filter/tag clear keeping tab ---
    await navigate(`/?view=tasks&tab=pipeline&q=${encodeURIComponent('#ui alpha')}&status=in_progress&filter=needs_you&task=${encodeURIComponent(childTaskId)}`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail-title'))`, 'tasks filtered detail ready');
    await ev(`document.activeElement?.blur?.();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().task`, 'tasks detail closed');
    assert.equal(await ev<string>('return window.__impWorkbench.params.peek().filter;'), 'needs_you', 'tasks detail close keeps filter');
    const taskHist = await ev<number>('return history.length;');
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('status') && !new URLSearchParams(location.search).get('filter')`, 'tasks filters cleared');
    assert.deepEqual(
      await ev<{ view: string; tab: string; d: number }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, tab: p.tab, d: history.length - ${taskHist} };`),
      { view: 'tasks', tab: 'pipeline', d: 0 },
    );

    // --- 4. Agents: status + q clear ---
    await navigate('/?view=agents&status=working&q=alpha');
    await waitFor(`Boolean(document.querySelector('#pane-agents [data-imp-page-search]'))`, 'agents ready');
    await ev(`document.activeElement?.blur?.();`);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('status')`, 'agents filters cleared');

    // --- 4b. Flywheel: focus unwind keeps executor/source/window -> Escape clears facets (replaceState) -> no-op ---
    await navigate('/?view=flywheel&window=4d&focus=s1&executor=local&source=ci');
    await waitFor(`Boolean(document.querySelector('#flywheel [data-imp-page-search]'))`, 'flywheel ready');
    await ev(`document.activeElement?.blur?.();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus`, 'flywheel focus unwound');
    assert.deepEqual(
      await ev<{ ex: string; src: string; win: string }>(`const p = window.__impWorkbench.params.peek(); return { ex: p.executor, src: p.source, win: p.window };`),
      { ex: 'local', src: 'ci', win: '4d' },
      'flywheel focus unwind preserves executor, source & window',
    );
    const fwHist = await ev<number>('return history.length;');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().executor && !window.__impWorkbench.params.peek().source`, 'flywheel facets cleared');
    assert.deepEqual(
      await ev<{ view: string; win: string; d: number }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, win: p.window, d: history.length - ${fwHist} };`),
      { view: 'flywheel', win: '4d', d: 0 },
      'flywheel filter clear preserves view & window via replaceState',
    );
    const fwNoop = await ev<boolean>(`const e = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }); document.dispatchEvent(e); return e.defaultPrevented;`);
    assert.equal(fwNoop, false, 'flywheel Escape with no active filter is a no-op');

    // --- 4c. Dynamic [[ui.pages]] without PageSearchSource: imp-frame-chord unwinds item then clears filterParam ---
    await ev(`
      window.__t392Unreg = window.__impWorkbench.registerPage({
        id: 'notes', plugin: 'notes_p', title: 'Notes', icon: 'file-text', nav: 'none',
        mode: 'module', layout: 'pane', widget: 'notes_p.main',
        params: ['item', 'tag'], filterParams: ['tag'], unwindParams: ['item', 'tag'],
      });
      window.__impWorkbench.setParams({ view: 'notes', item: 'n-7', tag: 'keep' }, { history: 'push' });
    `);
    await waitFor(`window.__impWorkbench.params.peek().view === 'notes' && window.__impWorkbench.params.peek().item === 'n-7'`, 'dynamic notes detail');
    await ev(`document.getElementById('views').dispatchEvent(new CustomEvent('imp-frame-chord', { bubbles: true, cancelable: true, detail: { frameId: 'f-notes', chord: 'Escape', dir: 'prev' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().item`, 'dynamic notes item unwound');
    assert.equal(await ev<string>('return window.__impWorkbench.params.peek().tag;'), 'keep');
    await ev(`document.getElementById('views').dispatchEvent(new CustomEvent('imp-frame-chord', { bubbles: true, cancelable: true, detail: { frameId: 'f-notes', chord: 'Escape', dir: 'prev' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().tag`, 'dynamic notes tag cleared via fallback');
    await ev(`window.__t392Unreg?.(); delete window.__t392Unreg;`);

    // --- 5. Views (when bundled): catalog origin/status/q (unfocused + focused) & dashboard surface filter, keeping tab & workbench ---
    if ((await dsEnabledPlugins(baseUrl)).has('views')) {
    await navigate('/?view=views&tab=catalog&workbench=wb-1&origin=plugin&status=trashed&q=zzz');
    await waitFor(`Boolean(document.querySelector('[data-action="clear-filters"]'))`, 'views filtered empty ready');
    const vwHist = await ev<number>(`document.querySelector('[data-action="clear-filters"]').focus(); return history.length;`);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('origin') && !new URLSearchParams(location.search).get('status') && !new URLSearchParams(location.search).get('q') && Boolean(document.querySelector('.vw-row'))`, 'views catalog cleared');
    assert.deepEqual(
      await ev<{ tab: string; wb: string; d: number }>(`const u = new URLSearchParams(location.search); return { tab: u.get('tab') ?? '', wb: u.get('workbench') ?? '', d: history.length - ${vwHist} };`),
      { tab: 'catalog', wb: 'wb-1', d: 0 },
    );
    await assertValidFocus('views catalog clear');
    await ev(`
      const inp = document.querySelector('[data-part="catalog-search"] input');
      inp.focus();
      inp.value = 'origin:builtin';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    `);
    await waitFor(`document.querySelector('[data-part="catalog-search"]')?.active === true`, 'views focused filter active');
    await pressEscape();
    await waitFor(`document.querySelector('[data-part="catalog-search"]')?.value === '' && !new URLSearchParams(location.search).get('origin')`, 'views focused Escape cleared');
    // Dashboard surface filter resets to grid keeping tab & workbench.
    await ev(`window.__impWorkbench.setParams({ view: 'views', tab: 'dashboard', workbench: 'wb-1' }, { history: 'replace' });`);
    await waitFor(`Boolean(document.querySelector('[data-part="dash-surface-filter"]'))`, 'views dashboard ready');
    await ev(`
      const sel = document.querySelector('[data-part="dash-surface-filter"]');
      sel.value = 'all';
      sel.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { value: 'all' } }));
      document.activeElement?.blur?.();
    `);
    await pressEscape();
    await waitFor(`document.querySelector('[data-part="dash-surface-filter"]')?.value === 'grid'`, 'views dashboard surface reset to grid');
    assert.equal(await ev<string>('return window.__impWorkbench.params.peek().tab;'), 'dashboard');
    assert.equal(await ev<string>('return window.__impWorkbench.params.peek().workbench;'), 'wb-1');
    }

    // --- 6. Quota: legacy tab=models normalization + unfocused & focused query reset (replaceState) ---
    await navigate('/?view=quota&tab=models&q=alpha');
    await waitFor(`window.__impWorkbench.params.peek().tab === 'slots' && Boolean(document.querySelector('#pane-quota imp-models-quota-view[data-scope="shared-slot"] [data-part="search"]:not([hidden])'))`, 'quota slots filtered ready');
    const qHist = await ev<number>(`
      document.activeElement?.blur?.();
      return history.length;
    `);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && document.querySelector('#pane-quota imp-models-quota-view')?.query === ''`, 'quota unfocused cleared');
    assert.deepEqual(
      await ev<{ tab: string; d: number }>(`return { tab: window.__impWorkbench.params.peek().tab, d: history.length - ${qHist} };`),
      { tab: 'slots', d: 0 },
    );
    await ev(`
      window.__impWorkbench.setParams({ view: 'quota', tab: 'slots', q: 'beta' }, { history: 'replace' });
      const v = document.querySelector('#pane-quota imp-models-quota-view');
      v.querySelector('[data-part="search"] input').focus();
    `);
    await pressEscape(8); // Shift+Escape must not clear <imp-input type="search">
    assert.equal(await ev<string>(`return document.querySelector('#pane-quota imp-models-quota-view').query;`), 'beta', 'Shift+Escape ignored in quota search');
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && document.querySelector('#pane-quota imp-models-quota-view')?.query === ''`, 'quota focused cleared');

    // --- 7. Settings: q + modifiedOnly clear (unfocused + focused) restoring pre-filter collapse state ---
    await navigate('/?view=settings');
    await waitFor(`(() => { const s = window.__impWorkbench?.settingsSnapshot.peek(); return Boolean(s && Array.isArray(s.sections) && !(s.sections.length === 1 && s.sections[0]?.id === '__values__')); })()`, 'settings snapshot ready');
    await ev(`
      const secs = ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark' }))};
      const sig = window.__impWorkbench.settingsSnapshot;
      const norm = (s) => (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) ? { ...s, sections: secs } : s;
      if (!sig.__dsPinned) {
        const d = Object.getOwnPropertyDescriptor(sig, 'value');
        Object.defineProperty(sig, 'value', { get: d.get, set: (x) => d.set.call(sig, norm(x)), configurable: true });
        sig.__dsPinned = true;
      }
      sig.value = sig.peek();
      window.__impWorkbench.setParams({ view: 'settings', q: '', modified: '', section: '' }, { history: 'replace' });
    `);
    await waitFor(`Boolean(document.querySelector('#settings [data-disc-key="cat:appearance"]')) && !window.__impWorkbench.params.peek().q && !window.__impWorkbench.params.peek().modified`, 'settings ready');
    const preExpanded = await ev<string | null>(`return document.querySelector('#settings [data-disc-key="cat:appearance"]')?.getAttribute('aria-expanded');`);
    await ev(`window.__impWorkbench.setParams({ view: 'settings', q: 'theme', modified: '1' }, { history: 'replace' }); document.activeElement?.blur?.();`);
    await waitFor(`window.__impWorkbench.params.peek().q === 'theme' && window.__impWorkbench.params.peek().modified === '1'`, 'settings filtered');
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('modified')`, 'settings unfocused cleared');
    assert.equal(
      await ev<string | null>(`return document.querySelector('#settings [data-disc-key="cat:appearance"]')?.getAttribute('aria-expanded');`),
      preExpanded,
      'settings restores pre-filter collapse state',
    );
    await ev(`
      window.__impWorkbench.setParams({ view: 'settings', q: 'theme', modified: '1' }, { history: 'replace' });
      document.querySelector('#settings .imp-wb-settings-filter input').focus();
    `);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('modified') && document.querySelector('#settings .imp-wb-settings-filter')?.value === ''`, 'settings focused cleared q + modified');

    // --- 8. Drafts: focused & unfocused q clear + Clear button focus recovery, draft intact ---
    await navigate('/?view=drafts&q=no-match-xyz');
    await waitFor(`Boolean(document.querySelector('[data-widget="workbench.drafts"] [data-part="drafts-filter"]') && !document.querySelector('[data-action="clear-drafts-filter"]')?.hidden)`, 'drafts filtered ready');
    await assertNoopGuards('[data-part="drafts-filter"]', `new URLSearchParams(location.search).get('q') === 'no-match-xyz'`, 'drafts filter');
    await ev(`document.querySelector('[data-action="clear-drafts-filter"]').focus();`);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q')`, 'drafts unfocused q cleared');
    await waitFor(`document.querySelectorAll('[data-part="draft-row"]').length >= 1`, 'drafts row restored after clear');
    await assertValidFocus('drafts Clear button Escape');
    await ev(`
      const q = document.querySelector('[data-part="drafts-filter"]');
      q.focus();
      q.value = 'no-match-2';
      q.dispatchEvent(new Event('input', { bubbles: true }));
    `);
    await waitFor(`new URLSearchParams(location.search).get('q') === 'no-match-2'`, 'drafts focused q set');
    await pressEscape(8);
    assert.equal(await ev<string>(`return document.querySelector('[data-part="drafts-filter"]').value;`), 'no-match-2', 'Shift+Escape ignored in focused drafts search');
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q') && document.querySelector('[data-part="drafts-filter"]')?.value === '' && document.activeElement === document.querySelector('[data-part="drafts-filter"]')`, 'drafts focused Escape cleared immediately');

    // --- 9. Mobile 443x862: Chat+Thread ladder & Drafts/Views without soft-keyboard autofocus ---
    await setVp(443, 862, true);
    await navigate(`/?view=chat&filter=waiting&q=Anchor&thread=${encodeURIComponent(threadId)}`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"] article[data-message-id]'))`, 'mobile chat+thread ready');
    await ev(`
      const { findPageSearch } = await import('@imp/components/omnibox_search.js');
      findPageSearch(document.querySelector('#pane-chat-detail')).applyFilter('nope-mob');
      document.activeElement?.blur?.();
    `);
    await waitFor(`document.querySelector('#pane-chat-detail .swarm-thread')?.dataset.filterActive === 'true'`, 'mobile thread filter active');
    await pressEscape();
    await waitFor(`!document.querySelector('#pane-chat-detail .swarm-thread')?.dataset.filterActive`, 'mobile thread filter cleared');
    assert.equal(await ev<string>('return window.__impWorkbench.params.peek().thread;'), threadId);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().thread`, 'mobile thread closed');
    assert.equal(await ev<string>('return window.__impWorkbench.params.peek().filter;'), 'waiting');
    await waitFor(`Boolean(document.querySelector('[data-action="clear-active-filter"][data-scope-id="chat"]'))`, 'mobile chat pill');
    await ev(`document.querySelector('[data-action="clear-active-filter"][data-scope-id="chat"]').focus();`);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('filter') && !new URLSearchParams(location.search).get('q')`, 'mobile chat filter cleared');
    await assertValidFocus('mobile chat pill clear', true);

    await navigate('/?view=drafts&q=mob-miss');
    await waitFor(`Boolean(document.querySelector('[data-action="clear-drafts-filter"]:not([hidden])'))`, 'mobile drafts filtered');
    await ev(`document.querySelector('[data-action="clear-drafts-filter"]').focus();`);
    await pressEscape();
    await waitFor(`!new URLSearchParams(location.search).get('q')`, 'mobile drafts cleared');
    await assertValidFocus('mobile drafts clear', true);

    if ((await dsEnabledPlugins(baseUrl)).has('views')) {
      await navigate('/?view=views&tab=catalog&workbench=wb-1&origin=plugin&status=trashed&q=mob-zzz');
      await waitFor(`Boolean(document.querySelector('[data-action="clear-filters"]'))`, 'mobile views filtered');
      await ev(`document.querySelector('[data-action="clear-filters"]').focus();`);
      await pressEscape();
      await waitFor(`!new URLSearchParams(location.search).get('origin') && !new URLSearchParams(location.search).get('status') && !new URLSearchParams(location.search).get('q') && new URLSearchParams(location.search).get('workbench') === 'wb-1' && Boolean(document.querySelector('.vw-row'))`, 'mobile views cleared');
      await assertValidFocus('mobile views clear', true);
    }

    assert.deepEqual(errors.slice(errStart), [], `unexpected runtime/HTTP errors: ${errors.slice(errStart).join('; ')}`);
  });

  it('4. Back closes an open dialog, drawer or phone popover before leaving the page, then leaves on the next Back', async () => {
    for (const [tag, mobile] of [['imp-dialog', true], ['imp-drawer', true], ['imp-popover', true], ['imp-dialog', false]] as const) {
      await (mobile ? setVp(390, 844, true) : setVp(1440, 900, false));
      await navigate('/?view=settings');
      await waitFor(`Boolean(window.__impWorkbench)`, `${tag}: settings ready`);
      await ev(`window.__impWorkbench.navigateView('agents');`);
      await waitFor(`new URL(location.href).searchParams.get('view') === 'agents'`, `${tag}: agents open`);
      if (tag === 'imp-popover') await openTempPopover('#pane-topbar');
      else {
        await ev(`
          const el = document.createElement('${tag}');
          el.id = 't334-pop';
          el.title = 'Back check';
          document.body.append(el);
          el.show();
        `);
      }
      await waitFor(`Boolean(document.getElementById('t334-pop')?.open)`, `${tag}: overlay open`);
      await ev(`history.back();`);
      await waitFor(`!document.getElementById('t334-pop')?.open`, `${tag}: first Back closes overlay`);
      assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().view;`), 'agents', `${tag}: first Back stays on page`);
      await ev(`document.getElementById('t334-pop')?.remove(); history.back();`);
      await waitFor(`window.__impWorkbench.params.peek().view === 'settings'`, `${tag}: second Back leaves page`);
    }
  });
});
