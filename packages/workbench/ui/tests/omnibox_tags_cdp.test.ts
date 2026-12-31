// Real-server CDP regression test for the view-scoped omnibox `#` tag trigger
// across Chat, Thread (desktop split + mobile), Tasks, Agents, Settings,
// Flywheel, and Quota: zero channels under `#`, apply/toggle/stack/clear via
// `[data-part="active-filters"]`, draft preservation, frecency, Markdown
// heading/URL/Escape prose safety, `?#tag` coexistence, plugin-extensible
// `triggers: ['#']` + disabled-plugin omission, and 0px overflow at
// 375x812 / 443x862 / 1440x900 (task-317).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsSeedChannel, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_TAG_SHOT_DIR']?.trim() || '';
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

interface StartedServer {
  readonly baseUrl: string;
  readonly stop: () => Promise<void>;
}

interface TagPopupSnap {
  readonly open: boolean;
  readonly value: string;
  readonly hasHeading: boolean;
  readonly commandMode: string;
  readonly tagView: string;
  readonly pageSearch: boolean;
  readonly headers: readonly string[];
  readonly pills: readonly string[];
  readonly activePill: string;
  readonly scopes: readonly { readonly id: string; readonly active: boolean }[];
  readonly options: readonly {
    readonly id: string;
    readonly label: string;
    readonly tag: string;
    readonly active: boolean;
    readonly badge: string;
  }[];
  readonly emptyVisible: boolean;
  readonly emptyText: string;
  readonly sendDisabled: boolean;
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

async function stopProc(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.exitCode !== null) return;
  proc.kill('SIGTERM');
  await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
  if (proc.exitCode === null) proc.kill('SIGKILL');
}

async function startServer(extraToml = ''): Promise<StartedServer> {
  assert.ok(IMP_BIN, 'IMP_BIN required');
  const port = await allocPort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-tag-s-'));
  for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(tmp, sub), { recursive: true });
  const cfg = join(tmp, 'xdg', 'config.toml');
  writeFileSync(cfg, [
    '[ui]',
    'developer_mode = true',
    'user_name = "tester"',
    'theme = "terminal-one-dark"',
    'color_scheme = "dark"',
    '',
    '[plugins.flywheel]',
    'enabled = true',
    '',
    extraToml,
  ].join('\n'), { mode: 0o600 });
  const env: NodeJS.ProcessEnv = { ...process.env };
  for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
  Object.assign(env, {
    HOME: join(tmp, 'home'),
    XDG_CONFIG_HOME: join(tmp, 'xdg'),
    XDG_STATE_HOME: join(tmp, 'state'),
    IMP_REPO_ROOT: REPO_ROOT,
    IMP_UI_ASSETS_ROOT: REPO_ROOT,
    IMP_STORE_NO_DAEMON: '1',
  });
  let log = '';
  const proc = spawn(IMP_BIN, [
    'serve', 'ui', '--config', cfg, '--state', join(tmp, 'data', 'store.db'),
    '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload',
  ], { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] });
  proc.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  proc.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  let ready = false;
  for (let i = 0; i < 120 && !ready; i++) {
    if (proc.exitCode !== null) throw new Error(`server exited ${proc.exitCode}: ${log}`);
    try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
    if (!ready) await new Promise((r) => setTimeout(r, 100));
  }
  assert.equal(ready, true, `server did not become ready: ${log}`);
  return {
    baseUrl,
    stop: async () => {
      await stopProc(proc);
      rmSync(tmp, { recursive: true, force: true });
    },
  };
}

const assertNoChannels = (labels: readonly string[], ctx: string): void => {
  for (const l of labels) {
    const low = l.toLowerCase();
    assert.equal(
      low === '#main' || low === '#ops' || low === '#imp::flywheel' || low === '#channel'
      || low === '#plugin_channel' || low.startsWith('#channel:') || low.startsWith('>'),
      false,
      `${ctx}: channel leaked under #: ${l}`,
    );
  }
};

