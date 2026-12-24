// Real-server CDP regression test for unified layered Escape-to-close detail and
// responsive side-by-side list-detail panes across Chat, Tasks, Agents (agent +
// human), Quota, Flywheel, Settings, and ui_construct (task-334).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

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
    else if (k === 'meta' && typeof v === 'string') out[k] = { Json: JSON.parse(v) };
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
  const postJson = async (path: string, body: unknown): Promise<Record<string, unknown>> => {
    const res = await fetch(`${baseUrl}${path}`, {
      method: 'POST',
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify(body),
    });
    const text = await res.text();
    assert.ok(res.ok, `POST ${path} failed (${res.status}): ${text}`);
    return JSON.parse(text) as Record<string, unknown>;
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
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n', { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'), XDG_CONFIG_HOME: join(srvTmp, 'xdg'), XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    srv = spawn(IMP_BIN, ['ui', '--config', cfg, '--store', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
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
    const rootMsg = await postJson('/api/reply', { body: 'Anchor thread for Escape parity', channel: 'main' });
    threadId = String((rootMsg['message'] as { id?: string } | undefined)?.id ?? rootMsg['id'] ?? '');
    assert.ok(threadId, 'missing threadId');
    await postJson('/api/reply', { body: 'First reply inside thread', channel: 'main', thread_id: threadId });

    const pTask = await postJson('/api/tasks', { title: 'Parent workstream Escape', status: 'in_progress', owner: 'agent:alpha' });
    parentTaskId = String((pTask['task'] as { id?: string } | undefined)?.id ?? pTask['id'] ?? '');
    const cTask = await postJson('/api/tasks', { title: 'Child task alpha', status: 'in_progress', owner: 'agent:alpha', parent_id: parentTaskId });
    childTaskId = String((cTask['task'] as { id?: string } | undefined)?.id ?? cTask['id'] ?? '');
    const sTask = await postJson('/api/tasks', { title: 'Sibling task beta', status: 'todo', owner: 'agent:beta' });
    secondTaskId = String((sTask['task'] as { id?: string } | undefined)?.id ?? sTask['id'] ?? '');

    assert.equal((await fetch(`${baseUrl}/api/models/catalog`)).status, 200);
    assert.equal((await fetch(`${baseUrl}/api/quota/summary?window=24h`)).status, 200);
    assert.equal((await fetch(`${baseUrl}/api/usage/series?window=24h`)).status, 200);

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
    await postJson('/api/commit', {
      client_op_id: `t334-seed-${now}`,
      preconditions: [],
      ops: [
        ...models.map((m) => ({ TablePut: { table: 'models', pk: { Text: String(m['id']) }, values: sqlRow(m) } })),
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
    });

    const telDb = new DatabaseSync(join(srvTmp, 'data', 'telemetry.db'));
    try {
      telDb.exec(`
        CREATE TABLE IF NOT EXISTS quota_profiles (
          bucket_key TEXT NOT NULL,
          provider TEXT,
          surface TEXT,
          bucket_id TEXT,
          rollup_group TEXT,
          display_name TEXT NOT NULL,
          pool_kind TEXT NOT NULL,
          sharing_scope TEXT NOT NULL,
          stale_after_ms INTEGER NOT NULL,
          updated_ms INTEGER NOT NULL,
          errors_429_tracked INTEGER NOT NULL,
          circuit_open_until_ms INTEGER,
          constraints TEXT NOT NULL,
          health_signals TEXT,
          meta TEXT,
          version INTEGER NOT NULL DEFAULT 1,
          updated_at INTEGER NOT NULL DEFAULT 0,
          PRIMARY KEY (bucket_key)
        );
      `);
      const profiles = [
        { bucket_key: 'acme:api:alpha-pool', bucket_id: 'alpha-pool', display_name: 'Acme Alpha Pool', rem: 740, frac: 0.74, members: alphaMembers },
        { bucket_key: 'acme:api:beta-pool', bucket_id: 'beta-pool', display_name: 'Acme Beta Pool', rem: 380, frac: 0.38, members: betaMembers },
      ];
      for (const p of profiles) {
        const row: Record<string, string | number> = {
          bucket_key: p.bucket_key,
          provider: 'acme',
          surface: 'api',
          bucket_id: p.bucket_id,
          display_name: p.display_name,
          pool_kind: 'model',
          sharing_scope: 'isolated',
          stale_after_ms: 900_000,
          errors_429_tracked: 1,
          constraints: JSON.stringify([{
            kind: 'rolling_budget', id: 'primary', window_ms: 5 * 3_600_000, unit: 'requests',
            limit_units: 1000, remaining_units: p.rem, remaining_fraction: p.frac,
            reset_at_ms: now + 3 * 3_600_000, burn_pct_per_hr: 5.2,
          }]),
          health_signals: JSON.stringify({ errors_429_tracked: true, user_quota_429_count_1h: 0 }),
          meta: JSON.stringify({ member_models: p.members }),
          updated_ms: now - 15_000,
          version: 1,
          updated_at: now - 15_000,
        };
        const cols = Object.keys(row);
        telDb.prepare(`INSERT OR REPLACE INTO quota_profiles (${cols.join(', ')}) VALUES (${cols.map(() => '?').join(', ')})`).run(...cols.map((c) => row[c]!));
      }
      telDb.prepare('INSERT INTO events (kind, actor, target, payload, created_at) VALUES (?, ?, ?, ?, ?)')
        .run('table.put', 'seed', 'quota_profiles', '{}', now);
    } finally {
      telDb.close();
    }
    const qsRes = await fetch(`${baseUrl}/api/quota/summary?force=1`);
    assert.equal(qsRes.status, 200);
    const qsJson = (await qsRes.json()) as { quota_profiles?: unknown[] };
    assert.equal(qsJson.quota_profiles?.length, 2, `expected 2 seeded quota_profiles, got ${JSON.stringify(qsJson)}`);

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

    // Inner popover closes first without double-closing thread (and blocks forwarded imp-frame-key Escape).
    await openTempPopover('#pane-chat-detail .swarm-thread');
    await ev(`document.dispatchEvent(new CustomEvent('imp-frame-key', { detail: { key: 'Escape' } }));`);
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().thread;`), threadId, 'imp-frame-key blocked by popover');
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
    await navigate('/?view=tasks&tab=global');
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

    // Stepwise task -> focus unwind (including forwarded imp-frame-key Escape).
    await ev(`window.__impWorkbench.setParams({ view: 'tasks', tab: 'explore', focus: ${JSON.stringify(parentTaskId)}, task: ${JSON.stringify(childTaskId)} }, { history: 'push' });`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail-title'))`, 'explore task+focus open');
    await ev(`document.dispatchEvent(new CustomEvent('imp-frame-key', { detail: { chord: 'Escape' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().task && window.__impWorkbench.params.peek().focus === ${JSON.stringify(parentTaskId)}`, 'imp-frame-key Escape closes task keeping focus');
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
    await waitFor(`window.__impWorkbench.params.peek().view === 'flywheel' && window.__impWorkbench.params.peek().focus === 's1'`, 'flywheel focus');
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus`, 'flywheel Escape clears focus');
    assert.deepEqual(
      await ev<{ view: string; executor: string }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, executor: p.executor };`),
      { view: 'flywheel', executor: 'local' },
      'flywheel Escape stays on flywheel and keeps executor filter',
    );
    await pressEscape();
    assert.deepEqual(
      await ev<{ view: string; executor: string }>(`const p = window.__impWorkbench.params.peek(); return { view: p.view, executor: p.executor };`),
      { view: 'flywheel', executor: 'local' },
      'second Escape at flywheel root stops without clobbering filter',
    );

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
    await navigate('/?view=quota&tab=models');
    await waitFor(`Boolean(document.querySelector('#pane-quota [data-part="inspect-btn"][data-bucket-key="acme:api:alpha-pool"]')) && Boolean(document.querySelector('#pane-quota [data-part="inspect-btn"][data-bucket-key="acme:api:beta-pool"]'))`, 'quota models ready');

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
      const btn = document.querySelector('#pane-quota [data-part="inspect-btn"][data-bucket-key="acme:api:alpha-pool"]');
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
    await clickEl('#pane-quota [data-part="inspect-btn"][data-bucket-key="acme:api:beta-pool"]');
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
        focusedBucket: document.activeElement?.closest?.('[data-part="inspect-btn"]')?.getAttribute('data-bucket-key') ?? null,
      };
    `);
    assert.deepEqual(afterQuotaEsc, { dw: 0, q: 'acme', tab: 'models', focusedBucket: 'acme:api:beta-pool' });

    // List-focus Escape & forwarded imp-frame-key Escape both close Quota detail.
    const alphaBtnSel = '#pane-quota [data-part="inspect-btn"][data-bucket-key="acme:api:alpha-pool"]';
    await clickEl(alphaBtnSel);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota reopened for list Esc');
    await ev(`document.querySelector('#pane-quota [data-part="inspect-btn"][data-bucket-key="acme:api:alpha-pool"]').focus();`);
    await pressEscape();
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'quota list-focus Escape');

    await clickEl(alphaBtnSel);
    await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, 'quota reopened for frame Esc');
    await ev(`document.dispatchEvent(new CustomEvent('imp-frame-key', { detail: { key: 'Escape' } }));`);
    await waitFor(`!window.__impWorkbench.params.peek().focus && document.getElementById('pane-quota-detail')?.hidden === true`, 'quota imp-frame-key Escape');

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
      await ev<string | null>(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); return document.activeElement?.closest?.('[data-part="inspect-btn"]')?.getAttribute('data-bucket-key') ?? null;`),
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
});
