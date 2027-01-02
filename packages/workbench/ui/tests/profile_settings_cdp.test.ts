// Real-server headless CDP suite for Store-backed Settings -> Profile editing,
// inline validation, XSS safety, avatar blob upload, self-only 403/400 enforcement,
// live Chat/human-profile updates, reload persistence, and desktop/mobile layout.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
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
const SHOT_DIR = process.env['IMP_PROFILE_SHOT_DIR']?.trim() || '';

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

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
    if (m.id && pending.has(m.id)) {
      const p = pending.get(m.id)!;
      pending.delete(m.id);
      if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
      else p.res(m.result ?? {});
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
    on: (method, fn) => {
      const arr = subs.get(method) ?? [];
      arr.push(fn);
      subs.set(method, arr);
    },
    close: () => { try { ws.close(); } catch { /* ignore */ } },
  };
}

describe('Settings -> Profile (real-server CDP)', { skip: SKIP, timeout: 120_000 }, () => {
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp: Cdp;
  let srvTmp = '';
  let chrTmp = '';
  let baseUrl = '';
  let principal = 'human:owner';
  let opSeq = 0;
  let trackHttpErrors = true;
  const errors: string[] = [];
  const httpErrors: string[] = [];
  const requestedUrls: string[] = [];

  const ev = async <T = unknown>(body: string): Promise<T> => {
    const r = await cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    if (r['exceptionDetails']) {
      throw new Error(`eval failed: ${JSON.stringify(r['exceptionDetails'])}`);
    }
    return (r['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, timeoutMs = 15_000): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const ok = await ev<boolean>(`return Boolean(${expr});`).catch(() => false);
      if (ok) return;
      await sleep(75);
    }
    throw new Error(`timed out waiting for: ${label}`);
  };

  const waitReady = async (): Promise<void> => {
    await waitFor(
      `window.__impWorkbench && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="chat"]')`,
      'workbench ready',
    );
    await ev('await Promise.race([window.__impWorkbench.state.ready, new Promise((_, rej) => setTimeout(() => rej(new Error("state.ready timeout")), 15000))]); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width,
      height,
      deviceScaleFactor: mobile ? 2 : 1,
      mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', {
      enabled: mobile,
      ...(mobile ? { maxTouchPoints: 5 } : {}),
    });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const setScheme = async (scheme: 'dark' | 'light'): Promise<void> => {
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-color-scheme', value: scheme }],
    });
    await ev(`
      const el = document.documentElement;
      el.dataset.scheme = ${JSON.stringify(scheme)};
      el.style.colorScheme = ${JSON.stringify(scheme)};
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOT_DIR) return;
    mkdirSync(SHOT_DIR, { recursive: true });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    const r = await cdp.send('Page.captureScreenshot', { format: 'png' });
    const data = r['data'];
    if (typeof data === 'string') writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(data, 'base64'));
  };

  const readNode = async (id: string): Promise<Record<string, unknown> | null> => {
    const res = await fetch(`${baseUrl}/stores/default/api/v1/read`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', Origin: baseUrl },
      body: JSON.stringify({ op: 'read', read: { Node: { id } } }),
    });
    assert.equal(res.ok, true, `read ${id} failed: ${res.status}`);
    const j = (await res.json()) as { result?: { Node?: Record<string, unknown> | null } };
    return j.result?.Node ?? null;
  };

  const storeCommit = async (ops: readonly unknown[], preconditions: readonly unknown[] = []): Promise<Response> =>
    fetch(`${baseUrl}/stores/default/api/v1/commit`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', Origin: baseUrl },
      body: JSON.stringify({
        client_op_id: `profile-cdp-${++opSeq}`,
        preconditions,
        ops,
      }),
    });

  const setFieldValue = async (name: string, value: string): Promise<void> => {
    const key = name.replace(/^profile-input-/, '');
    await ev(`
      const host = document.querySelector(${JSON.stringify(`[data-profile-input="${key}"]`)});
      if (!host) throw new Error('missing ' + ${JSON.stringify(key)});
      const inner = host.querySelector('input, textarea') || host;
      const proto = inner instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
      if (setter) setter.call(inner, ${JSON.stringify(value)});
      else inner.value = ${JSON.stringify(value)};
      inner.dispatchEvent(new Event('input', { bubbles: true }));
      host.value = ${JSON.stringify(value)};
      host.dispatchEvent(new CustomEvent('imp-input', { bubbles: true, detail: { value: ${JSON.stringify(value)} } }));
    `);
  };

  const measureLayout = async (checkTouch: boolean): Promise<{
    overflowX: number;
    rootOverflowX: number;
    smallTargets: Array<{ label: string; w: number; h: number }>;
  }> => ev(`
    const docEl = document.documentElement;
    const root = document.querySelector('[data-part="profile-root"]');
    const smallTargets = [];
    if (${checkTouch ? 'true' : 'false'} && root) {
      const els = root.querySelectorAll('imp-button, imp-input input, imp-textarea textarea');
      for (const el of els) {
        if (el.closest('[hidden]')) continue;
        const r = el.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) continue;
        if (r.width < 43.5 || r.height < 43.5) {
          smallTargets.push({
            label: el.getAttribute('data-action') || el.getAttribute('name') || el.getAttribute('aria-label') || el.tagName,
            w: Math.round(r.width * 10) / 10,
            h: Math.round(r.height * 10) / 10,
          });
        }
      }
    }
    return {
      overflowX: docEl.scrollWidth - docEl.clientWidth,
      rootOverflowX: root ? root.scrollWidth - root.clientWidth : 0,
      smallTargets,
    };
  `);

  before(async () => {
    assert.ok(CHROME && IMP_BIN, 'Chrome and IMP_BIN required');
    const srvPort = await allocPort();
    baseUrl = `http://127.0.0.1:${srvPort}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-prof-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const srvCfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(srvCfg, `[ui]\ndeveloper_mode = true\nuser_name = "tester"\n`, { mode: 0o600 });
    const srvEnv: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(srvEnv)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete srvEnv[k];
    Object.assign(srvEnv, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
      IMP_SECRET_BACKEND: 'vault',
    });

    let log = '';
    srv = spawn(IMP_BIN, [
      'serve', 'ui',
      '--config', srvCfg,
      '--state', join(srvTmp, 'data', 'store.db'),
      '--bind', '127.0.0.1',
      '--port', String(srvPort),
      '--no-auth',
      '--no-hot-reload',
    ], { cwd: REPO_ROOT, env: srvEnv, stdio: ['ignore', 'pipe', 'pipe'] });
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(100);
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

    const auth = (await (await fetch(`${baseUrl}/stores/default/api/auth/status`, { headers: { Origin: baseUrl } })).json()) as { principal?: string };
    if (auth.principal) principal = auth.principal;
    assert.equal(principal, 'human:owner');

    // Seed one human message and one agent message in the default channel.
    const now = Date.now();
    const seedRes = await storeCommit([
      {
        PutNode: {
          id: 'msg-prof-human',
          tags: ['message', 'channel:main'],
          owner: principal,
          body: { author: principal, text: 'Hello from my workspace!', channel: 'main', created_ms: now - 2_000 },
        },
      },
      {
        PutNode: {
          id: 'msg-prof-agent',
          tags: ['message', 'channel:main'],
          owner: principal,
          body: { author: 'agent:lead', text: 'Welcome! Ready to help.', channel: 'main', created_ms: now - 1_000 },
        },
      },
    ]);
    assert.equal(seedRes.ok, true, `seed messages failed: ${seedRes.status} ${await seedRes.text()}`);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-prof-c-'));
    chr = spawn(CHROME, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank',
    ], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await sleep(50);
    }
    assert.ok(wsUrl, 'Chrome DevTools WS URL missing');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error' && trackHttpErrors) errors.push(`console.error: ${JSON.stringify(p['args'])}`);
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const req = p['request'] as { url?: string } | undefined;
      if (req?.url) requestedUrls.push(req.url);
    });
    cdp.on('Network.responseReceived', (p) => {
      if (!trackHttpErrors) return;
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && typeof r.status === 'number' && r.status >= 400) {
        httpErrors.push(`${r.status} ${r.url ?? ''}`);
      }
    });
  });

  after(async () => {
    cdp?.close();
    for (const proc of [chr, srv]) {
      if (proc && proc.exitCode === null) {
        proc.kill('SIGTERM');
        await Promise.race([new Promise((r) => proc.once('exit', r)), sleep(3000)]);
        if (proc.exitCode === null) {
          proc.kill('SIGKILL');
          await Promise.race([new Promise((r) => proc.once('exit', r)), sleep(1000)]);
        }
      }
    }
    for (const d of [chrTmp, srvTmp]) {
      if (d) rmSync(d, { recursive: true, force: true });
    }
  });

  it('1. loads collapsed/lazy, validates inputs, escapes XSS, uploads avatar, saves & persists across reload and live Chat', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings` });
    await waitReady();
    await setScheme('dark');
    await waitFor(`document.querySelector('[data-disc-key="cat:profile"]')`, 'cat:profile disclosure mounted');

    // Collapsed by default: lazy profile_settings.js not yet fetched or mounted.
    assert.equal(await ev<number>(`return document.querySelectorAll('[data-part="profile-root"]').length;`), 0);
    assert.equal(requestedUrls.some((u) => u.includes('profile_settings.js')), false, 'profile_settings.js stays lazy while collapsed');

    // Expand Profile and verify immutable read-only principal ID.
    await ev(`document.querySelector('[data-disc-key="cat:profile"]').click();`);
    await waitFor(`document.querySelector('[data-part="profile-form"]') && !document.querySelector('[data-part="profile-form"]').hidden`, 'profile form loaded');
    assert.equal(await ev<string>(`return document.querySelector('[data-part="profile-principal"]').textContent;`), 'human:owner');
    assert.equal(await ev<string>(`return document.querySelector('[data-part="profile-preview-name"]').textContent;`), 'tester');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-action="profile-save"]').disabled);`), true, 'Save disabled when clean');
    const fieldWiring = await ev<Array<{ name: string; w: number; labeled: boolean }>>(`
      return [...document.querySelectorAll('[data-part="profile-form"] imp-field')].map((f) => {
        const lbl = f.querySelector('label[data-part="label"]');
        const ctl = f.querySelector('input, textarea');
        return {
          name: f.getAttribute('data-field') || '',
          w: Math.round(ctl ? ctl.getBoundingClientRect().width : 0),
          labeled: Boolean(lbl && ctl && ctl.id && lbl.htmlFor === ctl.id),
        };
      });
    `);
    assert.equal(fieldWiring.length, 4);
    for (const fw of fieldWiring) {
      assert.equal(fw.labeled, true, `imp-field ${fw.name} label must wire to control: ${JSON.stringify(fw)}`);
      assert.ok(fw.w >= 200, `imp-field ${fw.name} control must span full column: ${JSON.stringify(fw)}`);
    }
    await ev(`document.querySelector('[data-section-id="profile"]').scrollIntoView({ block: 'start', behavior: 'instant' });`);
    await shot('01_before_desktop_1440_dark');

    // Capture before mobile 390x844 screenshot too.
    await setVp(390, 844, true);
    await ev(`document.querySelector('[data-section-id="profile"]').scrollIntoView({ block: 'start', behavior: 'instant' });`);
    await shot('02_before_mobile_390_dark');
    await setVp(1440, 900, false);

    // Inline validation: blank/whitespace display name, oversized name, invalid handle -> 0 commits.
    await setFieldValue('profile-input-display_name', '   ');
    await setFieldValue('profile-input-handle', 'Bad--Handle');
    await ev(`document.querySelector('[data-action="profile-save"]').click();`);
    const errs1 = await ev<{ name: string; handle: string; focused: boolean }>(`
      const nf = document.querySelector('[data-field="display_name"]');
      const hf = document.querySelector('[data-field="handle"]');
      const ni = nf.querySelector('input');
      return { name: nf.error || '', handle: hf.error || '', focused: document.activeElement === ni };
    `);
    assert.match(errs1.name, /blank/i);
    assert.match(errs1.handle, /lowercase/i);
    assert.equal(errs1.focused, true, 'first invalid field receives focus');
    assert.equal(await readNode(principal), null, 'invalid submit must not commit');

    await setFieldValue('profile-input-display_name', 'x'.repeat(129));
    assert.match(await ev<string>(`return document.querySelector('[data-field="display_name"]').error || '';`), /128/);

    // XSS sanitization: literal text only, zero injected elements or execution.
    const xss = '<img src=x onerror="window.__xss=1">';
    await setFieldValue('profile-input-display_name', xss);
    await setFieldValue('profile-input-handle', '');
    await setFieldValue('profile-input-title', xss);
    const xssCheck = await ev<{ text: string; imgs: number; fired: boolean }>(`
      const pn = document.querySelector('[data-part="profile-preview-name"]');
      const pm = document.querySelector('[data-part="profile-preview-meta"]');
      return { text: pn.textContent || '', imgs: pn.querySelectorAll('img').length + pm.querySelectorAll('img').length, fired: Boolean(window.__xss) };
    `);
    assert.equal(xssCheck.text, xss);
    assert.equal(xssCheck.imgs, 0);
    assert.equal(xssCheck.fired, false);

    // Fill real profile and upload a valid PNG avatar.
    await setFieldValue('profile-input-display_name', '  Alex Rivera  ');
    await setFieldValue('profile-input-handle', '@alex.r');
    await setFieldValue('profile-input-title', 'Systems Engineer');
    await setFieldValue('profile-input-bio', 'Building calm tools.\nSecond line.');
    await ev(`
      const c = document.createElement('canvas');
      c.width = 96; c.height = 96;
      const g = c.getContext('2d');
      g.fillStyle = '#1f5f6b';
      g.fillRect(0, 0, 96, 96);
      g.fillStyle = '#d9f0f2';
      g.beginPath(); g.arc(48, 37, 15, 0, Math.PI * 2); g.fill();
      g.beginPath(); g.arc(48, 82, 28, Math.PI, 0); g.fill();
      const blob = await new Promise((res) => c.toBlob(res, 'image/png'));
      const dt = new DataTransfer();
      dt.items.add(new File([blob], 'avatar.png', { type: 'image/png' }));
      const inp = document.querySelector('[data-part="profile-avatar-input"]');
      inp.files = dt.files;
      inp.dispatchEvent(new Event('change', { bubbles: true }));
    `);
    await waitFor(`document.querySelector('[data-part="profile-avatar"]')?.getAttribute('src')?.includes('/api/v1/blobs/')`, 'avatar uploaded');
    await waitFor(`document.querySelector('[data-part="profile-avatar"]')?.hasAttribute('data-loaded')`, 'avatar image loaded');

    // Save profile.
    await ev(`document.querySelector('[data-action="profile-save"]').click();`);
    await waitFor(`document.querySelector('[data-part="profile-status"]')?.textContent === 'Saved'`, 'profile saved status');
    const cue = await ev<string>(`return document.querySelector('[data-section-id="profile"] [data-part="disc-status"]')?.textContent || '';`);
    assert.equal(cue, 'Alex Rivera');

    // Verify Store node & immutable principal.
    const node = await readNode(principal);
    assert.ok(node, 'human:owner actor node persisted');
    const body = node['body'] as Record<string, unknown>;
    assert.equal(body['display_name'], 'Alex Rivera');
    assert.equal(body['handle'], 'alex.r');
    assert.equal(body['title'], 'Systems Engineer');
    assert.equal(body['bio'], 'Building calm tools.\nSecond line.');
    assert.match(String(body['avatar'] ?? ''), /^\/stores\/default\/api\/v1\/blobs\/[0-9a-f]{64}$/);
    for (const forbidden of ['user_name', 'name', 'role', 'status']) {
      assert.equal(forbidden in body, false, `must not write ${forbidden}`);
    }
    const authAfter = (await (await fetch(`${baseUrl}/stores/default/api/auth/status`, { headers: { Origin: baseUrl } })).json()) as { principal?: string };
    assert.equal(authAfter.principal, 'human:owner');

    await ev(`document.querySelector('[data-section-id="profile"]').scrollIntoView({ block: 'start', behavior: 'instant' });`);
    await shot('03_after_desktop_1440_dark');

    // Check desktop light mode & zero overflow.
    await setScheme('light');
    const dskLight = await measureLayout(false);
    assert.ok(dskLight.overflowX <= 0 && dskLight.rootOverflowX <= 0, `desktop light overflow: ${JSON.stringify(dskLight)}`);
    await shot('04_after_desktop_1440_light');
    await setScheme('dark');

    // Live Chat update WITHOUT reload (human shows Alex Rivera + avatar, agent stays lead).
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat' });`);
    await waitFor(`document.querySelector('[data-message-id="msg-prof-human"] [data-part="author"]')?.textContent === 'Alex Rivera'`, 'live Chat author updated');
    const chatState = await ev<{ humanAuthor: string; humanAvatar: string; agentAuthor: string }>(`
      const h = document.querySelector('[data-message-id="msg-prof-human"]');
      const a = document.querySelector('[data-message-id="msg-prof-agent"]');
      return {
        humanAuthor: h.querySelector('[data-part="author"]')?.textContent || '',
        humanAvatar: h.querySelector('imp-avatar')?.getAttribute('src') || '',
        agentAuthor: a.querySelector('[data-part="author"]')?.textContent || '',
      };
    `);
    assert.equal(chatState.humanAuthor, 'Alex Rivera');
    assert.equal(chatState.humanAvatar, String(body['avatar']));
    assert.equal(chatState.agentAuthor, 'lead');
    await shot('05_after_chat_desktop_1440_dark');

    // Human profile detail view reflects display_name, handle, title, bio, and links to section=profile.
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', human: 'tester' });`);
    await waitFor(`document.querySelector('[data-profile-kind="human"] [data-part="bio"]')?.textContent?.includes('Building calm tools.')`, 'human detail bio shown');
    const detailMeta = await ev<string>(`return document.querySelector('[data-profile-kind="human"] [data-part="meta"]')?.textContent || '';`);
    assert.match(detailMeta, /Alex Rivera/);
    assert.match(detailMeta, /@alex\.r/);
    assert.match(detailMeta, /Systems Engineer/);
    await ev(`document.querySelector('[data-profile-kind="human"] [data-action="open-settings"]').click();`);
    await waitFor(`new URL(location.href).searchParams.get('section') === 'profile'`, 'open-settings deep-links to section=profile');

    // Full page reload persistence on Settings -> Profile and Chat.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings&section=profile` });
    await waitReady();
    await waitFor(`document.querySelector('[data-part="profile-form"]') && !document.querySelector('[data-part="profile-form"]').hidden`, 'profile auto-expanded after reload');
    const reloaded = await ev<{ name: string; handle: string; title: string; bio: string; principal: string; avatar: string }>(`
      return {
        name: document.querySelector('[data-profile-input="display_name"]').value,
        handle: document.querySelector('[data-profile-input="handle"]').value,
        title: document.querySelector('[data-profile-input="title"]').value,
        bio: document.querySelector('[data-profile-input="bio"]').value,
        principal: document.querySelector('[data-part="profile-principal"]').textContent || '',
        avatar: document.querySelector('[data-part="profile-avatar"]').getAttribute('src') || '',
      };
    `);
    assert.deepEqual(reloaded, {
      name: 'Alex Rivera',
      handle: 'alex.r',
      title: 'Systems Engineer',
      bio: 'Building calm tools.\nSecond line.',
      principal: 'human:owner',
      avatar: String(body['avatar']),
    });

    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=chat` });
    await waitReady();
    await waitFor(`document.querySelector('[data-message-id="msg-prof-human"] [data-part="author"]')?.textContent === 'Alex Rivera'`, 'Chat author persists after reload');
  });

  it('2. passes mobile 390x844 & 443x862 layout, touch targets, RTL, 80-char name, 409 conflict & live 400/403', async () => {
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings&section=profile` });
    await waitReady();
    await waitFor(`document.querySelector('[data-part="profile-form"]') && !document.querySelector('[data-part="profile-form"]').hidden`, 'profile form loaded');

    for (const [w, h, scheme, shotName] of [
      [390, 844, 'dark', '06_after_mobile_390_dark'],
      [390, 844, 'light', '07_after_mobile_390_light'],
      [443, 862, 'dark', '08_after_mobile_443_dark'],
    ] as const) {
      await setVp(w, h, true);
      await setScheme(scheme);
      const m = await measureLayout(true);
      assert.ok(m.overflowX <= 0 && m.rootOverflowX <= 0, `${w}x${h} ${scheme} overflow: ${JSON.stringify(m)}`);
      assert.deepEqual(m.smallTargets, [], `${w}x${h} ${scheme} touch targets < 44px: ${JSON.stringify(m.smallTargets)}`);
      await shot(shotName);
    }

    // Adversarial 80-char unspaced display name + RTL at 390x844.
    await setVp(390, 844, true);
    await setFieldValue('profile-input-display_name', 'A'.repeat(80));
    await ev(`document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const rtl = await measureLayout(true);
    assert.ok(rtl.overflowX <= 0 && rtl.rootOverflowX <= 0, `RTL 80-char overflow: ${JSON.stringify(rtl)}`);
    await ev(`document.documentElement.dir = 'ltr'; document.querySelector('[data-action="profile-discard"]').click();`);
    assert.equal(await ev<string>(`return document.querySelector('[data-profile-input="display_name"]').value;`), 'Alex Rivera');

    // Live server-side 400 (blank display_name) and 403 (cross-user profile write even by Owner).
    const bad400 = await storeCommit([{ PatchNode: { id: principal, patch: { display_name: '   ' }, actor: principal } }]);
    assert.equal(bad400.status, 400);
    const bad403 = await storeCommit([{ PatchNode: { id: 'human:alice', patch: { display_name: 'Spoof' }, actor: principal } }]);
    assert.equal(bad403.status, 403);

    // 409 conflict preserves draft and shows Retry, then Retry refreshes base and saves.
    await setVp(1440, 900, false);
    await setFieldValue('profile-input-display_name', 'Alex Updated');
    const bump = await storeCommit([{ PatchNode: { id: principal, patch: { title: 'Principal Engineer' }, actor: principal } }]);
    assert.equal(bump.ok, true);
    trackHttpErrors = false;
    await ev(`document.querySelector('[data-action="profile-save"]').click();`);
    await waitFor(`document.querySelector('[data-part="profile-notice"]') && !document.querySelector('[data-part="profile-notice"]').hidden && document.querySelector('[data-action="profile-reload"]') && !document.querySelector('[data-action="profile-reload"]').hidden`, '409 conflict notice shown');
    trackHttpErrors = true;
    assert.equal(await ev<string>(`return document.querySelector('[data-profile-input="display_name"]').value;`), 'Alex Updated', 'draft preserved on 409');
    await ev(`document.querySelector('[data-action="profile-retry"]').click();`);
    await waitFor(`document.querySelector('[data-part="profile-status"]')?.textContent === 'Saved'`, 'retry saved after 409');

    // Reset to default clears profile, and Undo restores it.
    await ev(`document.querySelector('[data-action="profile-reset-default"]').click();`);
    await waitFor(`document.querySelector('[data-part="profile-status"]')?.textContent === 'Reset to default'`, 'reset to default');
    const cleared = await readNode(principal);
    assert.equal((cleared?.['body'] as Record<string, unknown>)['display_name'], undefined);
    const resetUndoExpr = `[...document.querySelectorAll('imp-toast')].find((t) => t.textContent?.includes('Profile reset to default'))?.querySelector('button[data-kind="undo"]')`;
    await waitFor(resetUndoExpr, 'undo button on reset toast');
    await ev(`(${resetUndoExpr}).click();`);
    await waitFor(`document.querySelector('[data-part="profile-status"]')?.textContent === 'Restored'`, 'undo restored profile');
    const restored = await readNode(principal);
    assert.equal((restored?.['body'] as Record<string, unknown>)['display_name'], 'Alex Updated');

    assert.deepEqual(errors, [], `unexpected runtime/console errors: ${errors.join('\n')}`);
    assert.deepEqual(httpErrors, [], `unexpected HTTP >= 400 errors: ${httpErrors.join('\n')}`);
  });
});