describe('omnibox # view-scoped tag trigger (real-server CDP, task-317)', { skip: SKIP, timeout: 120_000 }, () => {
  let srv: StartedServer | null = null;
  let chr: ChildProcess | null = null;
  let chrTmp = '';
  let cdp: Cdp;
  const errors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const r = await cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    if (r['exceptionDetails']) throw new Error(`eval failed: ${JSON.stringify(r['exceptionDetails'])}`);
    return (r['result'] as { value: T }).value;
  };

  const waitFor = async (expr: string, label: string, timeoutMs = 10_000): Promise<void> => {
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      if (await ev<boolean>(`return Boolean(${expr});`)) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`timed out waiting for: ${label}`);
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'pointer', value: mobile ? 'coarse' : 'fine' },
        { name: 'any-pointer', value: mobile ? 'coarse' : 'fine' },
      ],
    });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const pressKey = async (key: string, code: string, vk: number, modifiers = 0): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, modifiers });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, modifiers });
  };

  const typeChars = async (text: string): Promise<void> => {
    for (const ch of text) {
      await cdp.send('Input.insertText', { text: ch });
    }
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const clearAndFocusOmni = async (): Promise<void> => {
    await ev(`
      const om = window.__impWorkbench.omnibox.element;
      om.value = '';
      om.inputElement.focus();
      await new Promise((r) => requestAnimationFrame(r));
    `);
  };

  const replaceOmniInput = async (val: string): Promise<void> => {
    await ev(`
      const om = window.__impWorkbench.omnibox.element;
      const inp = om.inputElement;
      inp.focus();
      inp.value = ${JSON.stringify(val)};
      inp.setSelectionRange(inp.value.length, inp.value.length);
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  };

  const readPopup = (): Promise<TagPopupSnap> => ev<TagPopupSnap>(`
    const wrap = document.querySelector('[data-widget="workbench.omnibox"]');
    const om = window.__impWorkbench.omnibox.element;
    const inp = om.inputElement;
    const empty = om.querySelector('[data-part="empty"]');
    const pills = [...om.querySelectorAll('[data-part="filters"] [data-trig]:not([hidden])')];
    const scopeBar = om.querySelector('[data-part="tag-scopes"]:not([hidden])');
    const scopes = scopeBar ? [...scopeBar.querySelectorAll('[data-part="tag-scope"]')] : [];
    return {
      open: Boolean(om.popupOpen),
      value: inp.value,
      hasHeading: Boolean(inp.querySelector('h1, h2, h3')),
      commandMode: wrap?.dataset.commandMode ?? '',
      tagView: om.dataset.tagView ?? '',
      pageSearch: om.hasAttribute('data-page-search'),
      headers: [...om.querySelectorAll('[data-part="group-header"]')].map((e) => e.textContent || ''),
      pills: pills.map((b) => b.dataset.trig || ''),
      activePill: pills.find((b) => b.hasAttribute('data-active'))?.dataset.trig || '',
      scopes: scopes.map((b) => ({ id: b.dataset.scopeId || '', active: b.hasAttribute('data-active') })),
      options: [...om.querySelectorAll('[data-part="option"]')].map((o) => ({
        id: o.dataset.itemId || '',
        label: o.querySelector('.imp-omnibox-option-label')?.textContent || '',
        tag: o.dataset.tag || '',
        active: o.hasAttribute('data-tag-active'),
        badge: o.querySelector('.imp-omnibox-cat')?.textContent || '',
      })),
      emptyVisible: Boolean(empty && !empty.hidden),
      emptyText: empty?.textContent || '',
      sendDisabled: Boolean(om.querySelector('[data-part="send"]')?.disabled),
    };
  `);

  const readActiveFilters = (): Promise<Array<{ scopeId: string; text: string }>> => ev(`
    const strip = document.querySelector('[data-part="active-filters"]:not([hidden])');
    if (!strip) return [];
    return [...strip.querySelectorAll('[data-part="active-filter"]')].map((p) => ({
      scopeId: p.dataset.scopeId || '',
      text: p.querySelector('.imp-wb-active-filter-label')?.textContent || '',
    }));
  `);

  const maybeShot = async (name: string): Promise<void> => {
    if (!SHOT_DIR) return;
    mkdirSync(SHOT_DIR, { recursive: true });
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
    writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(shot.data, 'base64'));
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    srv = await startServer();
    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-tag-c-'));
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
    await stopProc(chr);
    await srv?.stop();
    if (chrTmp) rmSync(chrTmp, { recursive: true, force: true });
  });

  it('scopes # tags across all views & thread, toggles/stacks/clears filters, preserves drafts & prose, and fits 375/443/1440', async () => {
    const baseUrl = srv!.baseUrl;
    await dsSeedChannel(baseUrl, { name: 'ops', description: 'Release operations' });
    const { id: rootId } = await dsSeedReply(baseUrl, { body: 'Root message in main #release', channel: 'main' });
    await dsSeedReply(baseUrl, { body: 'Thread reply detail', channel: 'main', thread_id: rootId });
    await dsSeedTask(baseUrl, {
      title: 'Polish omnibox tag row',
      status: 'blocked',
      channel: 'imp::flywheel',
      tags: ['area:ui', 'ux'],
    });
    await dsCommit(baseUrl, [
      {
        PutNode: {
          id: 'agent:nova-scout',
          tags: ['actor', 'agent', 'role:worker'],
          body: { name: 'nova-scout', spec: { role: 'worker' }, meta: { status: 'working', heartbeat_ms: Date.now() } },
        },
      },
      {
        PutNode: {
          id: 'channel:imp::flywheel',
          tags: ['channel', 'plugin_channel', 'channel:imp::flywheel'],
          body: { name: 'imp::flywheel', label: 'imp::flywheel', plugin: 'flywheel', description: 'Landing pipeline', source: 'plugin', enabled: true, show_in_chat: true },
        },
      },
    ]);

    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(
      `window.__impWorkbench?.settingsSnapshot.peek()
        && ['workbench.omnibox.tags', 'workbench.omnibox.go', 'swarm.omnibox.go'].every((id) => window.__impWorkbench.omnibox.element.providers.some((p) => p.id === id))
        && document.querySelector('#pane-chat [data-imp-page-search]')
        && document.querySelector('.swarm-channel-row[data-channel="ops"]')`,
      'workbench + tag provider + chat search source ready',
    );

    // 1. Chat: '#' opens 5-pill bar with Chat tags, zero channels, zero cross-view bleed.
    assert.equal(await ev<string>('return window.__impWorkbench.omnibox.element.placeholder;'), 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @');
    await clearAndFocusOmni();
    await typeChars('#');
    await waitFor(
      `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.commandMode === 'true'
        && window.__impWorkbench.omnibox.element.dataset.tagView === 'chat'
        && window.__impWorkbench.omnibox.element.querySelectorAll('[data-part="option"]').length > 0`,
      'cold # chat tag provider settled',
    );
    const chatTags = await readPopup();
    assert.equal(chatTags.open, true);
    assert.equal(chatTags.commandMode, 'true');
    assert.equal(chatTags.tagView, 'chat');
    assert.equal(chatTags.pageSearch, false);
    assert.deepEqual(chatTags.pills, ['?', '>', '#', '/', '@']);
    assert.equal(chatTags.activePill, '#');
    assert.deepEqual(chatTags.scopes, []);
    const chatLabels = chatTags.options.map((o) => o.label);
    for (const want of ['#unread', '#mention', '#working', '#waiting:me', '#attachment']) {
      assert.ok(chatLabels.includes(want), `Chat # missing ${want}: ${chatLabels.join(', ')}`);
    }
    for (const bleed of ['#needs_you', '#modified', '#offline', '#queued', '#healthy']) {
      assert.equal(chatLabels.includes(bleed), false, `Chat # bled ${bleed}`);
    }
    assertNoChannels(chatLabels, 'chat');
    for (const q of ['#ops', '#main', '#channel']) {
      await replaceOmniInput(q);
      const snap = await readPopup();
      assert.equal(snap.options.length, 0, `Chat ${q} must not return channels`);
      assert.equal(snap.emptyText, 'No matching tags — Esc to keep text');
    }

    // 2. Apply, stack, toggle, frecency, draft preservation & Backspace close on Chat.
    await replaceOmniInput('keep chat draft');
    await replaceOmniInput('#unread');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`new URLSearchParams(location.search).get('q') === '#unread'`, 'applied #unread to ?q=');
    const afterApply = await ev<{ val: string; draft: string; cmd: string; open: boolean; frec: boolean }>(`
      const om = window.__impWorkbench.omnibox.element;
      const raw = JSON.parse(localStorage.getItem('imp.omnibox.frecency.v2') || '{}');
      return {
        val: om.value,
        draft: window.__impWorkbench.drafts.get('omni').text,
        cmd: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.commandMode ?? '',
        open: Boolean(om.popupOpen),
        frec: Boolean(raw['tag:chat:unread'] && raw['tag:chat:unread'].c >= 1),
      };
    `);
    assert.equal(afterApply.val, 'keep chat draft');
    assert.equal(afterApply.draft, 'keep chat draft');
    assert.equal(afterApply.cmd, 'false');
    assert.equal(afterApply.open, false);
    assert.equal(afterApply.frec, true, 'selecting #unread must record frecency');
    assert.deepEqual(await readActiveFilters(), [{ scopeId: 'chat', text: '#unread' }]);

    // Backspacing bare '#' closes popup, restores draft, and leaves active filter applied.
    await replaceOmniInput('#');
    await pressKey('Backspace', 'Backspace', 8);
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<boolean>('return window.__impWorkbench.omnibox.element.popupOpen;'), false);
    assert.equal(await ev<string>('return window.__impWorkbench.omnibox.element.value;'), 'keep chat draft');
    assert.equal(await ev<string>('return new URLSearchParams(location.search).get("q") || "";'), '#unread');

    // Stack '#waiting:me', confirm both active, toggle '#unread' off, then one-tap clear strip.
    await replaceOmniInput('#waiting:me');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`new URLSearchParams(location.search).get('q') === '#unread #waiting:me'`, 'stacked #waiting:me');
    await replaceOmniInput('#');
    const stacked = await readPopup();
    assert.equal(stacked.options.find((o) => o.tag === 'unread')?.active, true);
    assert.equal(stacked.options.find((o) => o.tag === 'waiting:me')?.active, true);
    await replaceOmniInput('#unread');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`new URLSearchParams(location.search).get('q') === '#waiting:me'`, 'toggled #unread off');
    await ev('document.querySelector(\'[data-part="active-filters"] [data-action="clear-active-filter"][data-scope-id="chat"]\')?.click();');
    await waitFor(`!new URLSearchParams(location.search).get('q') && !document.querySelector('[data-part="active-filters"]:not([hidden])')`, 'one-tap clear');

    // Active ?filter=unread shortcut shows active under '#' and toggles off cleanly.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread' });`);
    await waitFor(`new URLSearchParams(location.search).get('filter') === 'unread'`, 'chat ?filter=unread');
    await replaceOmniInput('#unread');
    const scSnap = await readPopup();
    assert.equal(scSnap.options[0]?.tag, 'unread');
    assert.equal(scSnap.options[0]?.active, true);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!new URLSearchParams(location.search).get('filter')`, 'toggled off ?filter=unread');

    // 3. Coexistence with '?#tag' inside '?' page search (inline insert keeps page-search open & draft safe).
    await replaceOmniInput('?#unr');
    const qTag = await readPopup();
    assert.equal(qTag.open, true);
    assert.equal(qTag.pageSearch, true);
    assert.equal(qTag.activePill, '?');
    assert.equal(qTag.options[0]?.label, '#unread');
    await pressKey('Enter', 'Enter', 13);
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    const qAfter = await readPopup();
    assert.equal(qAfter.pageSearch, true);
    assert.equal(qAfter.value, '?#unread ');
    assert.equal(qAfter.commandMode, 'true');
    await pressKey('Escape', 'Escape', 27);
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<string>('return window.__impWorkbench.omnibox.element.value;'), 'keep chat draft');

    // 4. Markdown headings, repeated '#', multi-line, URL fragments & Escape prose safety.
    await clearAndFocusOmni();
    await typeChars('# Heading');
    const h1 = await readPopup();
    assert.equal(h1.open, false, '# Heading must not stay in tag picker');
    assert.equal(h1.hasHeading, true, '# Heading keeps Markdown h1 auto-format');
    for (const quiet of ['##', '## Subheading', '#foo bar', 'a#b', 'foo#bar', 'https://example.com#anchor', 'https://x#y', 'line1\n#unread', '#unread\nline2']) {
      await replaceOmniInput(quiet);
      const s = await readPopup();
      assert.equal(s.open, false, `expected quiet for ${JSON.stringify(quiet)}`);
    }
    await clearAndFocusOmni();
    await typeChars('#foo');
    assert.equal((await readPopup()).open, true);
    await pressKey('Escape', 'Escape', 27);
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    const escSnap = await readPopup();
    assert.equal(escSnap.open, false);
    assert.equal(escSnap.commandMode, 'false');
    assert.equal(escSnap.value, '#foo');
    assert.equal(escSnap.sendDisabled, false);
    // 1-char Backspace after Escape, then append and submit verbatim without reopening picker.
    await pressKey('Backspace', 'Backspace', 8);
    await typeChars('x');
    const edited = await readPopup();
    assert.equal(edited.open, false);
    assert.equal(edited.value, '#fox');
    const sent = await ev<string | null>(`
      const om = window.__impWorkbench.omnibox.element;
      let got = null;
      const fn = (e) => { if (e.detail?.id === 'submit') { got = e.detail.value; e.preventDefault(); e.stopImmediatePropagation(); } };
      om.addEventListener('imp-action', fn, { capture: true, once: true });
      om.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      return got;
    `);
    assert.equal(sent, '#fox');
    await replaceOmniInput('');

    // 5. Split Chat thread (desktop) + scope switch + mobile thread scoping.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: ${JSON.stringify(rootId)} });`);
    await waitFor(
      `document.querySelector('#pane-chat-detail [data-imp-page-search]')
        && window.__impWorkbench.omnibox.target.peek().kind === 'thread'
        && document.querySelector('#pane-chat-detail imp-feed:not([hidden])')`,
      'split thread mounted & targeted',
    );
    await waitFor(`(() => {
      const p = window.__impWorkbench.omnibox.element.providers.find((x) => x.id === 'workbench.omnibox.tags');
      const ac = new AbortController();
      const r = p ? p.query({ trigger: '#', query: '', target: null, signal: ac.signal }) : [];
      ac.abort();
      return Array.isArray(r) && r.some((i) => i.tagToken === 'root');
    })()`, 'thread items hydrated');
    await clearAndFocusOmni();
    await typeChars('#');
    await ev('await new Promise((r) => setTimeout(r, 220));');
    const threadSnap = await readPopup();
    assert.equal(threadSnap.tagView, 'thread');
    assert.deepEqual(threadSnap.scopes, [{ id: 'thread', active: true }, { id: 'chat', active: false }]);
    for (const want of ['#unread', '#mention', '#working', '#waiting:me', '#attachment', '#root']) {
      assert.ok(threadSnap.options.some((o) => o.label === want), `Thread # missing ${want}`);
    }
    await maybeShot('tags_thread_split_1440x900');
    // Switch scope to Chat and back to Thread; verify '>' hides tag-scopes.
    await ev('document.querySelector(\'[data-part="tag-scopes"] [data-scope-id="chat"]\')?.click();');
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    const switchedChat = await readPopup();
    assert.equal(switchedChat.tagView, 'chat');
    assert.equal(switchedChat.options.some((o) => o.label === '#root'), false);
    await ev('document.querySelector(\'[data-part="filters"] [data-trig=">"]\')?.click();');
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.deepEqual((await readPopup()).scopes, []);
    // Mobile thread: scoped to thread with no split switcher chip; apply #root & clear.
    await setVp(375, 812, true);
    await clearAndFocusOmni();
    await typeChars('#');
    const mobThread = await readPopup();
    assert.equal(mobThread.tagView, 'thread');
    assert.deepEqual(mobThread.scopes, []);
    await replaceOmniInput('#root');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`document.querySelector('[data-part="active-filters"]:not([hidden]) [data-scope-id="thread"]')`, 'thread active-filter pill');
    await ev('document.querySelector(\'[data-action="clear-active-filter"][data-scope-id="thread"]\')?.click();');
    await waitFor(`!document.querySelector('[data-part="active-filters"]:not([hidden])')`, 'thread filter cleared');
    await setVp(1440, 900, false);

    // 6. Tasks: facets + live namespaced #area:ui, zero #channel:*, apply & ?status= toggle.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'tasks', tab: 'pipeline', thread: '' });`);
    await waitFor(`document.querySelector('#pane-tasks [data-imp-page-search]') && document.querySelector('#pane-tasks .tp-item-row[data-task-id]') && document.querySelector('#pane-tasks')?.textContent?.includes('Polish omnibox tag row')`, 'tasks loaded');
    await replaceOmniInput('#');
    await ev('await new Promise((r) => setTimeout(r, 220));');
    const tasksSnap = await readPopup();
    assert.equal(tasksSnap.tagView, 'tasks');
    for (const want of ['#needs_you', '#blocked', '#in_progress', '#in_review', '#waiting:me', '#done']) {
      assert.ok(tasksSnap.options.some((o) => o.label === want), `Tasks # missing ${want}: ${JSON.stringify(tasksSnap.options.map((o) => o.label))}`);
    }
    assertNoChannels(tasksSnap.options.map((o) => o.label), 'tasks');
    await maybeShot('tags_tasks_1440x900');
    await replaceOmniInput('#channel');
    assert.equal((await readPopup()).options.length, 0, 'Tasks #channel must omit channel:*');
    await replaceOmniInput('#area:ui');
    const areaSnap = await readPopup();
    assert.equal(areaSnap.options[0]?.label, '#area:ui');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`new URLSearchParams(location.search).get('q') === '#area:ui'`, 'tasks ?q=#area:ui');
    assert.deepEqual(await readActiveFilters(), [{ scopeId: 'tasks', text: '#area:ui' }]);
    await ev('document.querySelector(\'[data-action="clear-active-filter"][data-scope-id="tasks"]\')?.click();');
    await waitFor(`!new URLSearchParams(location.search).get('q')`, 'tasks filter cleared');
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'tasks', tab: 'pipeline', status: 'blocked' });`);
    await waitFor(`new URLSearchParams(location.search).get('status') === 'blocked'`, 'tasks ?status=blocked');
    await replaceOmniInput('#blocked');
    assert.equal((await readPopup()).options[0]?.active, true);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!new URLSearchParams(location.search).get('status') || new URLSearchParams(location.search).get('status') === 'all'`, 'tasks ?status=blocked toggled off');

    // 7. Agents: #attention, #working, #idle, #offline + apply/clear.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents' });`);
    await waitFor(`document.querySelector('#agents [data-imp-page-search]') && document.querySelector('#agents')?.textContent?.includes('nova-scout')`, 'agents loaded');
    await replaceOmniInput('#');
    const agentsSnap = await readPopup();
    assert.equal(agentsSnap.tagView, 'agents');
    for (const want of ['#attention', '#working', '#idle', '#offline']) {
      assert.ok(agentsSnap.options.some((o) => o.label === want), `Agents # missing ${want}`);
    }
    assertNoChannels(agentsSnap.options.map((o) => o.label), 'agents');
    await replaceOmniInput('#working');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`new URLSearchParams(location.search).get('q') === '#working'`, 'agents ?q=#working');
    await ev('document.querySelector(\'[data-action="clear-active-filter"][data-scope-id="agents"]\')?.click();');
    await waitFor(`!new URLSearchParams(location.search).get('q')`, 'agents filter cleared');

    // 8. Settings: #modified, #locked, #restart, #advanced + plugin-extensible triggers: ['#'] provider.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'settings' });`);
    await waitFor(`document.querySelector('#settings [data-imp-page-search]')`, 'settings loaded');
    await replaceOmniInput('#');
    const settingsSnap = await readPopup();
    assert.equal(settingsSnap.tagView, 'settings');
    for (const want of ['#modified', '#locked', '#restart', '#advanced']) {
      assert.ok(settingsSnap.options.some((o) => o.label === want), `Settings # missing ${want}: ${settingsSnap.options.map((o) => o.label).join(', ')}`);
    }
    assertNoChannels(settingsSnap.options.map((o) => o.label), 'settings');
    const extOk = await ev<boolean>(`
      const om = window.__impWorkbench.omnibox.element;
      const orig = om.providers;
      let ran = false;
      om.providers = [...orig, {
        id: 'test.ext.tags',
        triggers: ['#'],
        query: () => [{ id: 'ext:custom', label: '#ext:custom', tagToken: 'ext:custom', category: 'Custom tags', onSelect: () => { ran = true; } }],
      }];
      om.inputElement.value = '#ext:custom';
      om.inputElement.setSelectionRange(11, 11);
      om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      const opt = om.querySelector('[data-part="option"][data-tag="ext:custom"]');
      opt?.click();
      await new Promise((r) => setTimeout(r, 30));
      om.providers = orig;
      return ran && om.value === '';
    `);
    assert.equal(extOk, true, 'custom triggers: ["#"] OmniboxProvider must combine and execute');

    // 9. Flywheel & Quota: view-relevant declared tags + apply/clear.
    await dsCommit(srv!.baseUrl, [{
      PutNode: {
        id: 'flywheel_binding:tag-seed-1',
        tags: ['flywheel_binding', 'triage:pending'],
        body: {
          source_id: 'repo',
          source_label: 'Repo',
          source_ref: 'repo#1',
          item_kind: 'issue',
          title: 'Seeded flywheel finding',
          summary: 'Exercises #source: / #executor: tag filtering.',
          severity: 'medium',
          priority: 2,
          executor: 'impromptu',
          triage_status: 'pending',
          expected_revision: 'r1',
        },
      },
    }]);
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'flywheel' });`);
    await waitFor(`document.querySelector('#flywheel [data-imp-page-search]') && (document.querySelector('#flywheel')?.textContent || '').includes('1 source')`, 'flywheel loaded');
    await replaceOmniInput('#');
    const fwSnap = await readPopup();
    assert.equal(fwSnap.tagView, 'flywheel');
    for (const want of ['#triage', '#source', '#executor', '#suite', '#command']) {
      assert.ok(fwSnap.options.some((o) => o.label === want), `Flywheel # missing ${want}`);
    }
    const fwFilterTag = fwSnap.options.find((o) => o.tag.startsWith('executor:') || o.tag.startsWith('source:'))?.label ?? '#executor:impromptu';
    await replaceOmniInput(fwFilterTag);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`document.querySelector('[data-part="active-filters"]:not([hidden]) [data-scope-id="flywheel"]')`, 'flywheel active-filter pill');
    await ev('document.querySelector(\'[data-action="clear-active-filter"][data-scope-id="flywheel"]\')?.click();');
    await waitFor(`!document.querySelector('[data-part="active-filters"]:not([hidden])')`, 'flywheel filter cleared');

    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'quota' });`);
    await waitFor(`document.querySelector('#quota [data-imp-page-search]')`, 'quota loaded');
    await replaceOmniInput('#');
    const quotaSnap = await readPopup();
    assert.equal(quotaSnap.tagView, 'quota');
    for (const want of ['#healthy', '#configured', '#warn', '#danger']) {
      assert.ok(quotaSnap.options.some((o) => o.label === want), `Quota # missing ${want}`);
    }
    await replaceOmniInput('#configured');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`new URLSearchParams(location.search).get('q') === '#configured' && new URLSearchParams(location.search).get('tab') === 'slots'`, 'quota ?tab=slots&q=#configured');
    await ev('document.querySelector(\'[data-action="clear-active-filter"][data-scope-id="quota"]\')?.click();');
    await waitFor(`!new URLSearchParams(location.search).get('q')`, 'quota filter cleared');

    // 10. Responsive geometry (0px overflow, upward popup in viewport, >= 44px mobile touch targets) @ 375/443/1440.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', q: '#unread' });`);
    await waitFor(`new URLSearchParams(location.search).get('q') === '#unread'`, 'chat filtered for geometry');
    for (const vp of [
      { w: 375, h: 812, mobile: true },
      { w: 443, h: 862, mobile: true },
      { w: 1440, h: 900, mobile: false },
    ]) {
      const tag = `${vp.w}x${vp.h}`;
      await setVp(vp.w, vp.h, vp.mobile);
      await clearAndFocusOmni();
      if (vp.w === 375) {
        await ev('window.__impWorkbench.omnibox.element.inputElement.blur(); await new Promise((r) => setTimeout(r, 120));');
        await maybeShot('tags_chat_resting_375x812');
        await ev('window.__impWorkbench.omnibox.element.inputElement.focus();');
      }
      await typeChars('#');
      await ev('await new Promise((r) => setTimeout(r, 260));');
      const geo = await ev<{ overflow: number; inVp: boolean; upward: boolean; minOptH: number; minChipH: number; barH: number }>(`
        const om = window.__impWorkbench.omnibox.element;
        const pop = om.querySelector('[data-part="popup"]');
        const bar = om.querySelector('[data-part="bar"]');
        const pr = pop.getBoundingClientRect();
        const br = bar.getBoundingClientRect();
        const opts = [...om.querySelectorAll('[data-part="option"]')];
        const chips = [...om.querySelectorAll('[data-part="filters"] [data-trig]:not([hidden])')];
        return {
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          inVp: pr.left >= -0.5 && pr.right <= window.innerWidth + 0.5 && pr.top >= -0.5,
          upward: pr.bottom <= br.top + 1,
          minOptH: Math.min(...opts.map((e) => e.getBoundingClientRect().height)),
          minChipH: Math.min(...chips.map((e) => e.getBoundingClientRect().height)),
          barH: br.height,
        };
      `);
      assert.ok(geo.overflow <= 0, `${tag} overflow: ${geo.overflow}`);
      assert.equal(geo.inVp, true, `${tag} popup must fit viewport`);
      assert.equal(geo.upward, true, `${tag} popup must anchor upward`);
      assert.ok(geo.barH <= 52, `${tag} bar height ${geo.barH} > 52`);
      if (vp.mobile) {
        assert.ok(geo.minOptH >= 44, `${tag} option height ${geo.minOptH} < 44`);
        assert.ok(geo.minChipH >= 44, `${tag} chip height ${geo.minChipH} < 44`);
      }
      await maybeShot(`tags_chat_active_${tag}`);
    }

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('omits disabled plugin tags cleanly when swarm and tasks are disabled', async () => {
    const offSrv = await startServer('[plugins.swarm]\nenabled = false\n\n[plugins.tasks]\nenabled = false\n');
    errors.length = 0;
    try {
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${offSrv.baseUrl}/?view=settings` });
      await waitFor(
        `window.__impWorkbench?.disabledPlugins.peek().includes('swarm')
          && window.__impWorkbench.disabledPlugins.peek().includes('tasks')
          && window.__impWorkbench.settingsSnapshot.peek()
          && document.querySelector('#settings [data-imp-page-search]')`,
        'disabled-plugin workbench ready',
      );
      await replaceOmniInput('#');
      await waitFor(
        `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.commandMode === 'true'
          && window.__impWorkbench.omnibox.element.dataset.tagView === 'settings'
          && window.__impWorkbench.omnibox.element.querySelectorAll('[data-part="option"]').length > 0`,
        'cold # settings tag provider settled',
      );
      const setSnap = await readPopup();
      assert.equal(setSnap.open, true);
      assert.equal(setSnap.commandMode, 'true');
      assert.equal(setSnap.tagView, 'settings');
      assert.ok(setSnap.options.some((o) => o.label === '#modified'));
      for (const view of ['chat', 'agents', 'tasks']) {
        await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: ${JSON.stringify(view)} });`);
        await ev('await new Promise((r) => setTimeout(r, 150));');
        const curView = await ev<string>('return window.__impWorkbench.params.peek().view;');
        await replaceOmniInput('#');
        const snap = await readPopup();
        if (curView === view) {
          assert.equal(snap.options.length, 0, `disabled ${view} must expose 0 # tags`);
          assert.equal(snap.emptyText, 'No tags for this view — Esc to keep text');
        } else {
          const disallowed = [
            '#unread',
            '#blocked',
            '#in_progress',
            '#in_review',
            '#offline',
            ...(curView === 'flywheel' ? [] : ['#needs_you']),
          ];
          for (const leaked of disallowed) {
            assert.equal(snap.options.some((o) => o.label === leaked), false, `disabled ${view} leaked ${leaked}`);
          }
        }
      }
      assert.deepEqual(errors, [], `unexpected disabled-plugin errors: ${errors.join(' | ')}`);
    } finally {
      await offSrv.stop();
    }
  });
});
