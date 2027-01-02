// Real-server CDP regression test for the omnibox `>` Go trigger (pages, layouts,
// channels, and active-view-first plugin targets), Markdown blockquote safety,
// draft preservation, `>` channel drawer sigil/CRUD consistency, plugin-disabled
// omission, and 0px overflow at 375x812 / 443x862 / 1440x900 (task-311).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsRead, dsSampleSettingsSections, dsSeedChannel, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_GO_SHOT_DIR']?.trim() || '';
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

interface GoPopupSnap {
  readonly open: boolean;
  readonly value: string;
  readonly hasBlockquote: boolean;
  readonly commandMode: string;
  readonly headers: readonly string[];
  readonly pills: readonly string[];
  readonly activePill: string;
  readonly options: readonly { readonly id: string; readonly label: string; readonly group: string; readonly badge: string }[];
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
  const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-go-s-'));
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

describe('omnibox > Go trigger & channel > sigil (real-server CDP, task-311)', { skip: SKIP, timeout: 120_000 }, () => {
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

  const readPopup = (): Promise<GoPopupSnap> => ev<GoPopupSnap>(`
    const wrap = document.querySelector('[data-widget="workbench.omnibox"]');
    const om = window.__impWorkbench.omnibox.element;
    const inp = om.inputElement;
    const empty = om.querySelector('[data-part="empty"]');
    const pills = [...om.querySelectorAll('[data-part="filters"] [data-trig]:not([hidden])')];
    return {
      open: Boolean(om.popupOpen),
      value: inp.value,
      hasBlockquote: Boolean(inp.querySelector('blockquote')),
      commandMode: wrap?.dataset.commandMode ?? '',
      headers: [...om.querySelectorAll('[data-part="group-header"]')].map((e) => e.textContent || ''),
      pills: pills.map((b) => b.dataset.trig || ''),
      activePill: pills.find((b) => b.hasAttribute('data-active'))?.dataset.trig || '',
      options: [...om.querySelectorAll('[data-part="option"]')].map((o) => ({
        id: o.dataset.itemId || '',
        label: o.querySelector('.imp-omnibox-option-label')?.textContent || '',
        group: o.dataset.group || '',
        badge: o.querySelector('.imp-omnibox-cat')?.textContent || '',
      })),
      emptyVisible: Boolean(empty && !empty.hidden),
      emptyText: empty?.textContent || '',
      sendDisabled: Boolean(om.querySelector('[data-part="send"]')?.disabled),
    };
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
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-go-c-'));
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

  it('navigates via > across channels/views/page-scoped targets, keeps blockquotes & drafts safe, renders > in channel drawer, and fits 375/443/1440', async () => {
    const baseUrl = srv!.baseUrl;
    await dsSeedChannel(baseUrl, { name: 'ops', description: 'Release operations' });
    const { id: rootId } = await dsSeedReply(baseUrl, { body: 'Root message in main', channel: 'main' });
    const { id: parentId } = await dsSeedTask(baseUrl, { title: 'Atlas Workstream', status: 'in_progress' });
    await dsSeedTask(baseUrl, { title: 'Atlas child slice', status: 'blocked', parent_id: parentId });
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
        && ['workbench.omnibox.go', 'swarm.omnibox.go'].every((id) => window.__impWorkbench.omnibox.element.providers.some((p) => p.id === id))
        && document.querySelector('.swarm-channel-row[data-channel="ops"]')
        && document.querySelector('.swarm-channel-row[data-channel="imp::flywheel"]')`,
      'workbench + active-route go providers + seeded channels ready',
    );
    assert.equal(
      await ev<boolean>(`return window.__impWorkbench.omnibox.element.providers.some((p) => p.id === 'tasks.omnibox.go');`),
      false,
      'cold / defers off-route tasks.omnibox.go until > query or navigation',
    );

    // 1. Empty '>' on Chat: Channels ranked first, 4 pills with '>' active, zero '#' channel prefixes.
    await clearAndFocusOmni();
    await typeChars('>');
    await waitFor('document.querySelector(".imp-wb-omnibox-meta")', 'lazy omnibox upgraded on >');
    const chatGo = await readPopup();
    assert.equal(chatGo.open, true);
    assert.equal(chatGo.commandMode, 'true');
    assert.deepEqual(chatGo.pills, ['?', '>', '#', '/', '@']);
    assert.equal(chatGo.activePill, '>');
    assert.equal(chatGo.headers[0], 'Channels', `expected Channels first on Chat, got ${JSON.stringify(chatGo.headers)}`);
    assert.ok(chatGo.headers.includes('Views'), `expected Views on empty >, got ${JSON.stringify(chatGo.headers)}`);
    const chLabels = chatGo.options.filter((o) => o.group === 'Channels').map((o) => o.label);
    assert.deepEqual(chLabels, ['> main', '> ops', '> imp::flywheel']);
    assert.equal(chatGo.options.some((o) => o.label.startsWith('#')), false, 'zero # prefixes in Go results');

    // Backspacing '>' closes the popover cleanly.
    await pressKey('Backspace', 'Backspace', 8);
    await waitFor('!window.__impWorkbench.omnibox.element.popupOpen && window.__impWorkbench.omnibox.element.value === ""', 'backspace > closes popup');

    // 2. '> ops' (leading space) stays literal in Go mode (no <blockquote>), lazily loads cross-plugin
    //    tasks.omnibox.go, jumps to /?channel=ops, clears input & records frecency.
    await typeChars('> ops');
    await waitFor(
      `window.__impWorkbench.omnibox.element.providers.some((p) => p.id === 'tasks.omnibox.go')`,
      'non-empty > query lazily promotes tasks.omnibox.go',
    );
    const spaceGo = await readPopup();
    assert.equal(spaceGo.open, true);
    assert.equal(spaceGo.hasBlockquote, false, '> ops must not auto-wrap into <blockquote>');
    assert.equal(spaceGo.options[0]?.id, 'swarm.go:channel:ops');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('new URLSearchParams(location.search).get("channel") === "ops" && window.__impWorkbench.omnibox.element.value === "" && !window.__impWorkbench.omnibox.element.popupOpen', 'jump to > ops');
    const afterOps = await ev<{ frec: number; cmdMode: string; draft: string }>(`
      const mod = await import('@imp/components/omnibox.js');
      return {
        frec: mod.getOmniboxFrecency('swarm.go:channel:ops'),
        cmdMode: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.commandMode ?? '',
        draft: window.__impWorkbench.drafts.get('omni').text,
      };
    `);
    assert.ok(afterOps.frec > 0, 'selecting > destination must record frecency');
    assert.equal(afterOps.cmdMode, 'false');
    assert.equal(afterOps.draft, '');

    // 3. '>imp::flywheel' matches namespaced plugin channel; jumping from an open thread preserves both thread & ops channel drafts and clears thread.
    await replaceOmniInput('omni saved draft');
    await ev(`window.__impWorkbench.openThread(${JSON.stringify(rootId)});`);
    await waitFor(`window.__impWorkbench.params.peek().thread === ${JSON.stringify(rootId)}`, 'thread opened');
    await replaceOmniInput('thread saved draft');
    await replaceOmniInput('>imp::flywheel');
    const fwGo = await readPopup();
    assert.equal(fwGo.options[0]?.id, 'swarm.go:channel:imp::flywheel');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('window.__impWorkbench.params.peek().channel === "imp::flywheel" && window.__impWorkbench.params.peek().thread === ""', 'jump to imp::flywheel clears thread');
    const draftsAfter = await ev<{ ops: string; thread: string; val: string }>(`
      const wb = window.__impWorkbench;
      return {
        ops: wb.drafts.get('channel:ops').text,
        thread: wb.drafts.get('thread:' + ${JSON.stringify(rootId)}).text,
        val: wb.omnibox.element.value,
      };
    `);
    assert.deepEqual(draftsAfter, { ops: 'omni saved draft', thread: 'thread saved draft', val: '' });
    await ev(`window.__impWorkbench.drafts.clear('channel:ops');`);

    // 4. '>tasks' -> Tasks view; empty '>' prioritizes Tasks slices + top-level container; jump to Blocked & Atlas Workstream, then cross-view '>main' -> '/'.
    await typeChars('>tasks');
    assert.equal((await readPopup()).options[0]?.id, 'go:view:tasks');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('window.__impWorkbench.params.peek().view === "tasks"', 'navigated to tasks');
    await waitFor(`(() => {
      const p = window.__impWorkbench.omnibox.element.providers.find((x) => x.id === 'tasks.omnibox.go');
      const items = p?.query({ trigger: '>', query: '', target: null, signal: new AbortController().signal }) || [];
      return Array.isArray(items) && items.some((i) => i.id === ${JSON.stringify(`tasks.go:container:${parentId}`)});
    })()`, 'tasks container hydrated in tasks.omnibox.go');
    await clearAndFocusOmni();
    await typeChars('>');
    const tasksGo = await readPopup();
    assert.equal(tasksGo.headers[0], 'Tasks', `expected Tasks first on Tasks, got ${JSON.stringify(tasksGo.headers)}`);
    await typeChars('blocked');
    assert.equal((await readPopup()).options[0]?.id, 'tasks.go:blocked');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('window.__impWorkbench.params.peek().status === "blocked"', 'jumped to Blocked queue');

    await clearAndFocusOmni();
    await typeChars('>Atlas');
    assert.equal((await readPopup()).options[0]?.id, `tasks.go:container:${parentId}`);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`window.__impWorkbench.params.peek().tab === "explore" && window.__impWorkbench.params.peek().focus === ${JSON.stringify(parentId)}`, 'jumped to Atlas container');

    // 5. Agents view-native targets (filters + live agent).
    await clearAndFocusOmni();
    await typeChars('>agents');
    assert.equal((await readPopup()).options[0]?.id, 'go:view:agents');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('window.__impWorkbench.params.peek().view === "agents"', 'navigated to agents');
    await clearAndFocusOmni();
    await typeChars('>');
    assert.equal((await readPopup()).headers[0], 'Agent filters');
    await typeChars('nova-scout');
    assert.equal((await readPopup()).options[0]?.id, 'swarm.go:agent:nova-scout');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('window.__impWorkbench.params.peek().agent === "nova-scout"', 'jumped to agent nova-scout');

    // 6. Settings view-native sections, then cross-view '>main' back to canonical '/'.
    await clearAndFocusOmni();
    await typeChars('>settings');
    assert.equal((await readPopup()).options[0]?.id, 'go:view:settings');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('window.__impWorkbench.params.peek().view === "settings" && Boolean(window.__impWorkbench.settingsSnapshot.peek())', 'navigated to settings');
    await ev(`
      const secs = ${JSON.stringify(dsSampleSettingsSections())};
      const sig = window.__impWorkbench.settingsSnapshot;
      const norm = (s) => (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) ? { ...s, sections: secs } : s;
      if (!sig.__dsPinned) {
        const d = Object.getOwnPropertyDescriptor(sig, 'value');
        Object.defineProperty(sig, 'value', { get: d.get, set: (x) => d.set.call(sig, norm(x)), configurable: true });
        sig.__dsPinned = true;
      }
      sig.value = sig.peek();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    await clearAndFocusOmni();
    await typeChars('>');
    const setGo = await readPopup();
    assert.equal(setGo.headers[0], 'Settings', `expected Settings first on Settings, got ${JSON.stringify(setGo.headers)}`);
    const firstSec = setGo.options.find((o) => o.id.startsWith('go:settings:'));
    assert.ok(firstSec, 'expected a Settings section Go target');
    const secId = firstSec.id.slice('go:settings:'.length);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`window.__impWorkbench.params.peek().section === ${JSON.stringify(secId)}`, 'jumped to Settings section');

    await clearAndFocusOmni();
    await typeChars('>main');
    const mainGo = await readPopup();
    assert.equal(mainGo.options[0]?.id, 'swarm.go:channel:main');
    assert.equal(mainGo.options[0]?.label, '> main');
    const mainMarkGap = await ev<{ text: string; mark: string; gap: number }>(`
      const lbl = window.__impWorkbench.omnibox.element.querySelector('[data-part="option"] .imp-omnibox-option-label');
      const mk = lbl?.querySelector('mark');
      const r = document.createRange();
      r.setStart(lbl.firstChild, 0);
      r.setEnd(lbl.firstChild, 1);
      return {
        text: lbl?.textContent || '',
        mark: mk?.textContent || '',
        gap: mk ? mk.getBoundingClientRect().left - r.getBoundingClientRect().right : -1,
      };
    `);
    assert.equal(mainMarkGap.text, '> main');
    assert.equal(mainMarkGap.mark, 'main');
    assert.ok(mainMarkGap.gap > 0, `expected visible space between '>' and <mark>main</mark>, got ${mainMarkGap.gap}px`);
    await maybeShot('go_popup_main_match');
    await clearAndFocusOmni();
    await typeChars('> main');
    const spacedMainGo = await readPopup();
    assert.equal(spacedMainGo.options[0]?.id, 'swarm.go:channel:main');
    assert.equal(spacedMainGo.options[0]?.label, '> main');
    await pressKey('Enter', 'Enter', 13);
    await waitFor('window.__impWorkbench.params.peek().view === "chat" && window.__impWorkbench.params.peek().channel === "" && location.pathname === "/" && location.search === ""', 'cross-view jump to canonical / for main');

    // 7. Markdown blockquote, mid-sentence, line-2+, zero-match, and multi-line paste safety.
    for (const quiet of ['x > y', 'a > b', 'line 1\n>ops']) {
      await replaceOmniInput(quiet);
      assert.equal((await readPopup()).open, false, `must stay quiet: ${JSON.stringify(quiet)}`);
    }
    await clearAndFocusOmni();
    await ev(`
      const inp = window.__impWorkbench.omnibox.element.inputElement;
      const dt = new DataTransfer();
      dt.setData('text/plain', '> line one\\n> line two');
      inp.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
      await new Promise((r) => requestAnimationFrame(r));
    `);
    const pasted = await readPopup();
    assert.equal(pasted.open, false, 'pasting multi-line blockquote must not open Go');
    assert.equal(pasted.value, '> line one\n> line two');

    // Zero-match shows Esc-to-quote hint, blocks Enter while open, then Escape dismisses & lets user edit + send.
    await ev(`
      window.__goSubmits = [];
      window.__goCap = (e) => { if (e.detail?.id === 'submit') { window.__goSubmits.push(e.detail.value); e.preventDefault(); e.stopImmediatePropagation(); } };
      window.__impWorkbench.omnibox.element.addEventListener('imp-action', window.__goCap, { capture: true });
    `);
    await clearAndFocusOmni();
    await typeChars('> zzzz-quoted');
    const noMatch = await readPopup();
    assert.equal(noMatch.open, true);
    assert.equal(noMatch.emptyVisible, true);
    assert.equal(noMatch.emptyText, 'No matching destinations — Esc to quote');
    await pressKey('Enter', 'Enter', 13);
    assert.deepEqual(await ev<string[]>('return window.__goSubmits;'), [], 'Enter while Go popup open with 0 matches must not send');
    await pressKey('Escape', 'Escape', 27);
    await typeChars(' text');
    const dismissed = await readPopup();
    assert.equal(dismissed.open, false);
    assert.equal(dismissed.commandMode, 'false');
    assert.equal(dismissed.value, '> zzzz-quoted text');
    assert.equal(dismissed.sendDisabled, false);
    await pressKey('Enter', 'Enter', 13);
    assert.deepEqual(await ev<string[]>('return window.__goSubmits;'), ['> zzzz-quoted text']);
    await ev('window.__impWorkbench.omnibox.element.removeEventListener("imp-action", window.__goCap, { capture: true });');
    await clearAndFocusOmni();

    // 8. Viewport geometry (375x812, 443x862, 1440x900): Go popover + channel drawer '>' sigils, zero '#', >=44px mobile touch targets, 0px overflow.
    for (const vp of [
      { w: 1440, h: 900, mobile: false },
      { w: 443, h: 862, mobile: true },
      { w: 375, h: 812, mobile: true },
    ]) {
      const tag = `${vp.w}x${vp.h}`;
      await setVp(vp.w, vp.h, vp.mobile);
      await clearAndFocusOmni();
      await typeChars('>');
      await ev('await new Promise((r) => setTimeout(r, 250));');
      const popGeo = await ev<{ overflow: number; inVp: boolean; minOptH: number; minChipH: number; hasHash: boolean }>(`
        const om = window.__impWorkbench.omnibox.element;
        const pop = om.querySelector('[data-part="popup"]');
        const pr = pop.getBoundingClientRect();
        const opts = [...om.querySelectorAll('[data-part="option"]')];
        const chips = [...om.querySelectorAll('[data-part="filters"] [data-trig]:not([hidden])')];
        return {
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          inVp: pr.left >= -0.5 && pr.right <= window.innerWidth + 0.5 && pr.top >= -0.5,
          minOptH: Math.min(...opts.map((e) => e.getBoundingClientRect().height)),
          minChipH: Math.min(...chips.map((e) => e.getBoundingClientRect().height)),
          hasHash: opts.some((e) => (e.querySelector('.imp-omnibox-option-label')?.textContent || '').startsWith('#')),
        };
      `);
      assert.ok(popGeo.overflow <= 0, `${tag} Go popover overflow: ${popGeo.overflow}`);
      assert.equal(popGeo.inVp, true, `${tag} Go popover must fit in viewport`);
      assert.equal(popGeo.hasHash, false, `${tag} Go popover must have zero # prefixes`);
      if (vp.mobile) {
        assert.ok(popGeo.minOptH >= 44, `${tag} option height ${popGeo.minOptH} < 44`);
        assert.ok(popGeo.minChipH >= 44, `${tag} chip height ${popGeo.minChipH} < 44`);
      }
      await maybeShot(`go_popup_${tag}`);
      await clearAndFocusOmni();
      await ev('window.__impWorkbench.omnibox.element.inputElement.blur();');

      await ev('document.querySelector(\'#pane-topbar button[data-view-action="true"]\')?.click();');
      await waitFor('document.querySelector(".swarm-channel-drawer[open]")', `${tag} channel drawer open`);
      await ev('await new Promise((r) => setTimeout(r, 220));');
      const drwGeo = await ev<{
        overflow: number;
        drawerOverflow: number;
        rows: Array<{ id: string; sigil: string; titleAttr: string; moreAria: string; h: number; moreW: number; moreH: number }>;
        anyHash: boolean;
      }>(`
        const d = document.querySelector('.swarm-channel-drawer[open]');
        const rows = [...d.querySelectorAll('.swarm-channel-item')].map((it) => {
          const row = it.querySelector('.swarm-channel-row');
          const more = it.querySelector('.swarm-channel-more');
          const rr = row.getBoundingClientRect();
          const mr = more ? more.getBoundingClientRect() : { width: 44, height: 44 };
          return {
            id: row.dataset.channel || '',
            sigil: row.querySelector('[data-slot="leading"]')?.textContent || '',
            titleAttr: row.querySelector('[data-part="title"]')?.getAttribute('title') || '',
            moreAria: more?.getAttribute('aria-label') || '',
            h: rr.height,
            moreW: mr.width,
            moreH: mr.height,
          };
        });
        return {
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          drawerOverflow: d.scrollWidth - d.clientWidth,
          rows,
          anyHash: (d.textContent || '').includes('#') || rows.some((r) => r.titleAttr.includes('#') || r.moreAria.includes('#')),
        };
      `);
      assert.ok(drwGeo.overflow <= 0, `${tag} drawer doc overflow: ${drwGeo.overflow}`);
      assert.ok(drwGeo.drawerOverflow <= 0, `${tag} drawer inner overflow: ${drwGeo.drawerOverflow}`);
      assert.equal(drwGeo.anyHash, false, `${tag} channel drawer must contain zero # prefixes`);
      assert.deepEqual(drwGeo.rows.map((r) => [r.id, r.sigil]), [['main', '>'], ['ops', '>'], ['imp::flywheel', '>']]);
      for (const r of drwGeo.rows) {
        assert.ok(r.titleAttr.startsWith(`> ${r.id}`), `${tag} row titleAttr=${r.titleAttr}`);
        assert.equal(r.moreAria, `Channel options for > ${r.id}`);
        if (vp.mobile) {
          assert.ok(r.h >= 44 && r.moreW >= 44 && r.moreH >= 44, `${tag} row ${r.id} touch target < 44px: ${JSON.stringify(r)}`);
        }
      }
      await maybeShot(`channel_drawer_${tag}`);
      await pressKey('Escape', 'Escape', 27);
      await waitFor('!document.querySelector(".swarm-channel-drawer[open]")', `${tag} channel drawer closed`);
    }

    // 9. Channel create dialog strips accidental leading '>' and stores canonical bare ID.
    await setVp(1440, 900, false);
    await ev('document.querySelector(\'#pane-topbar button[data-view-action="true"]\')?.click();');
    await waitFor('document.querySelector(".swarm-channel-drawer[open] [data-action=\\"new-channel\\"]")', 'new-channel button');
    await ev('document.querySelector(".swarm-channel-drawer[open] [data-action=\\"new-channel\\"]").click();');
    await waitFor('document.querySelector("imp-dialog[data-part=\\"channel-form-dialog\\"][open]")', 'create dialog open');
    await ev(`
      const ni = document.querySelector('[data-field="channel-name"]');
      ni.value = ' >Design ';
      ni.dispatchEvent(new CustomEvent('imp-input', { bubbles: true, detail: { value: ' >Design ' } }));
      document.querySelector('[data-action="submit-channel-form"]').click();
    `);
    await waitFor('window.__impWorkbench.params.peek().channel === "design" && new URLSearchParams(location.search).get("channel") === "design"', 'created >Design as bare design');

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('omits swarm and tasks > Go targets cleanly when both plugins are disabled', async () => {
    const offSrv = await startServer('[plugins.swarm]\nenabled = false\n\n[plugins.tasks]\nenabled = false\n');
    errors.length = 0;
    try {
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${offSrv.baseUrl}/?view=settings` });
      await waitFor(
        `window.__impWorkbench?.disabledPlugins.peek().includes('swarm')
          && window.__impWorkbench.disabledPlugins.peek().includes('tasks')
          && window.__impWorkbench.settingsSnapshot.peek()`,
        'disabled-plugin workbench ready',
      );
      const audit = await ev<{ providerIds: string[]; allIds: string[]; allLabels: string[] }>(`
        const om = window.__impWorkbench.omnibox.element;
        const goProvs = om.providers.filter((p) => (p.triggers || []).includes('>'));
        const items = [];
        for (const p of goProvs) {
          for (const q of ['', 'main', 'ops', 'explore', 'blocked', 'agent']) {
            const res = await p.query({ trigger: '>', query: q, target: null, signal: new AbortController().signal });
            items.push(...res);
          }
        }
        return {
          providerIds: goProvs.map((p) => p.id),
          allIds: [...new Set(items.map((i) => i.id))],
          allLabels: [...new Set(items.map((i) => i.label))],
        };
      `);
      assert.equal(audit.providerIds.includes('swarm.omnibox.go'), false);
      assert.equal(audit.providerIds.includes('tasks.omnibox.go'), false);
      assert.ok(audit.providerIds.includes('workbench.omnibox.go'));
      assert.ok(audit.allIds.includes('go:view:settings'));
      for (const id of audit.allIds) {
        assert.equal(id.startsWith('swarm.go:') || id.startsWith('tasks.go:'), false, `leaked disabled provider item ${id}`);
        assert.equal(['go:view:chat', 'go:view:agents', 'go:view:tasks'].includes(id), false, `leaked disabled view ${id}`);
      }
      assert.equal(audit.allLabels.some((l) => l.startsWith('#')), false);
      const disOmni = await ev<{ mode: string; pending: string | null; bare: string | null; leaked: string[] }>(`
        const w = document.querySelector('[data-widget="workbench.omnibox"]');
        const om = window.__impWorkbench.omnibox.element;
        om.inputElement.focus();
        om.inputElement.value = 'disabled check';
        om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 80));
        const leaked = performance.getEntriesByType('resource')
          .map((e) => e.name)
          .filter((u) => u.includes('/plugin-assets/swarm/') || u.includes('/plugin-assets/tasks/'));
        return {
          mode: w?.dataset.composerMode ?? '',
          pending: w?.dataset.composerPending ?? null,
          bare: om.dataset.bareQuery ?? null,
          leaked,
        };
      `);
      assert.deepEqual(disOmni, { mode: 'commands', pending: null, bare: 'true', leaked: [] });
      assert.deepEqual(errors, [], `unexpected disabled-plugin errors: ${errors.join(' | ')}`);
    } finally {
      // Leave offSrv before stopping it, or its SW answers a background asset fetch with a 503 in the next test.
      await cdp.send('Page.navigate', { url: 'about:blank' }).catch(() => undefined);
      await offSrv.stop();
    }
  });

  it('[task-418] keeps swarm unimported at idle on cold non-Chat views and lazily sends to main & ><channel> at 1440x900 and 443x862', async () => {
    const baseUrl = srv!.baseUrl;
    errors.length = 0;
    await dsSeedChannel(baseUrl, { name: 'ops', description: 'Release operations', idempotent: true });
    const loadedPlugins = (): Promise<string[]> => ev<string[]>(`
      return [...new Set(
        performance.getEntriesByType('resource')
          .filter((e) => /\\.m?js(?:\\?|$)/.test(e.name))
          .map((e) => /\\/plugin-assets\\/([^/]+)\\//.exec(e.name)?.[1] ?? '')
          .filter((n) => n && n !== 'workbench' && n !== 'speech2text'),
      )].sort();
    `);
    const waitMsg = async (body: string): Promise<{ tags: string[]; count: number }> => {
      const end = Date.now() + 10_000;
      while (Date.now() < end) {
        const rd = await dsRead<{
          Nodes?: Array<{ body?: { body?: string; text?: string }; tags?: string[] }>;
        }>(baseUrl, { Nodes: { tags: ['message'], limit: 100 } });
        const nodes = rd.Nodes ?? [];
        const msgs = nodes.filter((n) => (n.body?.body ?? n.body?.text) === body);
        if (msgs.length > 0) {
          return { tags: [...(msgs[0]!.tags ?? [])].sort(), count: msgs.length };
        }
        await new Promise((r) => setTimeout(r, 60));
      }
      throw new Error(`timed out waiting for persisted message: ${body}`);
    };
    const coldLoad = async (view: string, expected: string[]): Promise<void> => {
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=${view}` });
      await waitFor(
        `window.__impWorkbench?.pluginsSettled.peek() && window.__impWorkbench.params.peek().view === ${JSON.stringify(view)}`,
        `cold /?view=${view} settled`,
      );
      await ev('await new Promise((r) => setTimeout(r, 200));');
      assert.deepEqual(await loadedPlugins(), expected, `cold /?view=${view} must keep off-route plugins unimported at idle`);
      const ov = await ev<number>('return document.documentElement.scrollWidth - window.innerWidth;');
      assert.ok(ov <= 0, `cold /?view=${view} overflow=${ov}`);
    };

    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    try {
      const mf = await (await fetch(`${baseUrl}/api/mvp/plugins`)).json() as { enabled: Array<{ name: string }> };
      const hasViews = mf.enabled.some((e) => e.name === 'views');

      // 1440x900: cold /?view=views (if enabled), /?view=settings -> main, /?view=flywheel -> >ops.
      await setVp(1440, 900, false);
      if (hasViews) await coldLoad('views', ['views']);

      await coldLoad('settings', []);
      await clearAndFocusOmni();
      await typeChars('t418-cold-settings-main');
      await pressKey('Enter', 'Enter', 13);
      const m1 = await waitMsg('t418-cold-settings-main');
      assert.equal(m1.count, 1);
      assert.ok(m1.tags.includes('view:settings'), `expected view:settings in ${JSON.stringify(m1.tags)}`);
      assert.equal(m1.tags.some((t) => t.startsWith('channel:') && t !== 'channel:main'), false, JSON.stringify(m1.tags));
      assert.deepEqual(await loadedPlugins(), ['swarm'], 'focus/send to main imports only composer plugin');
      assert.deepEqual(
        await ev(`const w = document.querySelector('[data-widget="workbench.omnibox"]'); return [w?.dataset.composerMode, w?.dataset.composerPending ?? null, window.__impWorkbench.params.peek().view];`),
        ['compose', null, 'settings'],
      );

      await coldLoad('flywheel', ['flywheel']);
      await clearAndFocusOmni();
      await typeChars('>ops t418-cold-fw-ops');
      await pressKey('Enter', 'Enter', 13);
      const m2 = await waitMsg('t418-cold-fw-ops');
      assert.equal(m2.count, 1);
      assert.ok(m2.tags.includes('channel:ops') && m2.tags.includes('view:flywheel'), JSON.stringify(m2.tags));
      assert.equal(await ev<string>('return window.__impWorkbench.params.peek().view;'), 'flywheel');

      // 443x862 mobile: cold /?view=tasks -> main via Send tap, cold /?view=drafts -> >ops via chip + Send tap.
      await setVp(443, 862, true);
      await coldLoad('tasks', ['tasks']);
      await clearAndFocusOmni();
      await typeChars('t418-cold-tasks-mob');
      await ev(`document.querySelector('#workbench-omnibox [data-part="send"]').click();`);
      const m3 = await waitMsg('t418-cold-tasks-mob');
      assert.equal(m3.count, 1);
      assert.ok(m3.tags.includes('view:tasks'), JSON.stringify(m3.tags));
      assert.equal(m3.tags.some((t) => t.startsWith('channel:') && t !== 'channel:main'), false, JSON.stringify(m3.tags));
      assert.deepEqual(await loadedPlugins(), ['swarm', 'tasks'], 'mobile send on tasks imports only swarm alongside tasks');

      await coldLoad('drafts', []);
      await clearAndFocusOmni();
      await typeChars('>ops t418-cold-drafts-ops');
      await waitFor(
        `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.channelOverride === 'ops'
          && !document.querySelector('#workbench-omnibox [data-part="send"]')?.disabled`,
        'mobile >ops chip promoted after lazy composer activation',
      );
      assert.ok((await ev<number>('return document.documentElement.scrollWidth - window.innerWidth;')) <= 0, '443x862 chip 0px overflow');
      await ev(`document.querySelector('#workbench-omnibox [data-part="send"]').click();`);
      const m4 = await waitMsg('t418-cold-drafts-ops');
      assert.equal(m4.count, 1);
      assert.ok(m4.tags.includes('channel:ops') && m4.tags.includes('view:drafts'), JSON.stringify(m4.tags));
      assert.equal(await ev<string>('return window.__impWorkbench.params.peek().view;'), 'drafts');

      assert.deepEqual(errors, [], `unexpected cold non-Chat errors: ${errors.join(' | ')}`);
    } finally {
      await cdp.send('Network.setBypassServiceWorker', { bypass: false });
    }
  });
});
