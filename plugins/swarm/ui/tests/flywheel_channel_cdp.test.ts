/**
 * Live headless Chrome CDP regression suite for task-6346 (`imp::flywheel` plugin-contributed
 * channel, strict 2-channel `main` + `imp::flywheel` list, thread drill-in, breadcrumbs, omnibox
 * send scoping, live `Settings > Plugins > flywheel` `show_in_chat` on->off->on toggle, plugin
 * disable/enable fallback, legacy channel folding, reload persistence, and responsive layout).
 *
 * Mounts the real compiled `workbench.shell` (+ `workbench.settings`, `workbench.omnibox`,
 * `topbar`, `bottombar`) together with the real compiled `swarm.feed` and `swarm.thread` directly
 * from workspace `dist/` backed by `@imp/core/transports/memory.js` + `@imp/core/state.js`.
 *
 * Honors `IMP_REQUIRE_CDP=1`, `IMP_CHROME_BIN`, `SWARM_TMP_ROOT`, and optional `IMP_SAVE_SHOTS_DIR`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import {createServer, type Server} from 'node:http';
import type {AddressInfo} from 'node:net';
import {tmpdir} from 'node:os';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const SWARM_DIST_DIR = join(SWARM_UI_DIR, 'dist');
const REPO_DIR = resolve(SWARM_UI_DIR, '../../..');
const UI_DIR = join(REPO_DIR, 'ui');
const WB_UI_DIR = join(REPO_DIR, 'plugins', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOTS_DIR = process.env['IMP_SAVE_SHOTS_DIR']?.trim() || '';

function findChrome(): string | null {
  for (const p of [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (p && existsSync(p)) return p;
  }
  return null;
}

const CHROME_BIN = findChrome();
const SKIP_CDP =
  !CHROME_BIN && !REQUIRE_CDP
    ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const MANIFEST = JSON.parse(
  readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
) as {
  asset_manifest_hash: string;
  assets: Record<string, {mime: string}>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function resolveUiAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(`${UI_DIR}/`) && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const parts = rel.split('/');
    if (parts.length < 2) return null;
    const p = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(
      UI_DIR,
      `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`,
    );
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
  };
  for (const key of Object.keys(MANIFEST.assets)) {
    if (key.startsWith('ui/core/') && key.endsWith('.js')) {
      const rel = key.slice('ui/core/'.length);
      const url = `${base}/core/${rel}`;
      imports[`@imp/core/${rel}`] = url;
      imports[`@imp/core/${rel.slice(0, -3)}`] = url;
    } else if (key.startsWith('ui/components/') && key.endsWith('.js')) {
      const rel = key.slice('ui/components/'.length);
      const url = `${base}/components/${rel}`;
      imports[`@imp/components/${rel}`] = url;
      imports[`@imp/components/${rel.slice(0, -3)}`] = url;
    }
  }
  imports['@imp/core/transports/memory.js'] =
    `${base}/core/transports/memory.js`;
  return JSON.stringify({imports}).replace(/</g, '\\u003c');
}

function buildHtml(origin: string): string {
  const uiBase = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = [
    'shell.css',
    'topbar.css',
    'bottombar.css',
    'omnibox.css',
    'feedback.css',
    'settings.css',
  ]
    .map(
      (c) =>
        `  <link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`,
    )
    .join('\n');
  const swCss = ['feed.css', 'thread.css', 'activity_preview.css', 'agents_pet.css', 'agents.css']
    .map(
      (c) =>
        `  <link rel="stylesheet" href="${origin}/plugin-assets/swarm/${c}">`,
    )
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" data-motion="reduce" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>task-6346 imp::flywheel channel CDP</title>
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="${uiBase}/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="${uiBase}/theme/themes/terminal.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${wbCss}
${swCss}
  <style>
    html, body, #imp-root { margin: 0; padding: 0; inline-size: 100%; block-size: 100%; overflow: hidden; }
  </style>
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module">
    import { signal, effect } from '@imp/core/reactive.js';
    import { createState } from '@imp/core/state.js';
    import { createMemoryTransport } from '@imp/core/transports/memory.js';
    import { createWidgetRegistry } from '@imp/core/widgets.js';
    import { getResolvedTheme } from '@imp/theme';
    import { mountWorkbench, createBrowserUrlDriver } from '@plugin/workbench/index.js';
    import * as swarm from '@plugin/swarm/index.js';

    const initSearch = new URLSearchParams(window.location.search);
    const fwState = {
      enabled: initSearch.get('seed_enabled') !== '0',
      showInChat: initSearch.get('seed_show') !== '0',
      hashSeq: 1,
    };
    const pageToken = Math.random().toString(36).slice(2);
    const pageAc = new AbortController();

    const transport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-6346' });
    const memState = createState({ storeId: 'default', transport, storage: null, channelFactory: null, url: null });
    await memState.ready;

    let opSeq = 0;
    const projectFlywheelChannel = async () => {
      opSeq += 1;
      const r = await transport.commit({
        storeId: 'default',
        clientOpId: 'proj-fw-' + opSeq,
        preconditions: [],
        ops: [{
          PutNode: {
            id: 'channel:imp::flywheel',
            tags: ['channel', 'plugin_channel', 'plugin:flywheel', 'channel:imp::flywheel'],
            body: {
              name: 'imp::flywheel',
              label: 'imp::flywheel',
              description: 'Flywheel task lifecycle threads and reviews.',
              plugin: 'flywheel',
              kind: 'agent',
              source: 'plugin',
              enabled: fwState.enabled,
              show_in_chat: fwState.showInChat,
              visible: fwState.enabled && fwState.showInChat,
              route_about_tags: ['task'],
              order: 10,
            },
          },
        }],
      }, pageAc.signal);
      if (!r.ok) throw new Error('projectFlywheelChannel failed: ' + JSON.stringify(r));
    };

    const baseTs = Date.UTC(2026, 11, 20, 5, 0, 0);
    let seq = 0;
    const ops = [
      // Legacy channel nodes that must NEVER create a 3rd channel in Chat.
      { PutNode: { id: 'channel:general', tags: ['channel'], body: { name: 'general' } } },
      { PutNode: { id: 'channel:ops', tags: ['channel'], body: { name: 'ops' } } },
      // Existing task node for route_about_tags isolation.
      { PutNode: { id: 'task-42', tags: ['task', 'status:in_review', 'channel:imp::flywheel'], body: { title: 'Add imp::flywheel channel', status: 'in_review', channel: 'imp::flywheel', thread_id: 'msg-fw-root' } } },
      { PutNode: { id: 'task-43', tags: ['task', 'status:todo'], body: { title: 'Existing unmigrated task', status: 'todo' } } },
    ];
    const addMsg = (id, author, text, offsetMs, extra = {}) => {
      seq += 1;
      const tags = ['message', ...(extra.tags ?? [])];
      const body = {
        author,
        text,
        seq,
        created_at: baseTs + offsetMs,
        ...(extra.channel ? { channel: extra.channel } : {}),
        ...(extra.replyTo ? { reply_to: extra.replyTo, thread_id: extra.replyTo } : {}),
        ...(extra.taskId ? { task_id: extra.taskId } : {}),
        ...(extra.title ? { title: extra.title } : {}),
      };
      ops.push({ PutNode: { id, tags, body } });
      if (extra.replyTo) {
        ops.push({ PutEdge: { src: id, kind: 'reply_to', dst: 'node:' + extra.replyTo } });
      }
    };

    // Main + legacy/unknown-channel messages (all fold to main).
    addMsg('msg-main-1', 'human:alex', 'Morning team, direct conversation on main.', 0, { channel: 'main', tags: ['channel:main'] });
    addMsg('msg-legacy-gen', 'human:alex', 'Legacy general note folded into main.', 60_000, { channel: 'general', tags: ['channel:general'] });
    addMsg('msg-unknown-ns', 'agent:lead', 'Unregistered imp::unknown note folded into main.', 120_000, { channel: 'imp::unknown', tags: ['channel:imp::unknown'] });

    // Flywheel task root + lifecycle replies (plan, CL, review, dev->main, cleanup).
    addMsg('msg-fw-root', 'agent:lead', '[task] task-42 created: Add imp::flywheel channel', 180_000, {
      channel: 'imp::flywheel',
      tags: ['channel:imp::flywheel', 'flywheel_task_root'],
      taskId: 'task-42',
      title: 'task-42: Add imp::flywheel channel',
    });
    addMsg('msg-fw-plan', 'agent:worker1', 'Plan: contribute imp::flywheel via plugin.toml; opened PR #104.', 240_000, {
      channel: 'imp::flywheel',
      tags: ['channel:imp::flywheel'],
      replyTo: 'msg-fw-root',
    });
    addMsg('msg-fw-review', 'agent:reviewer', 'Approved (1/1); dev->main gate green; cleanup complete.', 300_000, {
      channel: 'imp::flywheel',
      tags: ['channel:imp::flywheel'],
      replyTo: 'msg-fw-root',
    });
    // Existing task-linked message routed via route_about_tags=['task'] even without channel tag.
    addMsg('msg-fw-about', 'agent:lead', '[task] task-43: Existing task routed by about tag', 360_000, {
      taskId: 'task-43',
    });

    const seedRes = await transport.commit({ storeId: 'default', clientOpId: 'seed-6346', preconditions: [], ops }, pageAc.signal);
    if (!seedRes.ok) throw new Error('seed failed: ' + JSON.stringify(seedRes));
    await projectFlywheelChannel();

    const makeSnapshot = () => ({
      file: {
        path: 'config.toml',
        exists: true,
        writable: true,
        baseHash: 'hash-' + fwState.hashSeq,
        overrideCount: (fwState.enabled ? 0 : 1) + (fwState.showInChat ? 0 : 1),
      },
      pendingRestartKeys: [],
      allowRestart: false,
      unmodeledSections: [],
      sections: [
        {
          id: 'ui',
          category: 'appearance',
          title: 'Appearance',
          description: 'Core UI preferences.',
          order: 1,
          fields: [],
        },
        {
          id: 'flywheel',
          category: 'plugins',
          title: 'Flywheel',
          description: 'Autonomous task lifecycle plugin.',
          order: 50,
          plugin: 'flywheel',
          enabledField: {
            path: 'flywheel.enabled',
            key: 'enabled',
            title: 'Enabled',
            description: 'Enable the flywheel plugin.',
            owner: { kind: 'plugin', id: 'flywheel' },
            control: 'boolean',
            schema: { type: 'boolean', default: true },
            defaultValue: true,
            effectiveValue: fwState.enabled,
            source: fwState.enabled ? 'default' : 'user',
            locked: false,
            modified: !fwState.enabled,
            reload: 'hot',
            pendingRestart: false,
            door: 'two-way',
          },
          fields: [
            {
              path: 'flywheel.show_in_chat',
              key: 'show_in_chat',
              title: 'Show in chat',
              description: 'Show the imp::flywheel task activity channel in Chat.',
              owner: { kind: 'plugin', id: 'flywheel' },
              control: 'boolean',
              schema: { type: 'boolean', default: true },
              defaultValue: true,
              effectiveValue: fwState.showInChat,
              source: fwState.showInChat ? 'default' : 'user',
              locked: false,
              modified: !fwState.showInChat,
              reload: 'hot',
              pendingRestart: false,
              door: 'two-way',
            },
          ],
        },
      ],
    });

    const patchLog = [];
    const fallbackCommits = [];
    const widgetErrors = [];
    const root = document.getElementById('imp-root');
    const wb = mountWorkbench(root, {
      connectEvents: false,
      loadPlugins: false,
      url: createBrowserUrlDriver(window),
      draftPersistence: { loadSync: () => ({}), save: () => {} },
      outboxPersistence: { loadSync: () => [], save: () => {} },
      backend: {
        settings: {
          async getSettings() { return makeSnapshot(); },
          async getRawSettings() {
            return {
              file: makeSnapshot().file,
              toml: '[flywheel]\\nenabled = ' + fwState.enabled + '\\nshow_in_chat = ' + fwState.showInChat + '\\n',
            };
          },
          async patchSettings(_baseHash, patchOps) {
            const changedPaths = [];
            for (const op of patchOps) {
              patchLog.push(op);
              if (op.path === 'flywheel.show_in_chat') {
                fwState.showInChat = op.op === 'unset' ? true : Boolean(op.value);
                changedPaths.push(op.path);
              } else if (op.path === 'flywheel.enabled') {
                fwState.enabled = op.op === 'unset' ? true : Boolean(op.value);
                changedPaths.push(op.path);
              }
            }
            fwState.hashSeq += 1;
            await projectFlywheelChannel();
            return { ok: true, changedPaths, wrote: true, snapshot: makeSnapshot() };
          },
          async requestRestart() { return false; },
        },
        async commitReply(input) {
          fallbackCommits.push(input);
          return { ok: true, messageId: 'fallback-' + fallbackCommits.length };
        },
        async fetchBootstrap() { return { mentions: [], messages: [] }; },
        async fetchPluginManifest() { return { plugins: [] }; },
      },
    });

    const themeSig = signal(getResolvedTheme());
    const reg = createWidgetRegistry({
      state: memState,
      theme: themeSig,
      dispatcher: wb.dispatcher,
      allowFirstParty: true,
      onError: (err, paneId, kind) => widgetErrors.push(kind + ':' + paneId + ':' + String(err)),
    });
    swarm.registerWidgets(reg, {
      state: memState,
      document,
      signal: pageAc.signal,
      getViewerUserName: () => 'alex',
      registerChromeWidget: () => () => {},
      registerCommand: (spec, sig) => wb.dispatcher.registerCommand(null, spec, sig ?? pageAc.signal),
      registerOmniboxProvider: () => () => {},
      omniboxConfig: { enabled: false },
    });

    const paramsObj = () => ({ ...wb.params.peek() });
    const handles = new Map();
    for (const kind of ['swarm.feed', 'swarm.thread']) {
      wb.registerWidget(kind, (slotHost, ctx) => {
        let mounted = null;
        const paneId = 'slot:' + kind;
        void reg.mount({
          kind,
          paneId,
          root: slotHost,
          signal: ctx.signal,
          params: paramsObj(),
        }).then((mw) => {
          if (ctx.signal.aborted) { mw.unmount(); return; }
          mounted = mw;
          handles.set(paneId, mw);
          mw.setParams(paramsObj());
        }).catch((err) => widgetErrors.push(kind + ':' + String(err)));
        return () => {
          handles.delete(paneId);
          mounted?.unmount();
          mounted = null;
        };
      });
    }
    effect(() => {
      const p = { ...wb.params.value };
      for (const mw of handles.values()) mw.setParams(p);
    });

    window.__t6346 = {
      pageToken,
      wb,
      reg,
      memState,
      transport,
      fwState,
      projectFlywheelChannel,
      patchLog,
      fallbackCommits,
      widgetErrors,
      listMessages: async () => {
        const res = await transport.read('default', { kind: 'nodes', tags: ['message'], limit: 200 }, pageAc.signal);
        return (res.items ?? []).map((n) => ({ id: n.id, tags: n.tags, body: n.body }));
      },
    };
  </script>
</body>
</html>`;
}

class CdpSession {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<
    number,
    {res: (v: unknown) => void; rej: (e: Error) => void}
  >();
  private listeners = new Map<
    string,
    Array<(p: Record<string, unknown>) => void>
  >();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: unknown;
        error?: {message?: string};
      };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
        else p.res(msg.result);
      } else if (msg.method) {
        for (const fn of this.listeners.get(msg.method) ?? []) {
          fn(msg.params ?? {});
        }
      }
    });
  }

  static async connect(url: string): Promise<CdpSession> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), {once: true});
      ws.addEventListener(
        'error',
        () => rej(new Error(`WebSocket error: ${url}`)),
        {once: true},
      );
    });
    return new CdpSession(ws);
  }

  on(method: string, fn: (p: Record<string, unknown>) => void): void {
    const arr = this.listeners.get(method) ?? [];
    arr.push(fn);
    this.listeners.set(method, arr);
  }

  send<T = unknown>(
    method: string,
    params: Record<string, unknown> = {},
  ): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((res, rej) => {
      this.pending.set(id, {res: res as (v: unknown) => void, rej});
      this.ws.send(JSON.stringify({id, method, params}));
    });
  }

  async eval<T = unknown>(expression: string): Promise<T> {
    const out = await this.send<{
      result?: {value?: T};
      exceptionDetails?: {text?: string; exception?: {description?: string}};
    }>('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (out.exceptionDetails) {
      throw new Error(
        out.exceptionDetails.exception?.description ??
          out.exceptionDetails.text ??
          'eval failed',
      );
    }
    return out.result?.value as T;
  }

  close(): void {
    try {
      this.ws.close();
    } catch {
      /* ignore */
    }
  }
}

async function waitFor(
  cdp: CdpSession,
  expr: string,
  label: string,
  timeoutMs = 10_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await cdp.eval<boolean>(`Boolean(${expr})`)) return;
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`Timed out waiting for: ${label}`);
}

async function waitFrames(cdp: CdpSession, count = 4): Promise<void> {
  await cdp.eval(
    `new Promise((r) => { let k = ${count}; const s = () => (--k <= 0 ? r() : requestAnimationFrame(s)); requestAnimationFrame(s); })`,
  );
}

async function setViewport(
  cdp: CdpSession,
  width: number,
  height: number,
  coarse: boolean,
): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: coarse,
  });
  await cdp.send(
    'Emulation.setTouchEmulationEnabled',
    coarse ? {enabled: true, maxTouchPoints: 5} : {enabled: false},
  );
  await cdp.send('Emulation.setEmulatedMedia', {
    features: [
      {name: 'pointer', value: coarse ? 'coarse' : 'fine'},
      {name: 'any-pointer', value: coarse ? 'coarse' : 'fine'},
      {name: 'hover', value: coarse ? 'none' : 'hover'},
    ],
  });
  await cdp.eval('window.dispatchEvent(new Event("resize"))');
  await waitFrames(cdp, 5);
}

async function clickCenter(cdp: CdpSession, selector: string): Promise<void> {
  const pt = await cdp.eval<{x: number; y: number} | null>(`(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    if (!el) return null;
    el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return null;
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  })()`);
  assert.ok(pt, `clickable element not found/visible: ${selector}`);
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mouseMoved',
    x: pt.x,
    y: pt.y,
  });
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mousePressed',
    x: pt.x,
    y: pt.y,
    button: 'left',
    clickCount: 1,
  });
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mouseReleased',
    x: pt.x,
    y: pt.y,
    button: 'left',
    clickCount: 1,
  });
}

async function sendViaOmnibox(cdp: CdpSession, text: string): Promise<void> {
  await cdp.eval(`(() => {
    const { wb } = window.__t6346;
    wb.omnibox.element.closeModal();
    wb.omnibox.focus(false);
    const inp = wb.omnibox.element.inputElement;
    if (inp) { inp.value = ''; inp.dispatchEvent(new Event('input', { bubbles: true })); }
  })()`);
  await cdp.send('Input.insertText', {text});
  await waitFrames(cdp, 2);
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'rawKeyDown',
    key: 'Enter',
    code: 'Enter',
    windowsVirtualKeyCode: 13,
    nativeVirtualKeyCode: 13,
  });
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'keyUp',
    key: 'Enter',
    code: 'Enter',
    windowsVirtualKeyCode: 13,
    nativeVirtualKeyCode: 13,
  });
  await waitFrames(cdp, 5);
}

async function readBreadcrumbs(cdp: CdpSession): Promise<string[]> {
  return cdp.eval<string[]>(`(() => {
    const nav = document.querySelector('nav[aria-label="Breadcrumb"], .wb-breadcrumbs, .wb-topbar-crumbs, [data-part="breadcrumbs"]');
    if (nav) {
      const items = [...nav.querySelectorAll('button, a, [aria-current="page"], .wb-crumb-current, .wb-crumb-label')]
        .map((el) => (el.textContent ?? '').trim())
        .filter(Boolean);
      if (items.length > 0) return [...new Set(items)];
    }
    const header = document.querySelector('.wb-topbar, header');
    const title = header?.querySelector('.wb-topbar-title, [data-part="title"], h1');
    return title ? [(title.textContent ?? '').trim()] : [];
  })()`);
}

async function maybeShot(cdp: CdpSession, name: string): Promise<void> {
  if (!SHOTS_DIR) return;
  mkdirSync(SHOTS_DIR, {recursive: true});
  const {data} = await cdp.send<{data: string}>('Page.captureScreenshot', {
    format: 'png',
  });
  writeFileSync(join(SHOTS_DIR, `${name}.png`), Buffer.from(data, 'base64'));
}

describe(
  'task-6346 imp::flywheel channel list, isolation, settings toggle & responsive layout (CDP)',
  {skip: SKIP_CDP},
  () => {
    let server: Server | null = null;
    let chrome: ChildProcess | null = null;
    let cdp: CdpSession | null = null;
    let profileDir = '';
    let origin = '';
    const errors: string[] = [];

    const loadPage = async (pathAndQuery: string): Promise<string> => {
      assert.ok(cdp);
      await cdp.send('Page.navigate', {url: `${origin}${pathAndQuery}`});
      await waitFor(
        cdp,
        'window.__t6346 && document.querySelector(".swarm-feed") && document.querySelectorAll(".swarm-feed article.swarm-entry").length > 0',
        `page ready at ${pathAndQuery}`,
      );
      await waitFrames(cdp, 6);
      return cdp.eval<string>('window.__t6346.pageToken');
    };

    before(async () => {
      if (!CHROME_BIN) {
        throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');
      }
      server = createServer((req, res) => {
        const url = new URL(req.url ?? '/', 'http://127.0.0.1');
        if (url.pathname === '/') {
          res.writeHead(200, {'content-type': 'text/html; charset=utf-8'});
          res.end(buildHtml(origin));
          return;
        }
        const assetPrefix = `/assets/${MANIFEST_HASH}/`;
        if (url.pathname.startsWith(assetPrefix)) {
          const fp = resolveUiAsset(url.pathname.slice(assetPrefix.length));
          if (fp) {
            res.writeHead(200, {
              'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
            });
            res.end(readFileSync(fp));
            return;
          }
        }
        if (url.pathname.startsWith('/plugin-assets/swarm/')) {
          const fp = resolve(
            SWARM_DIST_DIR,
            url.pathname.slice('/plugin-assets/swarm/'.length),
          );
          if (fp.startsWith(`${SWARM_DIST_DIR}/`) && existsSync(fp)) {
            res.writeHead(200, {
              'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
            });
            res.end(readFileSync(fp));
            return;
          }
        }
        if (url.pathname.startsWith('/plugin-assets/workbench/')) {
          const rel = url.pathname.slice('/plugin-assets/workbench/'.length);
          const base = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
          const fp = resolve(base, rel);
          if (fp.startsWith(`${base}/`) && existsSync(fp)) {
            res.writeHead(200, {
              'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
            });
            res.end(readFileSync(fp));
            return;
          }
        }
        res.writeHead(404);
        res.end('not found');
      });
      await new Promise<void>((r) => server!.listen(0, '127.0.0.1', r));
      origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

      const tmpRoot =
        process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
      profileDir = mkdtempSync(
        join(existsSync(tmpRoot) ? tmpRoot : tmpdir(), 'imp-6346-cdp-'),
      );
      chrome = spawn(
        CHROME_BIN,
        [
          '--headless=new',
          '--no-sandbox',
          '--disable-gpu',
          '--disable-dev-shm-usage',
          '--no-first-run',
          '--no-default-browser-check',
          '--disable-background-networking',
          '--remote-debugging-port=0',
          `--user-data-dir=${profileDir}`,
          'about:blank',
        ],
        {stdio: ['ignore', 'ignore', 'pipe']},
      );
      const browserWs = await new Promise<string>((res, rej) => {
        let buf = '';
        const timer = setTimeout(
          () => rej(new Error(`Chrome startup timeout: ${buf}`)),
          20_000,
        );
        chrome!.stderr!.on('data', (chunk: Buffer) => {
          buf += chunk.toString('utf8');
          const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
          if (m?.[1]) {
            clearTimeout(timer);
            res(m[1]);
          }
        });
        chrome!.once('exit', (code) => {
          clearTimeout(timer);
          rej(new Error(`Chrome exited (${code}): ${buf}`));
        });
      });
      const httpBase = browserWs
        .replace(/^ws:/, 'http:')
        .replace(/\/devtools\/browser\/.*$/, '');
      const targets = (await (
        await fetch(`${httpBase}/json/list`)
      ).json()) as Array<{type: string; webSocketDebuggerUrl?: string}>;
      const pageWs = targets.find(
        (t) => t.type === 'page' && t.webSocketDebuggerUrl,
      )?.webSocketDebuggerUrl;
      assert.ok(pageWs, 'missing Chrome page target');

      cdp = await CdpSession.connect(pageWs);
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      cdp.on('Runtime.exceptionThrown', (p) => {
        errors.push(`exception: ${JSON.stringify(p['exceptionDetails'])}`);
      });
      cdp.on('Runtime.consoleAPICalled', (p) => {
        if (p['type'] === 'error') {
          errors.push(`console.error: ${JSON.stringify(p['args'])}`);
        }
      });
      await setViewport(cdp, 1440, 900, false);
    });

    after(async () => {
      cdp?.close();
      if (chrome && chrome.exitCode === null) {
        chrome.kill('SIGTERM');
        await new Promise((r) => setTimeout(r, 200));
        if (chrome.exitCode === null) chrome.kill('SIGKILL');
      }
      if (server) await new Promise<void>((r) => server!.close(() => r()));
      if (profileDir) rmSync(profileDir, {recursive: true, force: true});
    });

    it('renders strictly [main, imp::flywheel], isolates feeds, drills into thread, scopes omnibox sends, and shows breadcrumbs', async () => {
      assert.ok(cdp);
      await setViewport(cdp, 1440, 900, false);
      const token = await loadPage('/');

      // 1. Strictly 2 channels in the slide-over drawer, triggered from top-left Chat with zero idle feed row.
      const initialBar = await cdp.eval<{
        hasTabs: boolean;
        hasInlineTrigger: boolean;
        feedBarHidden: boolean;
        feedBarHeight: number;
        triggerText: string;
        activeCrumb: string;
        hasPopup: string | null;
        expanded: string | null;
        controlsMatches: boolean;
        anchorMatches: boolean;
        drawerOpen: boolean;
        rows: Array<{id: string; current: string | null; group: string}>;
      }>(`(() => {
        const trig = document.querySelector('#pane-topbar button[data-view-action="true"]');
        const drw = document.querySelector('.swarm-channel-drawer');
        const bar = document.querySelector('.swarm-feed-bar');
        const cur = document.querySelector('#pane-topbar [data-part="breadcrumb-current"]');
        return {
          hasTabs: Boolean(document.querySelector('.swarm-feed-bar imp-tabs')),
          hasInlineTrigger: Boolean(document.querySelector('.swarm-channel-trigger')),
          feedBarHidden: Boolean(bar?.hidden),
          feedBarHeight: bar ? bar.getBoundingClientRect().height : 0,
          triggerText: (trig?.querySelector('.imp-wb-breadcrumb-label')?.textContent || '').trim(),
          activeCrumb: (cur?.textContent || '').trim(),
          hasPopup: trig?.getAttribute('aria-haspopup') ?? null,
          expanded: trig?.getAttribute('aria-expanded') ?? null,
          controlsMatches: Boolean(trig && drw && trig.getAttribute('aria-controls') === drw.id),
          anchorMatches: Boolean(trig && drw && drw.getAttribute('data-anchor-owner') === trig.id),
          drawerOpen: Boolean(drw?.hasAttribute('open')),
          rows: [...document.querySelectorAll('.swarm-channel-list .swarm-channel-row')].map((b) => ({
            id: b.getAttribute('data-channel') || '',
            current: b.getAttribute('aria-current'),
            group: b.closest('[data-group]')?.getAttribute('data-group') || '',
          })),
        };
      })()`);
      assert.equal(initialBar.hasTabs, false, 'inline imp-tabs strip must be absent');
      assert.equal(initialBar.hasInlineTrigger, false, 'inline .swarm-channel-trigger row must be removed');
      assert.equal(initialBar.feedBarHidden, true, 'feed bar must stay hidden when no filter/unread pill is active');
      assert.equal(initialBar.feedBarHeight, 0, 'idle feed bar must take 0px vertical height');
      assert.equal(initialBar.triggerText, 'Chat');
      assert.equal(initialBar.activeCrumb, 'main');
      assert.equal(initialBar.hasPopup, 'dialog');
      assert.equal(initialBar.expanded, 'false');
      assert.equal(initialBar.controlsMatches, true, 'top-left Chat trigger aria-controls matches drawer id');
      assert.equal(initialBar.anchorMatches, true, 'drawer data-anchor-owner matches top-left Chat trigger id');
      assert.equal(initialBar.drawerOpen, false);
      assert.deepEqual(initialBar.rows, [
        {id: 'main', current: 'page', group: 'builtin'},
        {id: 'imp::flywheel', current: null, group: 'plugin'},
      ]);
      // Zero show_in_chat toggle inside Chat.
      const chatSettings = await cdp.eval<number>(
        'document.querySelectorAll(\'.swarm-feed [data-setting-input], .swarm-feed imp-switch\').length',
      );
      assert.equal(chatSettings, 0);

      // 2. `main` contains direct + legacy-folded messages only (zero flywheel leakage).
      const mainIds = await cdp.eval<string[]>(
        '[...document.querySelectorAll(".swarm-feed article.swarm-entry")].map((a) => a.getAttribute("data-message-id") || "")',
      );
      assert.deepEqual(
        [...mainIds].sort(),
        ['msg-legacy-gen', 'msg-main-1', 'msg-unknown-ns'],
      );
      const mainCrumbs = await readBreadcrumbs(cdp);
      assert.ok(
        mainCrumbs.some((c) => c.includes('Chat')) &&
          mainCrumbs.some((c) => c.includes('main')),
        `expected Chat > main breadcrumb, got ${JSON.stringify(mainCrumbs)}`,
      );
      await maybeShot(cdp, 'desktop_1440_main');

      // 3. Open the slide-over channel panel from top-left Chat and switch to `imp::flywheel` via real pointer click.
      await clickCenter(cdp, '#pane-topbar button[data-view-action="true"]');
      await waitFor(
        cdp,
        'Boolean(document.querySelector(".swarm-channel-drawer[open]")) && document.querySelector(\'#pane-topbar button[data-view-action="true"]\')?.getAttribute("aria-expanded") === "true"',
        'open channel drawer from top-left Chat',
      );
      await waitFrames(cdp, 3);
      await maybeShot(cdp, 'desktop_1440_drawer_open');
      await clickCenter(cdp, '.swarm-channel-list .swarm-channel-row[data-channel="imp::flywheel"]');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().channel === "imp::flywheel" && !document.querySelector(".swarm-channel-drawer[open]") && document.querySelector(\'#pane-topbar [data-part="breadcrumb-current"]\')?.textContent === "imp::flywheel" && document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-fw-root"]\')',
        'switch to imp::flywheel and close drawer',
      );
      await waitFrames(cdp, 4);
      assert.equal(
        await cdp.eval<boolean>('document.activeElement === document.querySelector(\'#pane-topbar button[data-view-action="true"]\') && document.querySelector(".swarm-feed-bar")?.hidden === true'),
        true,
        'channel selection restores focus to top-left Chat and keeps feed bar hidden on non-main channel',
      );

      const fwUrlCh = await cdp.eval<string>(
        'new URLSearchParams(window.location.search).get("channel") || ""',
      );
      assert.equal(fwUrlCh, 'imp::flywheel');
      const fwIds = await cdp.eval<string[]>(
        '[...document.querySelectorAll(".swarm-feed article.swarm-entry")].map((a) => a.getAttribute("data-message-id") || "")',
      );
      assert.deepEqual([...fwIds].sort(), ['msg-fw-about', 'msg-fw-root']);
      const fwCrumbs = await readBreadcrumbs(cdp);
      assert.ok(
        fwCrumbs.some((c) => c.includes('imp::flywheel')),
        `expected Chat > imp::flywheel breadcrumb, got ${JSON.stringify(fwCrumbs)}`,
      );
      await maybeShot(cdp, 'desktop_1440_flywheel');

      // 4. Drill into `msg-fw-root` thread and verify plan/review replies + 3-segment breadcrumb.
      await cdp.eval(
        'window.__t6346.wb.dispatcher.dispatch("swarm.thread.open", { threadId: "msg-fw-root" })',
      );
      await waitFor(
        cdp,
        'document.querySelector("#pane-thread .swarm-thread[data-open=\\"true\\"]") && (document.querySelector("#pane-thread")?.textContent || "").includes("Approved (1/1)")',
        'flywheel thread open with replies',
      );
      await waitFrames(cdp, 4);
      const threadCrumbs = await readBreadcrumbs(cdp);
      assert.ok(
        threadCrumbs.some((c) => c.includes('Chat')) &&
          threadCrumbs.some((c) => c.includes('imp::flywheel')),
        `expected Chat > imp::flywheel > <thread>, got ${JSON.stringify(threadCrumbs)}`,
      );
      await maybeShot(cdp, 'desktop_1440_flywheel_thread');

      // 5. Reply inside the `imp::flywheel` thread via real omnibox -> stays scoped to `imp::flywheel`.
      await sendViaOmnibox(cdp, 'Follow-up inside flywheel thread');
      await waitFor(
        cdp,
        '(document.querySelector("#pane-thread")?.textContent || "").includes("Follow-up inside flywheel thread")',
        'thread reply rendered',
      );

      // 6. Click middle breadcrumb `imp::flywheel` -> closes thread, stays on `imp::flywheel`.
      const clickedMid = await cdp.eval<boolean>(`(() => {
        const btns = [...document.querySelectorAll('header button, nav button, .wb-topbar button')];
        const b = btns.find((el) => (el.textContent || '').trim() === 'imp::flywheel');
        if (!b) return false;
        b.click();
        return true;
      })()`);
      assert.equal(clickedMid, true, 'middle imp::flywheel breadcrumb button must exist');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().thread === "" && window.__t6346.wb.params.peek().channel === "imp::flywheel"',
        'breadcrumb returned to imp::flywheel feed',
      );

      // 7. Post a top-level note in `imp::flywheel`, then switch back to `main` and post on `main`.
      await sendViaOmnibox(cdp, 'Top-level flywheel note');
      await waitFor(
        cdp,
        '(document.querySelector(".swarm-feed")?.textContent || "").includes("Top-level flywheel note")',
        'top-level flywheel note rendered',
      );

      await clickCenter(cdp, '#pane-topbar button[data-view-action="true"]');
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'reopen channel drawer');
      await clickCenter(cdp, '.swarm-channel-list .swarm-channel-row[data-channel="main"]');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().channel === "" && !document.querySelector(".swarm-channel-drawer[open]") && document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-main-1"]\')',
        'switch back to main',
      );
      const targetAfterMain = await cdp.eval<{kind: string}>(
        'window.__t6346.wb.omnibox.target.peek()',
      );
      assert.equal(targetAfterMain.kind, 'omni');
      await sendViaOmnibox(cdp, 'Back on main chat');
      await waitFor(
        cdp,
        '(document.querySelector(".swarm-feed")?.textContent || "").includes("Back on main chat")',
        'main note rendered',
      );

      const allMsgs = await cdp.eval<
        Array<{id: string; tags: string[]; body: Record<string, unknown>}>
      >('window.__t6346.listMessages()');
      const findByText = (needle: string) =>
        allMsgs.find(
          (m) => m.body['body'] === needle || m.body['text'] === needle,
        );
      const fwReply = findByText('Follow-up inside flywheel thread');
      assert.ok(fwReply, 'flywheel thread reply committed to Store');
      assert.equal(fwReply.body['channel'], 'imp::flywheel');
      assert.equal(fwReply.body['reply_to'], 'msg-fw-root');
      assert.ok(fwReply.tags.includes('channel:imp::flywheel'));

      const fwTop = findByText('Top-level flywheel note');
      assert.ok(fwTop, 'flywheel top-level note committed to Store');
      assert.equal(fwTop.body['channel'], 'imp::flywheel');
      assert.ok(fwTop.tags.includes('channel:imp::flywheel'));

      const mainTop = findByText('Back on main chat');
      assert.ok(mainTop, 'main note committed to Store');
      assert.equal(mainTop.body['channel'], undefined);
      assert.ok(!mainTop.tags.includes('channel:imp::flywheel'));

      const mainFeedText = await cdp.eval<string>(
        'document.querySelector(".swarm-feed")?.textContent || ""',
      );
      assert.ok(!mainFeedText.includes('Follow-up inside flywheel thread'));
      assert.ok(!mainFeedText.includes('Top-level flywheel note'));

      // Zero page reloads occurred.
      assert.equal(await cdp.eval<string>('window.__t6346.pageToken'), token);
      assert.deepEqual(
        await cdp.eval<string[]>('window.__t6346.widgetErrors'),
        [],
      );
    });

    it('live-toggles Settings > Plugins > flywheel show_in_chat (on->off->on) and plugin disable/enable with zero reload', async () => {
      assert.ok(cdp);
      await setViewport(cdp, 1440, 900, false);
      const token = await loadPage('/?view=chat&channel=imp::flywheel');

      // Confirm deep-link landed on `imp::flywheel` and survives a real reload.
      assert.equal(
        await cdp.eval<string>('window.__t6346.wb.params.peek().channel'),
        'imp::flywheel',
      );
      assert.ok(
        await cdp.eval<boolean>(
          'Boolean(document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-fw-root"]\'))',
        ),
      );
      await cdp.send('Page.reload');
      await waitFor(
        cdp,
        'window.__t6346 && document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-fw-root"]\')',
        'reload preserves imp::flywheel',
      );
      const postReloadToken = await cdp.eval<string>(
        'window.__t6346.pageToken',
      );
      assert.notEqual(postReloadToken, token);

      // Navigate to Settings > Plugins > flywheel while `channel=imp::flywheel` is active.
      await cdp.eval(
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "settings", section: "flywheel" })',
      );
      await waitFor(
        cdp,
        'Boolean(document.querySelector(\'[data-setting-input="flywheel.show_in_chat"]\'))',
        'flywheel.show_in_chat switch rendered in Settings > Plugins > flywheel',
      );
      await waitFrames(cdp, 4);
      await maybeShot(cdp, 'desktop_1440_settings_flywheel');

      // Toggle `show_in_chat` OFF via the real <imp-switch>.
      await clickCenter(cdp, '[data-setting-input="flywheel.show_in_chat"]');
      await waitFor(
        cdp,
        'window.__t6346.fwState.showInChat === false',
        'show_in_chat patched to false',
      );
      await waitFrames(cdp, 4);
      // Verify viewer was NOT ripped out of Settings while toggling.
      assert.equal(
        await cdp.eval<string>('window.__t6346.wb.params.peek().view'),
        'settings',
      );

      // Return to Chat (zero reload): channel list collapsed, returned to `main`, zero flywheel leak.
      await cdp.eval(
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "chat" })',
      );
      await waitFor(
        cdp,
        '!document.querySelector(".swarm-channel-list") && document.querySelector(\'#pane-topbar button[data-view-action="true"]\')?.getAttribute("aria-expanded") === "false" && window.__t6346.wb.params.peek().channel === "" && document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-main-1"]\')',
        'collapsed to single-channel main after show_in_chat=false',
      );
      assert.equal(
        await cdp.eval<string | null>(
          'new URLSearchParams(window.location.search).get("channel")',
        ),
        null,
      );
      assert.equal(
        await cdp.eval<boolean>(
          'Boolean(document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-fw-root"]\'))',
        ),
        false,
        'hidden imp::flywheel messages must never leak into main',
      );
      await maybeShot(cdp, 'desktop_1440_main_collapsed');

      // Toggle `show_in_chat` back ON -> `imp::flywheel` reappears with zero reload.
      await cdp.eval(
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "settings", section: "flywheel" })',
      );
      await waitFor(
        cdp,
        '(() => { const el = document.querySelector(\'[data-setting-input="flywheel.show_in_chat"]\'); if (!el || el.hasAttribute("disabled")) return false; const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && !el.checked; })()',
        'flywheel.show_in_chat switch re-shown and unchecked',
      );
      await waitFrames(cdp, 4);
      await clickCenter(cdp, '[data-setting-input="flywheel.show_in_chat"]');
      await waitFor(
        cdp,
        'window.__t6346.fwState.showInChat === true',
        'show_in_chat patched back to true',
      );
      await cdp.eval(
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "chat", channel: "imp::flywheel", thread: "msg-fw-root" })',
      );
      await waitFor(
        cdp,
        'document.querySelectorAll(\'.swarm-channel-list .swarm-channel-row\').length === 2 && document.querySelector("#pane-thread .swarm-thread[data-open=\\"true\\"]")',
        'imp::flywheel + thread restored after show_in_chat=true',
      );

      // Live plugin disable (e.g. from another tab/SSE) while actively viewing `imp::flywheel` thread:
      // immediately collapses channel list, closes hidden thread, and returns viewer to `main`.
      await cdp.eval(
        '(async () => { window.__t6346.fwState.enabled = false; await window.__t6346.projectFlywheelChannel(); })()',
      );
      await waitFor(
        cdp,
        '!document.querySelector(".swarm-channel-list") && !document.querySelector(".swarm-channel-trigger") && !document.querySelector(".swarm-channel-drawer") && document.querySelector(\'#pane-topbar button[data-view-action="true"]\')?.getAttribute("aria-expanded") === "false" && window.__t6346.wb.params.peek().channel === "" && window.__t6346.wb.params.peek().thread === "" && document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-main-1"]\')',
        'live plugin disable returned active viewer from imp::flywheel thread to main',
      );

      // Re-enable plugin -> 2-channel list returns immediately, still zero page reload.
      await cdp.eval(
        '(async () => { window.__t6346.fwState.enabled = true; await window.__t6346.projectFlywheelChannel(); })()',
      );
      await waitFor(
        cdp,
        'document.querySelectorAll(\'.swarm-channel-list .swarm-channel-row\').length === 2',
        'live plugin re-enable restored 2-channel list',
      );
      assert.equal(
        await cdp.eval<string>('window.__t6346.pageToken'),
        postReloadToken,
        'all toggles must happen with zero page reload',
      );

      // Also verify `flywheel.enabled` switch in Settings > Plugins > flywheel.
      await cdp.eval(
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "settings", section: "flywheel" })',
      );
      await waitFor(
        cdp,
        '(() => { const el = document.querySelector(\'[data-setting-input="flywheel.enabled"]\'); if (!el || el.hasAttribute("disabled")) return false; const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && el.checked; })()',
        'flywheel.enabled switch visible and checked',
      );
      await waitFrames(cdp, 4);
      await clickCenter(cdp, '[data-setting-input="flywheel.enabled"]');
      await waitFor(
        cdp,
        'window.__t6346.fwState.enabled === false',
        'flywheel.enabled patched to false',
      );

      // Deep-linking to `imp::flywheel` while hidden/disabled, and legacy channels, all fall back to `main`.
      for (const q of [
        '/?view=chat&channel=imp::flywheel&seed_show=0',
        '/?view=chat&channel=imp%3A%3Aflywheel&seed_enabled=0',
        '/?view=chat&channel=general',
        '/?view=chat&channel=imp::unknown',
      ]) {
        await loadPage(q);
        await waitFor(
          cdp,
          'window.__t6346.wb.params.peek().channel === "" && document.querySelector(\'.swarm-feed article.swarm-entry[data-message-id="msg-main-1"]\')',
          `fallback to main for ${q}`,
        );
        if (q.includes('seed_')) {
          assert.equal(
            await cdp.eval<boolean>(
              'Boolean(document.querySelector(".swarm-channel-list") || document.querySelector(".swarm-channel-drawer"))',
            ),
            false,
            `${q} must keep channel drawer unmounted in single-channel mode until opened`,
          );
        }
      }
    });

    it('has 0px horizontal overflow and >=44px coarse-pointer hit targets across 375x812, 851x488, 851x785, and 1440x900', async () => {
      assert.ok(cdp);
      const viewports = [
        {w: 375, h: 812, coarse: true, name: 'mobile_375x812'},
        {w: 851, h: 488, coarse: true, name: 'fold_851x488'},
        {w: 851, h: 785, coarse: true, name: 'fold_851x785'},
        {w: 1440, h: 900, coarse: false, name: 'desktop_1440x900'},
      ] as const;

      await setViewport(cdp, 1440, 900, false);
      await loadPage('/?view=chat&channel=imp::flywheel');

      for (const vp of viewports) {
        await setViewport(cdp, vp.w, vp.h, vp.coarse);
        // Feed view check.
        await cdp.eval(
          'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "chat", channel: "imp::flywheel", thread: "" })',
        );
        await waitFrames(cdp, 5);
        const feedMetrics = await cdp.eval<{
          docOverflow: number;
          bodyOverflow: number;
          topbarOverflow: number;
          feedBarHidden: boolean;
          feedBarHeight: number;
          hasInlineTrigger: boolean;
          trigger: {w: number; h: number} | null;
        }>(`(() => {
          const de = document.documentElement;
          const bar = document.querySelector('.swarm-feed-bar');
          const topbar = document.querySelector('.imp-wb-topbar');
          const trig = document.querySelector('#pane-topbar button[data-view-action="true"]');
          const tr = trig ? trig.getBoundingClientRect() : null;
          return {
            docOverflow: de.scrollWidth - de.clientWidth,
            bodyOverflow: document.body.scrollWidth - document.body.clientWidth,
            topbarOverflow: topbar ? topbar.scrollWidth - topbar.clientWidth : 0,
            feedBarHidden: Boolean(bar?.hidden),
            feedBarHeight: bar ? bar.getBoundingClientRect().height : 0,
            hasInlineTrigger: Boolean(document.querySelector('.swarm-channel-trigger')),
            trigger: tr ? { w: tr.width, h: tr.height } : null,
          };
        })()`);
        assert.ok(
          feedMetrics.docOverflow <= 0,
          `${vp.name} feed doc overflow: ${feedMetrics.docOverflow}px`,
        );
        assert.ok(
          feedMetrics.bodyOverflow <= 0,
          `${vp.name} feed body overflow: ${feedMetrics.bodyOverflow}px`,
        );
        assert.ok(
          feedMetrics.topbarOverflow <= 0,
          `${vp.name} topbar overflow: ${feedMetrics.topbarOverflow}px`,
        );
        assert.equal(feedMetrics.hasInlineTrigger, false, `${vp.name} zero inline channel trigger`);
        assert.equal(feedMetrics.feedBarHidden && feedMetrics.feedBarHeight === 0, true, `${vp.name} zero idle feed bar row`);
        assert.ok(feedMetrics.trigger, `${vp.name} top-left Chat trigger mounted`);
        if (vp.coarse) {
          assert.ok(
            feedMetrics.trigger.h >= 44 && feedMetrics.trigger.w >= 44,
            `${vp.name} trigger hit target ${feedMetrics.trigger.w}x${feedMetrics.trigger.h} must be >= 44x44`,
          );
        }
        await maybeShot(cdp, `${vp.name}_feed`);

        // Open slide-over drawer check: leading edge, full height, top-most above chrome, >=44px rows on coarse.
        await clickCenter(cdp, '#pane-topbar button[data-view-action="true"]');
        await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', `${vp.name} drawer open`);
        await waitFrames(cdp, 3);
        const drwMetrics = await cdp.eval<{
          docOverflow: number;
          left: number;
          top: number;
          height: number;
          width: number;
          navOverflow: number;
          topHitInDrawer: boolean;
          bottomHitInDrawer: boolean;
          close: {w: number; h: number};
          rows: Array<{id: string; w: number; h: number}>;
        }>(`(() => {
          const de = document.documentElement;
          const d = document.querySelector('.swarm-channel-drawer');
          const dr = d.getBoundingClientRect();
          const nav = d.querySelector('.swarm-channel-list');
          const cb = d.querySelector('.imp-drawer-close').getBoundingClientRect();
          const topEl = document.elementFromPoint(Math.min(24, dr.width / 2), 16);
          const botEl = document.elementFromPoint(Math.min(24, dr.width / 2), window.innerHeight - 16);
          const rows = [...d.querySelectorAll('.swarm-channel-row')].map((b) => {
            const r = b.getBoundingClientRect();
            return { id: b.getAttribute('data-channel') || '', w: r.width, h: r.height };
          });
          return {
            docOverflow: de.scrollWidth - de.clientWidth,
            left: dr.left,
            top: dr.top,
            height: dr.height,
            width: dr.width,
            navOverflow: nav.scrollWidth - nav.clientWidth,
            topHitInDrawer: Boolean(topEl && d.contains(topEl)),
            bottomHitInDrawer: Boolean(botEl && d.contains(botEl)),
            close: { w: cb.width, h: cb.height },
            rows,
          };
        })()`);
        assert.ok(drwMetrics.docOverflow <= 0, `${vp.name} drawer doc overflow: ${drwMetrics.docOverflow}px`);
        assert.ok(Math.abs(drwMetrics.left) <= 0.5, `${vp.name} drawer anchored at leading edge: ${drwMetrics.left}`);
        assert.ok(Math.abs(drwMetrics.top) <= 0.5 && Math.abs(drwMetrics.height - vp.h) <= 1, `${vp.name} drawer full height: top=${drwMetrics.top} h=${drwMetrics.height}`);
        assert.ok(drwMetrics.width < vp.w, `${vp.name} drawer leaves scrim margin: ${drwMetrics.width} < ${vp.w}`);
        assert.ok(drwMetrics.navOverflow <= 0, `${vp.name} drawer nav overflow: ${drwMetrics.navOverflow}px`);
        assert.equal(drwMetrics.topHitInDrawer, true, `${vp.name} drawer paints above topbar`);
        assert.equal(drwMetrics.bottomHitInDrawer, true, `${vp.name} drawer paints above bottombar/composer`);
        assert.equal(drwMetrics.rows.length, 2, `${vp.name} row count`);
        if (vp.coarse) {
          assert.ok(drwMetrics.close.h >= 44 && drwMetrics.close.w >= 44, `${vp.name} close hit target ${drwMetrics.close.w}x${drwMetrics.close.h}`);
          for (const t of drwMetrics.rows) {
            assert.ok(t.h >= 44 && t.w >= 44, `${vp.name} row ${t.id} hit target ${t.w}x${t.h} must be >= 44x44`);
          }
        }
        await maybeShot(cdp, `${vp.name}_drawer`);
        await clickCenter(cdp, '.swarm-channel-drawer .imp-drawer-close');
        await waitFor(cdp, '!document.querySelector(".swarm-channel-drawer[open]") && document.activeElement === document.querySelector(\'#pane-topbar button[data-view-action="true"]\')', `${vp.name} close returns focus`);

        // Thread view check.
        await cdp.eval(
          'window.__t6346.wb.dispatcher.dispatch("swarm.thread.open", { threadId: "msg-fw-root" })',
        );
        await waitFor(
          cdp,
          'Boolean(document.querySelector("#pane-thread .swarm-thread[data-open=\\"true\\"]"))',
          `${vp.name} thread open`,
        );
        await waitFrames(cdp, 5);
        const threadOverflow = await cdp.eval<{doc: number; body: number}>(`(() => ({
          doc: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          body: document.body.scrollWidth - document.body.clientWidth,
        }))()`);
        assert.ok(
          threadOverflow.doc <= 0 && threadOverflow.body <= 0,
          `${vp.name} thread overflow: ${JSON.stringify(threadOverflow)}`,
        );
        if (vp.name === 'mobile_375x812') {
          await maybeShot(cdp, `${vp.name}_thread`);
        }
      }

      assert.deepEqual(
        await cdp.eval<string[]>('window.__t6346.widgetErrors'),
        [],
      );
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('docks active feed filter inside the in-flow channel bar with zero reply-count overlap, truncation, Escape clear & SSE focus preservation', async () => {
      assert.ok(cdp);
      errors.length = 0;

      const seedElevenRepliesAndMention = async (): Promise<void> => {
        await cdp!.eval(`(async () => {
          const { transport } = window.__t6346;
          const baseTs = Date.UTC(2026, 11, 18, 12, 10, 0);
          const ops = [];
          for (let i = 1; i <= 11; i++) {
            const id = 'msg-main-1-r' + i;
            ops.push({
              PutNode: {
                id,
                tags: ['message', 'channel:main'],
                body: {
                  author: i % 2 === 0 ? 'human:alex' : 'agent:lead',
                  text: i === 11 ? 'Follow-up for @alex on about:note-77' : 'Reply #' + i,
                  seq: 100 + i,
                  created_at: baseTs + i * 1000,
                  channel: 'main',
                  reply_to: 'msg-main-1',
                  thread_id: 'msg-main-1',
                },
              },
            });
            ops.push({ PutEdge: { src: id, kind: 'reply_to', dst: 'node:msg-main-1' } });
          }
          ops.push({
            PutNode: {
              id: 'msg-main-chip',
              tags: ['message', 'channel:main'],
              body: {
                author: 'agent:lead',
                text: 'Ping @alex regarding the linked note',
                seq: 200,
                created_at: baseTs + 60_000,
                channel: 'main',
              },
            },
          });
          ops.push({ PutEdge: { src: 'msg-main-chip', kind: 'about', dst: 'node:note-77' } });
          for (let i = 1; i <= 20; i++) {
            const id = 'msg-main-pad-' + i;
            ops.push({
              PutNode: {
                id,
                tags: ['message', 'channel:main'],
                body: {
                  author: 'human:alex',
                  text: 'Scrollable @alex entry ' + i + ' to test overlap across scroll positions.',
                  seq: 200 + i,
                  created_at: baseTs + (60 + i * 60) * 1000,
                  channel: 'main',
                },
              },
            });
          }
          const res = await transport.commit({ storeId: 'default', clientOpId: 'seed-filter-bar', preconditions: [], ops }, new AbortController().signal);
          if (!res.ok) throw new Error('seed-filter-bar failed: ' + JSON.stringify(res));
        })()`);
      };

      const measureFilterLayout = async () =>
        cdp!.eval<{
          hasBar: boolean;
          pillInBar: boolean;
          navInBar: boolean;
          pillsPosition: string;
          pillVisible: boolean;
          pillText: string;
          pillRect: {left: number; top: number; right: number; bottom: number; width: number; height: number} | null;
          barRect: {left: number; top: number; right: number; bottom: number; width: number; height: number} | null;
          navRect: {left: number; top: number; right: number; bottom: number; width: number; height: number} | null;
          feedRect: {left: number; top: number; right: number; bottom: number; width: number; height: number} | null;
          clearIconInsidePill: boolean;
          docOverflow: number;
          barOverflow: number;
          navOverflow: number;
          overlapsFeedStream: boolean;
          overlapsNav: boolean;
          overlapsReplyPill: boolean;
          replyText: string;
          indicatorWidth: number;
          channelElCount: number;
          pillBg: string;
          pillFg: string;
          barBorderColor: string;
        }>(`(() => {
          const rect = (el) => {
            if (!el) return null;
            const r = el.getBoundingClientRect();
            return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height };
          };
          const overlaps = (a, b) => Boolean(
            a && b && a.width > 0 && a.height > 0 && b.width > 0 && b.height > 0
            && a.left < b.right - 0.5 && a.right > b.left + 0.5
            && a.top < b.bottom - 0.5 && a.bottom > b.top + 0.5
          );
          const feedWrap = document.querySelector('.swarm-feed');
          const bar = document.querySelector('.swarm-feed-bar');
          const pills = document.querySelector('.swarm-feed-pills');
          const pill = document.querySelector('.swarm-filter-pill');
          const nav = document.querySelector('#pane-topbar button[data-view-action="true"]');
          const stream = document.querySelector('.swarm-feed-stream');
          const reply = document.querySelector('.swarm-feed article[data-message-id="msg-main-1"] .swarm-entry-actions');
          const icons = pill ? [...pill.querySelectorAll('imp-icon')] : [];
          const clearIcon = icons[icons.length - 1] || null;
          const ind = nav ? nav.querySelector('.imp-wb-breadcrumb-label') : null;
          const pr = rect(pill);
          const br = rect(bar);
          const nr = rect(nav);
          const sr = rect(stream);
          const rr = rect(reply);
          const cr = rect(clearIcon);
          const de = document.documentElement;
          const pillCs = pill ? getComputedStyle(pill) : null;
          const barCs = bar ? getComputedStyle(bar) : null;
          const pillsCs = pills ? getComputedStyle(pills) : null;
          return {
            hasBar: Boolean(bar && !bar.hidden),
            pillInBar: Boolean(bar && pill && bar.contains(pill)),
            navInBar: Boolean(bar && nav && bar.contains(nav)),
            pillsPosition: pillsCs ? pillsCs.position : '',
            pillVisible: Boolean(pill && !pill.hidden && pr && pr.width > 0 && pr.height > 0),
            pillText: pill?.querySelector('.swarm-filter-pill-text')?.textContent ?? '',
            pillRect: pr,
            barRect: br,
            navRect: nr,
            feedRect: sr,
            clearIconInsidePill: Boolean(pr && cr && cr.width > 0 && cr.right <= pr.right + 0.5 && cr.left >= pr.left - 0.5),
            docOverflow: de.scrollWidth - de.clientWidth,
            barOverflow: bar ? bar.scrollWidth - bar.clientWidth : 0,
            navOverflow: nav ? nav.scrollWidth - nav.clientWidth : 0,
            overlapsFeedStream: overlaps(pr, sr),
            overlapsNav: overlaps(pr, nr),
            overlapsReplyPill: overlaps(pr, rr),
            replyText: reply?.textContent?.trim() ?? '',
            indicatorWidth: ind ? ind.getBoundingClientRect().width : 0,
            channelElCount: (feedWrap ? feedWrap.querySelectorAll('[class*="channel"], [data-channel]').length : 0) + document.querySelectorAll('.swarm-channel-drawer').length,
            pillBg: pillCs?.backgroundColor ?? '',
            pillFg: pillCs?.color ?? '',
            barBorderColor: barCs?.borderBlockEndColor ?? '',
          };
        })()`);

      // 1. Reproduce exact 1680x1822 terminal-light split view with open thread + q=@alex + 11 replies.
      await setViewport(cdp, 1680, 1822, false);
      await loadPage('/?view=chat&thread=msg-main-1&q=%40alex');
      await seedElevenRepliesAndMention();
      await cdp.eval(`(() => {
        document.documentElement.dataset.theme = 'terminal';
        document.documentElement.dataset.scheme = 'light';
      })()`);
      await waitFor(
        cdp,
        '(() => { const sc = document.querySelector(".swarm-feed-stream")?.scrollerElement; if (sc && sc.scrollTop > 0) { sc.scrollTop = 0; sc.dispatchEvent(new Event("scroll")); } return Boolean(document.querySelector(\'.swarm-feed article[data-message-id="msg-main-1"] .swarm-reply-bar\')?.textContent?.includes("11 replies")) && Boolean(document.querySelector("#pane-thread .swarm-thread[data-open=\\"true\\"]")); })()',
        '11 replies + open thread in 1680x1822 split view',
      );
      await cdp.eval(`(() => {
        const sc = document.querySelector('.swarm-feed-stream')?.scrollerElement;
        if (sc) { sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll')); }
      })()`);
      await waitFrames(cdp, 5);

      const m1680 = await measureFilterLayout();
      assert.equal(m1680.pillVisible, true, 'filter pill visible from ?q=%40alex');
      assert.equal(m1680.pillText, '@alex');
      assert.equal(m1680.overlapsReplyPill, false, `filter pill must not overlap 11 replies: ${JSON.stringify({pill: m1680.pillRect, reply: m1680.replyText})}`);
      assert.equal(m1680.overlapsFeedStream, false, 'filter pill must sit strictly above feed stream');
      assert.equal(m1680.hasBar && m1680.pillInBar && !m1680.navInBar, true, 'filter pill lives in .swarm-feed-bar while channel trigger lives in topbar');
      assert.notEqual(m1680.pillsPosition, 'absolute', 'filter pills must be in normal flow');
      assert.equal(m1680.overlapsNav, false, 'filter pill must not overlap channel trigger');
      assert.equal(m1680.clearIconInsidePill, true, 'clear icon must remain inside filter pill');
      assert.ok(m1680.indicatorWidth > 0, 'active channel trigger label must measure non-zero width');
      assert.ok(m1680.docOverflow <= 0 && m1680.barOverflow <= 0 && m1680.navOverflow <= 0, `1680 overflow: ${JSON.stringify(m1680)}`);
      await maybeShot(cdp, 'filter_1680x1822_terminal_light');

      // Also verify terminal dark theme updates resolved token colors cleanly.
      await cdp.eval(`document.documentElement.dataset.scheme = 'dark'`);
      await waitFrames(cdp, 3);
      const mDark = await measureFilterLayout();
      assert.notEqual(mDark.pillBg, m1680.pillBg, 'terminal dark must update filter pill background token');
      assert.notEqual(mDark.pillFg, m1680.pillFg, 'terminal dark must update filter pill foreground token');
      assert.notEqual(mDark.barBorderColor, m1680.barBorderColor, 'terminal dark must update bar border token');
      await maybeShot(cdp, 'filter_1680x1822_terminal_dark');
      await cdp.eval(`document.documentElement.dataset.scheme = 'light'`);

      // 2. Check 1440x900 split view (top + scrolled), 768x1024 tablet, and 375x812 mobile (short + long query).
      await setViewport(cdp, 1440, 900, false);
      await cdp.eval(`(() => {
        const sc = document.querySelector('.swarm-feed-stream')?.scrollerElement;
        if (sc) { sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll')); }
      })()`);
      await waitFrames(cdp, 4);
      const m1440Top = await measureFilterLayout();
      assert.equal(m1440Top.overlapsFeedStream, false, '1440x900 top: no stream overlap');
      assert.equal(m1440Top.overlapsReplyPill, false, '1440x900 top: no reply overlap');
      assert.ok(m1440Top.barOverflow <= 0 && m1440Top.docOverflow <= 0);
      await cdp.eval(`(() => {
        const sc = document.querySelector('.swarm-feed-stream')?.scrollerElement;
        if (sc) { sc.scrollTop = 180; sc.dispatchEvent(new Event('scroll')); }
      })()`);
      await waitFrames(cdp, 4);
      const m1440Scrolled = await measureFilterLayout();
      assert.equal(m1440Scrolled.overlapsFeedStream, false, '1440x900 scrolled: no stream overlap');
      assert.ok(m1440Scrolled.barRect!.bottom <= m1440Scrolled.feedRect!.top + 0.5, 'feed bar stays strictly above clipped feed stream while scrolled');

      // 3. Long filter query + 3rd plugin channel across tablet (768x1024) and mobile (375x812 coarse).
      const longQ = 'about:msg-01a291d1-193a-74a7-9a9e-ff6045a13b12 extra multi-word query terms';
      await cdp.eval(`(async () => {
        await window.__t6346.transport.commit({
          storeId: 'default',
          clientOpId: 'seed-ch-extra',
          preconditions: [],
          ops: [{
            PutNode: {
              id: 'channel:imp::telemetry',
              tags: ['channel', 'plugin_channel', 'plugin:telemetry', 'channel:imp::telemetry'],
              body: { name: 'imp::telemetry', plugin: 'telemetry', source: 'plugin', enabled: true, show_in_chat: true, visible: true, order: 20 },
            },
          }],
        }, new AbortController().signal);
        await window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '', q: ${JSON.stringify(longQ)} });
      })()`);
      await waitFor(
        cdp,
        `document.querySelectorAll('.swarm-channel-list .swarm-channel-row').length === 3 && document.querySelector('.swarm-filter-pill-text')?.textContent === ${JSON.stringify(longQ)}`,
        '3 channels + long filter query',
      );
      for (const vp of [
        {w: 768, h: 1024, coarse: true, name: 'tablet_768x1024'},
        {w: 375, h: 812, coarse: true, name: 'mobile_375x812'},
      ] as const) {
        await setViewport(cdp, vp.w, vp.h, vp.coarse);
        const m = await measureFilterLayout();
        assert.equal(m.pillVisible, true, `${vp.name} pill visible`);
        assert.equal(m.overlapsNav, false, `${vp.name} pill does not overlap trigger`);
        assert.equal(m.clearIconInsidePill, true, `${vp.name} clear icon stays visible inside pill`);
        assert.ok(m.pillRect!.right <= m.barRect!.right + 0.5, `${vp.name} pill stays inside bar right edge`);
        assert.ok(m.navRect!.width >= 44 && m.navRect!.height >= 44 && m.indicatorWidth > 16, `${vp.name} top-left Chat trigger keeps >=44x44 readable size (${m.navRect!.width}x${m.navRect!.height})`);
        assert.ok(m.pillRect!.height >= 44 && m.pillRect!.width >= 44, `${vp.name} touch target ${m.pillRect!.width}x${m.pillRect!.height} >= 44x44`);
        assert.ok(m.docOverflow <= 0 && m.barOverflow <= 0 && m.navOverflow <= 0, `${vp.name} overflow: doc=${m.docOverflow} bar=${m.barOverflow} nav=${m.navOverflow}`);
        await maybeShot(cdp, `filter_${vp.name}_long`);
      }

      // 4. Focus preservation across live Store/SSE updates + click clear + @mention/about: + Escape clear.
      await setViewport(cdp, 1440, 900, false);
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-main-1', q: '@alex' })`);
      await waitFor(cdp, 'document.querySelector(".swarm-filter-pill-text")?.textContent === "@alex" && Boolean(document.querySelector("#pane-thread .swarm-thread[data-open=\\"true\\"]"))', 'restore @alex + thread');
      await cdp.eval(`(() => {
        const p = document.querySelector('.swarm-filter-pill');
        window.__pillRef = p;
        p.focus();
      })()`);
      await cdp.eval(`(async () => {
        await window.__t6346.transport.commit({
          storeId: 'default',
          clientOpId: 'sse-live-msg',
          preconditions: [],
          ops: [{
            PutNode: {
              id: 'msg-main-live',
              tags: ['message', 'channel:main'],
              body: { author: 'agent:lead', text: 'Live SSE update for @alex', seq: 999, created_at: Date.now(), channel: 'main' },
            },
          }],
        }, new AbortController().signal);
      })()`);
      await waitFrames(cdp, 5);
      const focusKept = await cdp.eval<{sameNode: boolean; focused: boolean}>(`(() => {
        const p = document.querySelector('.swarm-filter-pill');
        return { sameNode: p === window.__pillRef, focused: document.activeElement === p };
      })()`);
      assert.deepEqual(focusKept, {sameNode: true, focused: true}, 'filter pill DOM node and focus preserved across live Store update');

      // Escape while filter pill is focused clears filter WITHOUT closing the open thread pane.
      await cdp.send('Input.dispatchKeyEvent', {type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27});
      await cdp.send('Input.dispatchKeyEvent', {type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27});
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().q === "" && document.querySelector(".swarm-filter-pill")?.hidden === true',
        'Escape on filter pill clears filter',
      );
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().thread'), 'msg-main-1', 'Escape on filter pill preserves open thread');
      assert.equal(await cdp.eval<string | null>('new URLSearchParams(window.location.search).get("q")'), null, 'q removed from URL');
      assert.equal(await cdp.eval<boolean>('document.querySelector(".swarm-feed-bar")?.hidden === true && document.querySelector(".swarm-feed-bar")?.getBoundingClientRect().height === 0'), true, 'feed bar collapses to 0px even with multiple channels when filter is cleared');

      // Click @mention and about: chips -> sets q + URL; click clear button -> clears q.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
      await waitFrames(cdp, 3);
      await cdp.eval(`(() => {
        const f = document.querySelector('.swarm-feed-stream');
        f?.scrollToItem?.('msg-main-chip', { align: 'center' });
      })()`);
      await waitFor(cdp, 'Boolean(document.querySelector(\'.swarm-feed article[data-message-id="msg-main-chip"] .swarm-mention-chip\'))', 'mention chip mounted');
      await clickCenter(cdp, '.swarm-feed article[data-message-id="msg-main-chip"] .swarm-mention-chip');
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === "@alex"', '@mention click syncs URL q');
      await clickCenter(cdp, '.swarm-filter-pill');
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === null && document.querySelector(".swarm-filter-pill")?.hidden === true', 'clicking filter pill clears URL q');

      await cdp.eval(`document.querySelector('.swarm-feed-stream')?.scrollToItem?.('msg-main-chip', { align: 'center' })`);
      await waitFor(cdp, 'Boolean(document.querySelector(\'.swarm-feed article[data-message-id="msg-main-chip"] .swarm-link-chip\'))', 'about chip mounted');
      await clickCenter(cdp, '.swarm-feed article[data-message-id="msg-main-chip"] .swarm-link-chip');
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === "about:note-77"', 'about: click syncs URL q');
      // Escape with no open thread clears active filter.
      await cdp.send('Input.dispatchKeyEvent', {type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27});
      await cdp.send('Input.dispatchKeyEvent', {type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27});
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === null', 'Escape clears active filter when no thread is open');

      // Editing/updating the filter via /find in the omnibox updates the docked pill & URL q.
      await sendViaOmnibox(cdp, '/find @alex');
      await waitFor(
        cdp,
        'new URLSearchParams(window.location.search).get("q") === "@alex" && document.querySelector(".swarm-filter-pill-text")?.textContent === "@alex"',
        '/find updates docked filter pill and URL q',
      );
      await sendViaOmnibox(cdp, '/find');
      await waitFor(
        cdp,
        'new URLSearchParams(window.location.search).get("q") === null && document.querySelector(".swarm-filter-pill")?.hidden === true',
        'empty /find clears docked filter pill and URL q',
      );

      // 5. Single-channel mode: active filter shows compact in-flow bar with 0 channel elements; clearing hides bar completely.
      await loadPage('/?view=chat&seed_show=0&q=%40alex');
      await seedElevenRepliesAndMention();
      await waitFor(
        cdp,
        '(() => { const sc = document.querySelector(".swarm-feed-stream")?.scrollerElement; if (sc && sc.scrollTop > 0) { sc.scrollTop = 0; sc.dispatchEvent(new Event("scroll")); } return Boolean(document.querySelector(\'.swarm-feed article[data-message-id="msg-main-1"] .swarm-reply-bar\')?.textContent?.includes("11 replies")); })()',
        'single-channel 11 replies',
      );
      await cdp.eval(`(() => {
        const sc = document.querySelector('.swarm-feed-stream')?.scrollerElement;
        if (sc) { sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll')); }
      })()`);
      await waitFrames(cdp, 4);
      const mSingle = await measureFilterLayout();
      assert.equal(mSingle.hasBar && mSingle.pillInBar, true, 'single-channel shows compact in-flow bar when filter is active');
      assert.equal(mSingle.channelElCount, 0, 'single-channel renders 0 channel DOM elements');
      assert.equal(mSingle.overlapsFeedStream, false, 'single-channel filter pill never overlaps feed stream');
      assert.equal(mSingle.overlapsReplyPill, false, 'single-channel filter pill never overlaps 11 replies');
      await clickCenter(cdp, '.swarm-filter-pill');
      await waitFor(cdp, 'document.querySelector(".swarm-feed-bar")?.hidden === true', 'single-channel bar collapses completely when filter is cleared');

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('supports slide-over keyboard nav, Escape/backdrop/swipe dismiss, thread coexistence, unread cues, many/long channels, preserveDom, <300ms motion & history sync', async () => {
      assert.ok(cdp);
      const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
        const text = key === 'Enter' ? '\r' : key === ' ' ? ' ' : undefined;
        await cdp!.send('Input.dispatchKeyEvent', {type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...(text ? {text} : {})});
        if (text) {
          await cdp!.send('Input.dispatchKeyEvent', {type: 'char', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, text});
        }
        await cdp!.send('Input.dispatchKeyEvent', {type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk});
      };

      // 1. Desktop 1440x900 with open trailing thread pane + active q= filter.
      await setViewport(cdp, 1440, 900, false);
      await loadPage('/?view=chat&thread=msg-main-1&q=Morning');
      await waitFor(
        cdp,
        'Boolean(document.querySelector("#pane-thread .swarm-thread[data-open=\\"true\\"]")) && document.querySelector(".swarm-filter-pill-text")?.textContent === "Morning"',
        'desktop thread + filter ready',
      );
      const initialOverflow = await cdp.eval<string>('document.documentElement.style.overflow');

      // Keyboard open via Enter on top-left Chat trigger -> ARIA dialog semantics + initial focus on active channel row.
      const trigSel = '#pane-topbar button[data-view-action="true"]';
      const dotSel = '#pane-topbar button[data-view-action="true"] [data-part="breadcrumb-indicator"]';
      await cdp.eval(`document.querySelector(${JSON.stringify(trigSel)}).focus()`);
      await pressKey('Enter', 'Enter', 13);
      await waitFor(
        cdp,
        'Boolean(document.querySelector(".swarm-channel-drawer[open]")) && document.activeElement?.getAttribute("data-channel") === "main"',
        'Enter opens drawer and focuses active main row',
      );
      const ariaAndThread = await cdp.eval<{
        role: string | null;
        modal: string | null;
        labelledByText: string;
        navLabel: string | null;
        hasScrim: boolean;
        drawerRight: number;
        threadLeft: number;
        scrimCoversThread: boolean;
        locked: string;
      }>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        const t = document.querySelector('#pane-thread');
        const tr = t.getBoundingClientRect();
        const dr = d.getBoundingClientRect();
        const lblId = d.getAttribute('aria-labelledby') || '';
        const midThreadEl = document.elementFromPoint(tr.left + tr.width / 2, tr.top + tr.height / 2);
        return {
          role: d.getAttribute('role'),
          modal: d.getAttribute('aria-modal'),
          labelledByText: document.getElementById(lblId)?.textContent || '',
          navLabel: d.querySelector('nav.swarm-channel-list')?.getAttribute('aria-label') ?? null,
          hasScrim: Boolean(document.querySelector('.imp-drawer-scrim')),
          drawerRight: dr.right,
          threadLeft: tr.left,
          scrimCoversThread: Boolean(midThreadEl?.classList.contains('imp-drawer-scrim')),
          locked: document.documentElement.style.overflow,
        };
      })()`);
      assert.equal(ariaAndThread.role, 'dialog');
      assert.equal(ariaAndThread.modal, 'true');
      assert.equal(ariaAndThread.labelledByText, 'Channels');
      assert.equal(ariaAndThread.navLabel, 'Channels');
      assert.equal(ariaAndThread.hasScrim, true);
      assert.ok(ariaAndThread.drawerRight < ariaAndThread.threadLeft, 'leading drawer does not physically collide with trailing thread pane');
      assert.equal(ariaAndThread.scrimCoversThread, true, 'modal scrim cleanly overlays trailing thread pane');
      assert.equal(ariaAndThread.locked, 'hidden', 'modal drawer locks document scroll while open');
      await maybeShot(cdp, 'desktop_1440_drawer_with_thread');

      // Escape dismisses ONLY the drawer (preserves q= filter and open thread), returns focus & unlocks scroll.
      await pressKey('Escape', 'Escape', 27);
      await waitFor(
        cdp,
        `!document.querySelector(".swarm-channel-drawer[open]") && document.querySelector(".swarm-channel-drawer")?.hidden === true && document.activeElement === document.querySelector(${JSON.stringify(trigSel)})`,
        'Escape closes drawer and restores focus to top-left Chat trigger',
      );
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().q'), 'Morning', 'Escape on drawer keeps q= filter');
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().thread'), 'msg-main-1', 'Escape on drawer keeps open thread');
      assert.equal(await cdp.eval<string>('document.documentElement.style.overflow'), initialOverflow, 'scroll lock released on Escape');
      assert.equal(await cdp.eval<number>('document.querySelectorAll(".imp-drawer-scrim").length'), 0, 'scrim removed on close');

      // Backdrop click dismisses drawer and restores focus to top-left Chat trigger.
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'open for backdrop test');
      await cdp.send('Input.dispatchMouseEvent', {type: 'mouseMoved', x: 900, y: 400});
      await cdp.send('Input.dispatchMouseEvent', {type: 'mousePressed', x: 900, y: 400, button: 'left', clickCount: 1});
      await cdp.send('Input.dispatchMouseEvent', {type: 'mouseReleased', x: 900, y: 400, button: 'left', clickCount: 1});
      await waitFor(
        cdp,
        `!document.querySelector(".swarm-channel-drawer[open]") && document.activeElement === document.querySelector(${JSON.stringify(trigSel)})`,
        'backdrop click closes drawer and returns focus',
      );

      // Re-activating the top-left Chat trigger while open toggles the drawer closed.
      await cdp.eval(`document.querySelector(${JSON.stringify(trigSel)}).click()`);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'toggle open');
      await cdp.eval(`document.querySelector(${JSON.stringify(trigSel)}).click()`);
      await waitFor(
        cdp,
        `!document.querySelector(".swarm-channel-drawer[open]") && document.querySelector(${JSON.stringify(trigSel)})?.getAttribute("aria-expanded") === "false" && document.activeElement === document.querySelector(${JSON.stringify(trigSel)})`,
        'second activation toggles drawer closed and restores focus',
      );

      // 2. Full-motion <300ms spring duration & prefers-reduced-motion instant settle.
      await cdp.eval(`document.documentElement.setAttribute('data-motion', 'full')`);
      const openAnimDurs = await cdp.eval<number[]>(`(() => {
        document.querySelector(${JSON.stringify(trigSel)}).click();
        const d = document.querySelector('.swarm-channel-drawer');
        return d.getAnimations().map((a) => Number(a.effect?.getComputedTiming()?.duration || 0));
      })()`);
      assert.ok(openAnimDurs.length > 0, 'full motion runs compositor slide-over animation');
      for (const dur of openAnimDurs) {
        assert.ok(dur > 0 && dur < 300, `drawer open animation duration ${dur}ms must be < 300ms`);
      }
      await waitFor(cdp, 'document.querySelector(".swarm-channel-drawer")?.dataset.state === "open"', 'drawer finishes entering');
      const closeAnimDurs = await cdp.eval<number[]>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        d.close('programmatic');
        return d.getAnimations().map((a) => Number(a.effect?.getComputedTiming()?.duration || 0));
      })()`);
      for (const dur of closeAnimDurs) {
        assert.ok(dur > 0 && dur < 300, `drawer close animation duration ${dur}ms must be < 300ms`);
      }
      await waitFor(cdp, 'document.querySelector(".swarm-channel-drawer")?.hidden === true', 'drawer finishes exiting');
      assert.equal(await cdp.eval<string>('document.documentElement.style.overflow'), initialOverflow, 'scroll lock released after animated close');

      await cdp.eval(`document.documentElement.removeAttribute('data-motion')`);
      await cdp.send('Emulation.setEmulatedMedia', {features: [{name: 'prefers-reduced-motion', value: 'reduce'}]});
      const reducedAnims = await cdp.eval<number>(`(() => {
        document.querySelector(${JSON.stringify(trigSel)}).click();
        const d = document.querySelector('.swarm-channel-drawer');
        const n = d.getAnimations().length;
        d.close('programmatic');
        return n + d.getAnimations().length;
      })()`);
      assert.equal(reducedAnims, 0, 'prefers-reduced-motion suppresses drawer slide animations');
      await cdp.send('Emulation.setEmulatedMedia', {features: []});
      await cdp.eval(`document.documentElement.setAttribute('data-motion', 'reduce')`);

      // 3. Unread dot on closed top-left Chat trigger (0-CLS + DOM identity) + per-channel badge + keyboard nav + browser back.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '', q: '' })`);
      await waitFrames(cdp, 3);
      const beforeUnread = await cdp.eval<{dotHidden: boolean; width: number}>(`(() => {
        const t = document.querySelector(${JSON.stringify(trigSel)});
        window.__trigRef = t;
        return { dotHidden: document.querySelector(${JSON.stringify(dotSel)})?.hidden === true, width: t.getBoundingClientRect().width };
      })()`);
      assert.equal(beforeUnread.dotHidden, true, 'no unread dot before new activity arrives');
      await cdp.eval(`(async () => {
        await window.__t6346.transport.commit({
          storeId: 'default',
          clientOpId: 'sse-fw-unread-1',
          preconditions: [],
          ops: [
            { PutNode: { id: 'msg-fw-u1', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:worker1', text: 'New task update 1', seq: 50, created_at: Date.now(), channel: 'imp::flywheel' } } },
            { PutNode: { id: 'msg-fw-u2', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:reviewer', text: 'New task update 2', seq: 51, created_at: Date.now() + 1, channel: 'imp::flywheel', reply_to: 'msg-fw-root', thread_id: 'msg-fw-root' } } },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(
        cdp,
        `document.querySelector(${JSON.stringify(dotSel)})?.hidden === false && document.querySelector(${JSON.stringify(trigSel)})?.dataset.indicatorCount === "2"`,
        'top-left Chat trigger shows unread dot when another channel receives live SSE messages',
      );
      const afterUnread = await cdp.eval<{sameNode: boolean; width: number; aria: string}>(`(() => {
        const t = document.querySelector(${JSON.stringify(trigSel)});
        return { sameNode: t === window.__trigRef, width: t.getBoundingClientRect().width, aria: t.getAttribute('aria-label') || '' };
      })()`);
      assert.equal(afterUnread.sameNode, true, 'top-left Chat trigger DOM identity preserved on unread update');
      assert.ok(Math.abs(afterUnread.width - beforeUnread.width) <= 0.5, `unread dot must not shift trigger width: ${beforeUnread.width} -> ${afterUnread.width}`);
      assert.match(afterUnread.aria, /2 unread in other channels/);
      await maybeShot(cdp, 'desktop_1440_unread_trigger');

      // Open with Space, check badge "2", navigate with ArrowDown, select with Enter -> switches, closes, clears unread, returns focus.
      await cdp.eval(`document.querySelector(${JSON.stringify(trigSel)}).focus()`);
      await pressKey(' ', 'Space', 32);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'Space opens drawer');
      const badgeText = await cdp.eval<string>(
        'document.querySelector(\'.swarm-channel-row[data-channel="imp::flywheel"] .swarm-channel-badge\')?.textContent || ""',
      );
      assert.equal(badgeText, '2');
      await maybeShot(cdp, 'desktop_1440_drawer_unread');
      await pressKey('ArrowDown', 'ArrowDown', 40);
      assert.equal(await cdp.eval<string>('document.activeElement?.getAttribute("data-channel") || ""'), 'imp::flywheel');
      await pressKey('ArrowUp', 'ArrowUp', 38);
      assert.equal(await cdp.eval<string>('document.activeElement?.getAttribute("data-channel") || ""'), 'main');
      await pressKey('End', 'End', 35);
      assert.equal(await cdp.eval<string>('document.activeElement?.getAttribute("data-channel") || ""'), 'imp::flywheel');
      await pressKey('Enter', 'Enter', 13);
      await waitFor(
        cdp,
        `window.__t6346.wb.params.peek().channel === "imp::flywheel" && !document.querySelector(".swarm-channel-drawer[open]") && document.querySelector(${JSON.stringify(dotSel)})?.hidden === true && document.querySelector(${JSON.stringify(trigSel)})?.dataset.indicatorCount === "0" && document.activeElement === document.querySelector(${JSON.stringify(trigSel)})`,
        'Enter selects imp::flywheel, closes drawer, clears unread cue, and returns focus to Chat',
      );
      assert.equal(await cdp.eval<boolean>(`document.querySelector(${JSON.stringify(trigSel)}) === window.__trigRef`), true, 'trigger DOM node preserved across channel switch');

      // Browser back returns to main and syncs active channel breadcrumb.
      await cdp.eval('window.history.back()');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().channel === "" && document.querySelector(\'#pane-topbar [data-part="breadcrumb-current"]\')?.textContent === "main"',
        'browser back restores main channel and breadcrumb label',
      );

      // 4. Many channels (25) + long channel name: vertical scroll, ellipsis, 0 horizontal overflow, and preserveDom on live SSE.
      const longLabel = 'imp::extremely-long-plugin-channel-name-for-ellipsis-verification-without-overflow';
      await cdp.eval(`(async () => {
        const ops = [];
        for (let i = 1; i <= 24; i++) {
          const slug = 'extra-' + String(i).padStart(2, '0');
          const id = 'imp::' + slug;
          ops.push({
            PutNode: {
              id: 'channel:' + id,
              tags: ['channel', 'plugin_channel', 'plugin:' + slug, 'channel:' + id],
              body: {
                name: id,
                label: i === 1 ? ${JSON.stringify(longLabel)} : id,
                description: 'Extra channel ' + i,
                plugin: slug,
                source: 'plugin',
                enabled: true,
                show_in_chat: true,
                visible: true,
                order: 20 + i,
              },
            },
          });
        }
        await window.__t6346.transport.commit({ storeId: 'default', clientOpId: 'seed-many-ch', preconditions: [], ops }, new AbortController().signal);
      })()`);
      await waitFor(cdp, 'document.querySelectorAll(".swarm-channel-row").length === 26', '26 channels rendered');
      await setViewport(cdp, 375, 812, true);
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'mobile drawer open with 26 channels');
      await waitFrames(cdp, 3);
      const manyMetrics = await cdp.eval<{
        scrollH: number;
        clientH: number;
        navOverflowX: number;
        docOverflowX: number;
        longEllipsis: boolean;
        scrollTopSet: number;
      }>(`(() => {
        const nav = document.querySelector('.swarm-channel-list');
        const longTitle = document.querySelector('.swarm-channel-row[data-channel="imp::extra-01"] [data-part="title"]');
        const cs = getComputedStyle(longTitle);
        const focusRow = document.querySelector('.swarm-channel-row[data-channel="imp::extra-12"]');
        window.__drwRef = document.querySelector('.swarm-channel-drawer');
        window.__rowRef = focusRow;
        focusRow.focus({ preventScroll: true });
        nav.scrollTop = 220;
        return {
          scrollH: nav.scrollHeight,
          clientH: nav.clientHeight,
          navOverflowX: nav.scrollWidth - nav.clientWidth,
          docOverflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          longEllipsis: cs.textOverflow === 'ellipsis' && longTitle.scrollWidth > longTitle.clientWidth,
          scrollTopSet: nav.scrollTop,
        };
      })()`);
      assert.ok(manyMetrics.scrollH > manyMetrics.clientH, 'many channels scroll vertically inside panel');
      assert.ok(manyMetrics.navOverflowX <= 0 && manyMetrics.docOverflowX <= 0, `no horizontal overflow: ${JSON.stringify(manyMetrics)}`);
      assert.equal(manyMetrics.longEllipsis, true, 'long channel name truncates cleanly with ellipsis');
      assert.ok(manyMetrics.scrollTopSet >= 150, `expected scrolled panel, got ${manyMetrics.scrollTopSet}`);

      // Live SSE message + new channel arrival while drawer is open: stays open, preserves DOM node, focus, and scrollTop.
      await cdp.eval(`(async () => {
        await window.__t6346.transport.commit({
          storeId: 'default',
          clientOpId: 'sse-while-open',
          preconditions: [],
          ops: [
            { PutNode: { id: 'msg-extra-12-1', tags: ['message', 'channel:imp::extra-12'], body: { author: 'agent:lead', text: 'Ping 12', seq: 90, created_at: Date.now(), channel: 'imp::extra-12' } } },
            { PutNode: { id: 'channel:imp::extra-25', tags: ['channel', 'plugin_channel', 'plugin:extra-25', 'channel:imp::extra-25'], body: { name: 'imp::extra-25', plugin: 'extra-25', source: 'plugin', enabled: true, show_in_chat: true, visible: true, order: 99 } } },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(
        cdp,
        'document.querySelectorAll(".swarm-channel-row").length === 27 && document.querySelector(\'.swarm-channel-row[data-channel="imp::extra-12"]\')?.dataset.unread === "1"',
        'live SSE adds channel and updates unread badge in place',
      );
      const preserved = await cdp.eval<{
        open: boolean;
        sameDrawer: boolean;
        sameRow: boolean;
        focused: boolean;
        scrollTop: number;
      }>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        const r = document.querySelector('.swarm-channel-row[data-channel="imp::extra-12"]');
        const nav = document.querySelector('.swarm-channel-list');
        return {
          open: Boolean(d?.hasAttribute('open')),
          sameDrawer: d === window.__drwRef,
          sameRow: r === window.__rowRef,
          focused: document.activeElement === r,
          scrollTop: nav.scrollTop,
        };
      })()`);
      assert.equal(preserved.open, true, 'drawer stays open across live SSE');
      assert.equal(preserved.sameDrawer, true, 'drawer DOM identity preserved');
      assert.equal(preserved.sameRow, true, 'channel row DOM identity preserved');
      assert.equal(preserved.focused, true, 'focused row preserved across live SSE');
      assert.ok(Math.abs(preserved.scrollTop - manyMetrics.scrollTopSet) <= 1, `scrollTop preserved: ${preserved.scrollTop} vs ${manyMetrics.scrollTopSet}`);
      await maybeShot(cdp, 'mobile_375_drawer_many');

      // Safe-area inset padding applies on the leading-edge drawer.
      const safePad = await cdp.eval<{top: number; left: number; bottom: number}>(`(() => {
        const de = document.documentElement;
        de.style.setProperty('--imp-inset-top', '44px');
        de.style.setProperty('--imp-inset-left', '12px');
        de.style.setProperty('--imp-inset-bottom', '34px');
        const cs = getComputedStyle(document.querySelector('.swarm-channel-drawer'));
        const out = { top: parseFloat(cs.paddingTop), left: parseFloat(cs.paddingLeft), bottom: parseFloat(cs.paddingBottom) };
        de.style.removeProperty('--imp-inset-top');
        de.style.removeProperty('--imp-inset-left');
        de.style.removeProperty('--imp-inset-bottom');
        return out;
      })()`);
      assert.ok(safePad.top >= 44 && safePad.left >= 12 && safePad.bottom >= 34, `safe-area insets applied: ${JSON.stringify(safePad)}`);

      // 5. Mobile horizontal touch swipe-to-dismiss (body swipe) closes drawer without switching channel.
      await cdp.eval(`(() => {
        const r = document.querySelector('.swarm-channel-row[data-channel="imp::extra-02"]');
        const nav = document.querySelector('.swarm-channel-list');
        nav.scrollTop = 0;
        const rect = r.getBoundingClientRect();
        const y = rect.top + rect.height / 2;
        const send = (type, x) => r.dispatchEvent(new PointerEvent(type, {
          bubbles: true, cancelable: true, composed: true, pointerId: 7, pointerType: 'touch', isPrimary: true, button: 0, buttons: type === 'pointerup' ? 0 : 1, clientX: x, clientY: y,
        }));
        send('pointerdown', 200);
        send('pointermove', 170);
        send('pointermove', 110);
        send('pointermove', 60);
        send('pointerup', 60);
      })()`);
      await waitFor(
        cdp,
        `!document.querySelector(".swarm-channel-drawer[open]") && document.activeElement === document.querySelector(${JSON.stringify(trigSel)})`,
        'touch swipe left dismisses drawer and returns focus',
      );
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), '', 'swipe dismiss must not select the swiped row');

      // 6. Long active channel name in topbar breadcrumb + active q= filter on 375x812 truncates with 0 overflow; clearing q= collapses bar.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::extra-01', q: 'long filter query text' })`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === ${JSON.stringify(longLabel)}`, 'long channel active in breadcrumb');
      await waitFrames(cdp, 3);
      const longBar = await cdp.eval<{topOv: number; barOv: number; docOv: number; crumbEllipsis: boolean; overlap: boolean; trigW: number; trigH: number; pillW: number}>(`(() => {
        const top = document.querySelector('.imp-wb-topbar');
        const cur = document.querySelector('#pane-topbar [data-part="breadcrumb-current"]');
        const bar = document.querySelector('.swarm-feed-bar');
        const tr = document.querySelector(${JSON.stringify(trigSel)}).getBoundingClientRect();
        const cr = cur.getBoundingClientRect();
        const pr = document.querySelector('.swarm-filter-pill').getBoundingClientRect();
        const cs = getComputedStyle(cur);
        return {
          topOv: top.scrollWidth - top.clientWidth,
          barOv: bar.scrollWidth - bar.clientWidth,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          crumbEllipsis: cs.textOverflow === 'ellipsis' && cur.scrollWidth > cur.clientWidth,
          overlap: tr.right > cr.left + 0.5 || tr.bottom > pr.top + 0.5,
          trigW: tr.width,
          trigH: tr.height,
          pillW: pr.width,
        };
      })()`);
      assert.ok(longBar.topOv <= 0 && longBar.barOv <= 0 && longBar.docOv <= 0 && longBar.crumbEllipsis && !longBar.overlap && longBar.trigW >= 44 && longBar.trigH >= 44 && longBar.pillW >= 44, `long channel + filter on 375px: ${JSON.stringify(longBar)}`);
      await clickCenter(cdp, '.swarm-filter-pill');
      await waitFor(cdp, 'document.querySelector(".swarm-feed-bar")?.hidden === true && document.querySelector(".swarm-feed-bar")?.getBoundingClientRect().height === 0', 'clearing filter on non-main channel collapses feed bar to 0px');

      // 7. Leaving chat view closes drawer, releases scroll lock, and renders a plain non-button title on non-Chat views;
      //    switching back via desktop rail Chat switches to Chat first without popping the drawer, then top-left Chat opens it.
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'open before leaving chat');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'settings' })`);
      await waitFor(cdp, `!document.querySelector(".swarm-channel-drawer[open]") && document.querySelectorAll(".imp-drawer-scrim").length === 0 && !document.querySelector(${JSON.stringify(trigSel)})`, 'leaving chat closes drawer and clears root view action');
      assert.equal(await cdp.eval<string>('document.documentElement.style.overflow'), initialOverflow, 'scroll lock released on view switch');
      const mobileSettingsTitle = await cdp.eval<{tag: string; text: string; hasPopup: string | null}>(`(() => {
        const el = document.querySelector('#pane-topbar [data-part="breadcrumb-current"]');
        return { tag: el?.tagName || '', text: (el?.textContent || '').trim(), hasPopup: el?.getAttribute('aria-haspopup') ?? null };
      })()`);
      assert.deepEqual(mobileSettingsTitle, {tag: 'SPAN', text: 'Settings', hasPopup: null}, 'non-Chat mobile view title must not be a drawer button');

      await setViewport(cdp, 1440, 900, false);
      await clickCenter(cdp, '#imp-wb-btn-chat');
      await waitFor(cdp, `window.__t6346.wb.params.peek().view === "chat" && Boolean(document.querySelector(${JSON.stringify(trigSel)}))`, 'desktop rail Chat returns to Chat view');
      await waitFrames(cdp, 3);
      assert.equal(
        await cdp.eval<boolean>(`!document.querySelector(".swarm-channel-drawer[open]") && document.querySelector(${JSON.stringify(trigSel)})?.getAttribute("aria-expanded") === "false"`),
        true,
        'switching from another view to Chat must not unexpectedly pop the drawer',
      );
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'clicking top-left Chat once back in Chat opens drawer');

      await loadPage('/?view=chat');
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'open before collapse');
      await cdp.eval(`(async () => { window.__t6346.fwState.showInChat = false; await window.__t6346.projectFlywheelChannel(); })()`);
      await waitFor(cdp, `!document.querySelector(".swarm-channel-drawer") && !document.querySelector(".swarm-channel-trigger") && document.querySelector(${JSON.stringify(trigSel)})?.getAttribute("aria-expanded") === "false" && document.querySelectorAll(".imp-drawer-scrim").length === 0`, 'collapse while open detaches drawer & scrim while keeping Chat trigger for creating channels');
      assert.equal(await cdp.eval<string>('document.querySelector(\'#pane-topbar [data-part="breadcrumb-current"]\')?.textContent?.trim() || ""'), 'Chat', 'single-channel Chat collapses back to single Chat root crumb');
      assert.equal(await cdp.eval<string>('document.documentElement.style.overflow'), initialOverflow, 'scroll lock released on collapse while open');

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('keeps breadcrumb > to channel spacing identical with thread pane closed vs open (task-15)', async () => {
      assert.ok(cdp);
      errors.length = 0;

      interface CrumbMetrics {
        depth: string;
        navAriaLabel: string | null;
        channelTag: string;
        channelText: string;
        channelAriaCurrent: string | null;
        channelTitle: string;
        channelPadStart: number;
        channelTextLeft: number;
        channelBoxLeft: number;
        channelBoxRight: number;
        channelEllipsis: boolean;
        sepTextRight: number;
        sepBoxRight: number;
        sepToChannelText: number;
        sepBoxToChannelText: number;
        secondSepToLeafText: number | null;
        chatTextLeft: number;
        chatAriaHasPopup: string | null;
        chatAriaLabel: string | null;
        trigW: number;
        trigH: number;
        trigClipped: boolean;
        space1: number;
        space2: number;
        topbarH: number;
        topbarOverflow: number;
        docOverflow: number;
        rightOverlap: boolean;
        siblingOverlap: boolean;
        rightBtnMin: number | null;
      }

      const measureCrumbs = async (): Promise<CrumbMetrics> =>
        cdp!.eval<CrumbMetrics>(`(() => {
          const textRect = (el) => {
            const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
            const node = walker.nextNode();
            if (!node) return el.getBoundingClientRect();
            const r = document.createRange();
            r.selectNodeContents(node);
            return r.getBoundingClientRect();
          };
          const probe = document.createElement('div');
          probe.style.position = 'fixed';
          probe.style.visibility = 'hidden';
          probe.style.pointerEvents = 'none';
          probe.style.paddingLeft = 'var(--imp-space-1)';
          probe.style.paddingRight = 'var(--imp-space-2)';
          document.body.appendChild(probe);
          const pcs = getComputedStyle(probe);
          const space1 = parseFloat(pcs.paddingLeft);
          const space2 = parseFloat(pcs.paddingRight);
          probe.remove();

          const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
          const nav = bar.querySelector('[data-part="context-title"]');
          const items = [...nav.querySelectorAll('.imp-wb-breadcrumb-item')];
          const trig = items[0].querySelector('button[data-view-action="true"]');
          const trigLbl = trig.querySelector('.imp-wb-breadcrumb-label');
          const sep = items[0].querySelector('.imp-wb-breadcrumb-sep');
          const chEl = items[1].querySelector('button, .imp-wb-breadcrumb-current, .imp-wb-breadcrumb-text');
          const chCs = getComputedStyle(chEl);
          const chRect = chEl.getBoundingClientRect();
          const chText = textRect(chEl);
          const sepRect = sep.getBoundingClientRect();
          const sepText = textRect(sep);
          const trigRect = trig.getBoundingClientRect();
          const chatText = textRect(trigLbl);

          let secondSepToLeafText = null;
          if (items.length >= 3) {
            const sep2 = items[1].querySelector('.imp-wb-breadcrumb-sep');
            const leaf = items[2].querySelector('.imp-wb-breadcrumb-current');
            if (sep2 && leaf) {
              secondSepToLeafText = textRect(leaf).left - textRect(sep2).right;
            }
          }

          const right = bar.querySelector('.imp-wb-topbar-right');
          const rightVisible = right && !right.hidden && getComputedStyle(right).display !== 'none';
          const navRect = nav.getBoundingClientRect();
          const rightRect = rightVisible ? right.getBoundingClientRect() : null;
          const rightBtns = rightVisible
            ? [...right.querySelectorAll('button')].filter((b) => !b.hidden && getComputedStyle(b).display !== 'none')
            : [];
          const rightBtnMin = rightBtns.length > 0
            ? Math.min(...rightBtns.flatMap((b) => {
                const br = b.getBoundingClientRect();
                return [br.width, br.height];
              }))
            : null;

          return {
            depth: nav.dataset.depth || '',
            navAriaLabel: nav.getAttribute('aria-label'),
            channelTag: chEl.tagName,
            channelText: (chEl.textContent || '').trim(),
            channelAriaCurrent: chEl.getAttribute('aria-current'),
            channelTitle: chEl.getAttribute('title') || '',
            channelPadStart: parseFloat(chCs.paddingInlineStart),
            channelTextLeft: chText.left,
            channelBoxLeft: chRect.left,
            channelBoxRight: chRect.right,
            channelEllipsis: chCs.textOverflow === 'ellipsis' && chEl.scrollWidth > chEl.clientWidth,
            sepTextRight: sepText.right,
            sepBoxRight: sepRect.right,
            sepToChannelText: chText.left - sepText.right,
            sepBoxToChannelText: chText.left - sepRect.right,
            secondSepToLeafText,
            chatTextLeft: chatText.left,
            chatAriaHasPopup: trig.getAttribute('aria-haspopup'),
            chatAriaLabel: trig.getAttribute('aria-label'),
            trigW: trigRect.width,
            trigH: trigRect.height,
            trigClipped: trigLbl.scrollWidth > trigLbl.clientWidth + 0.5,
            space1,
            space2,
            topbarH: bar.getBoundingClientRect().height,
            topbarOverflow: bar.scrollWidth - bar.clientWidth,
            docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            rightOverlap: Boolean(rightRect && rightRect.width > 0 && navRect.right > rightRect.left + 0.5),
            siblingOverlap: trigRect.right > sepRect.left + 0.5 || sepRect.right > chRect.left + 0.5,
            rightBtnMin,
          };
        })()`);

      await setViewport(cdp, 443, 862, true);
      await loadPage('/');

      const viewports = [
        {name: '375x812', w: 375, h: 812, coarse: true},
        {name: '443x862', w: 443, h: 862, coarse: true},
        {name: '1440x900', w: 1440, h: 900, coarse: false},
      ] as const;
      const themes = [
        {theme: 'terminal', scheme: 'light'},
        {theme: 'terminal', scheme: 'dark'},
      ] as const;
      const channels = [
        {param: '', label: 'main', threadId: 'msg-main-1', slug: 'main'},
        {param: 'imp::flywheel', label: 'imp::flywheel', threadId: 'msg-fw-root', slug: 'flywheel'},
      ] as const;

      for (const vp of viewports) {
        await setViewport(cdp, vp.w, vp.h, vp.coarse);
        for (const th of themes) {
          await cdp.eval(`(() => {
            document.documentElement.dataset.theme = ${JSON.stringify(th.theme)};
            document.documentElement.dataset.scheme = ${JSON.stringify(th.scheme)};
          })()`);
          await waitFrames(cdp, 3);

          for (const ch of channels) {
            const tag = `${vp.name} ${th.theme}/${th.scheme} ${ch.label}`;
            await cdp.eval(
              `window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: ${JSON.stringify(ch.param)}, thread: '', q: '' })`,
            );
            await waitFor(
              cdp,
              `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '2' && document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === ${JSON.stringify(ch.label)}`,
              `${tag} closed breadcrumb ready`,
            );
            await waitFrames(cdp, 3);
            const closed = await measureCrumbs();
            if (ch.slug === 'main' || (vp.name === '443x862' && th.scheme === 'light')) {
              await maybeShot(cdp, `task15_${vp.name}_${th.theme}_${th.scheme}_${ch.slug}_closed`);
            }

            await cdp.eval(
              `window.__t6346.wb.dispatcher.dispatch('swarm.thread.open', { threadId: ${JSON.stringify(ch.threadId)} })`,
            );
            await waitFor(
              cdp,
              `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '3' && document.querySelector('#pane-topbar [data-part="breadcrumb-ancestor"]')?.textContent === ${JSON.stringify(ch.label)} && document.querySelector('#pane-thread .swarm-thread[data-open="true"]')`,
              `${tag} open thread breadcrumb ready`,
            );
            await waitFrames(cdp, 3);
            const open = await measureCrumbs();
            if (ch.slug === 'main' || (vp.name === '443x862' && th.scheme === 'light')) {
              await maybeShot(cdp, `task15_${vp.name}_${th.theme}_${th.scheme}_${ch.slug}_open`);
            }

            assert.equal(closed.navAriaLabel, 'Breadcrumb', tag);
            assert.equal(closed.channelTag, 'SPAN', tag);
            assert.equal(closed.channelAriaCurrent, 'page', tag);
            assert.equal(open.channelTag, 'BUTTON', tag);
            assert.equal(open.channelAriaCurrent, null, tag);
            assert.equal(open.channelTitle, `Back to ${ch.label}`, tag);
            assert.equal(closed.chatAriaHasPopup, 'dialog', tag);
            assert.ok((closed.chatAriaLabel ?? '').length > 0, `${tag}: Chat trigger preserves aria-label`);

            assert.equal(closed.channelPadStart, closed.space2, `${tag}: closed leaf padding-inline-start matches --imp-space-2`);
            assert.equal(open.channelPadStart, open.space2, `${tag}: open link padding-inline-start matches --imp-space-2`);
            assert.ok(
              Math.abs(closed.sepToChannelText - (closed.space1 + closed.space2)) <= 0.1,
              `${tag}: closed sep->channel gap ${closed.sepToChannelText}px != --imp-space-1 + --imp-space-2 (${closed.space1 + closed.space2}px)`,
            );
            assert.ok(
              Math.abs(closed.sepToChannelText - open.sepToChannelText) <= 0.1,
              `${tag}: sep->channel gap shifted (closed=${closed.sepToChannelText}px, open=${open.sepToChannelText}px)`,
            );
            assert.ok(
              Math.abs(closed.sepBoxToChannelText - open.sepBoxToChannelText) <= 0.1,
              `${tag}: sepBox->channel gap shifted (closed=${closed.sepBoxToChannelText}px, open=${open.sepBoxToChannelText}px)`,
            );
            assert.ok(
              Math.abs(closed.channelTextLeft - open.channelTextLeft) <= 0.1,
              `${tag}: channel text left shifted (closed=${closed.channelTextLeft}px, open=${open.channelTextLeft}px)`,
            );
            assert.ok(
              Math.abs(closed.chatTextLeft - open.chatTextLeft) <= 0.1,
              `${tag}: Chat text left shifted (closed=${closed.chatTextLeft}px, open=${open.chatTextLeft}px)`,
            );
            assert.ok(
              open.secondSepToLeafText !== null && Math.abs(open.secondSepToLeafText - open.sepToChannelText) <= 0.1,
              `${tag}: second sep->thread leaf gap (${open.secondSepToLeafText}px) must match sep->channel (${open.sepToChannelText}px)`,
            );

            for (const [state, m] of [['closed', closed], ['open', open]] as const) {
              assert.equal(m.trigClipped, false, `${tag} (${state}): Chat trigger must not clip`);
              assert.equal(m.siblingOverlap, false, `${tag} (${state}): breadcrumb siblings must not overlap`);
              assert.equal(m.rightOverlap, false, `${tag} (${state}): breadcrumb must not overlap topbar-right`);
              assert.ok(m.topbarOverflow <= 0, `${tag} (${state}): topbar overflow ${m.topbarOverflow}px`);
              assert.ok(m.docOverflow <= 0, `${tag} (${state}): doc overflow ${m.docOverflow}px`);
              assert.ok(m.topbarH <= 52.5, `${tag} (${state}): topbar height ${m.topbarH}px`);
              if (vp.coarse) {
                assert.ok(m.trigW >= 44 && m.trigH >= 44, `${tag} (${state}): Chat trigger ${m.trigW}x${m.trigH} < 44x44`);
                if (m.rightBtnMin !== null) {
                  assert.ok(m.rightBtnMin >= 44, `${tag} (${state}): topbar-right button ${m.rightBtnMin}px < 44px`);
                }
              }
            }

            // Close thread via real click (main) or keyboard Enter (imp::flywheel) and confirm 0px shift back.
            if (ch.slug === 'main') {
              await clickCenter(cdp, '#pane-topbar [data-part="breadcrumb-ancestor"]');
            } else {
              await cdp.eval(`document.querySelector('#pane-topbar [data-part="breadcrumb-ancestor"]').focus()`);
              await cdp.send('Input.dispatchKeyEvent', {type: 'rawKeyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13, text: '\r'});
              await cdp.send('Input.dispatchKeyEvent', {type: 'char', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13, text: '\r'});
              await cdp.send('Input.dispatchKeyEvent', {type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13});
            }
            await waitFor(
              cdp,
              `window.__t6346.wb.params.peek().thread === '' && document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '2' && document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === ${JSON.stringify(ch.label)}`,
              `${tag} re-closed via breadcrumb ancestor`,
            );
            await waitFrames(cdp, 2);
            const reclosed = await measureCrumbs();
            assert.ok(
              Math.abs(reclosed.channelTextLeft - open.channelTextLeft) <= 0.1,
              `${tag}: channel text shifted on close (open=${open.channelTextLeft}px, reclosed=${reclosed.channelTextLeft}px)`,
            );
          }
        }
      }

      // Long channel name on mobile 375x812 truncates with ellipsis, zero overflow, and 0px start-edge shift.
      const longLabel = 'imp::very-long-channel-name-for-breadcrumb-spacing-and-ellipsis-check';
      await cdp.eval(`(async () => {
        const { transport } = window.__t6346;
        await transport.commit({
          storeId: 'default',
          clientOpId: 'seed-task15-long',
          preconditions: [],
          ops: [
            {
              PutNode: {
                id: 'channel:imp::long',
                tags: ['channel', 'plugin_channel', 'plugin:long', 'channel:imp::long'],
                body: { name: 'imp::long', label: ${JSON.stringify(longLabel)}, plugin: 'long', source: 'plugin', visible: true, enabled: true, show_in_chat: true, order: 99 },
              },
            },
            {
              PutNode: {
                id: 'msg-long-1',
                tags: ['message', 'channel:imp::long'],
                body: { author: 'human:alex', text: 'Long channel root message', seq: 99, channel: 'imp::long', created_at: 1700000900000 },
              },
            },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(cdp, 'Boolean(document.querySelector(\'.swarm-channel-row[data-channel="imp::long"]\'))', 'long channel projected');
      await setViewport(cdp, 375, 812, true);
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::long', thread: '', q: '' })`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === ${JSON.stringify(longLabel)}`, 'long channel closed breadcrumb');
      await waitFrames(cdp, 3);
      const longClosed = await measureCrumbs();
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('swarm.thread.open', { threadId: 'msg-long-1' })`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-ancestor"]')?.textContent === ${JSON.stringify(longLabel)}`, 'long channel open breadcrumb');
      await waitFrames(cdp, 3);
      const longOpen = await measureCrumbs();
      assert.equal(longClosed.channelEllipsis, true, '375px long channel leaf truncates with ellipsis');
      assert.equal(longOpen.channelEllipsis, true, '375px long channel ancestor truncates with ellipsis');
      assert.ok(Math.abs(longClosed.channelTextLeft - longOpen.channelTextLeft) <= 0.1, '375px long channel stays anchored');
      assert.ok(longClosed.topbarOverflow <= 0 && longClosed.docOverflow <= 0 && !longClosed.rightOverlap, '375px long channel closed has 0 overflow/overlap');
      assert.ok(longOpen.topbarOverflow <= 0 && longOpen.docOverflow <= 0 && !longOpen.rightOverlap, '375px long channel open has 0 overflow/overlap');

      // Single-segment root view (depth=1) stays flush with Chat's root text edge (no extra start padding).
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'settings' })`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '1' && document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === 'Settings'`, 'depth=1 Settings breadcrumb');
      await waitFrames(cdp, 2);
      const depth1 = await cdp.eval<{padStart: number; textLeft: number}>(`(() => {
        const cur = document.querySelector('#pane-topbar [data-part="breadcrumb-current"]');
        const r = document.createRange();
        r.selectNodeContents(cur.firstChild);
        return { padStart: parseFloat(getComputedStyle(cur).paddingInlineStart), textLeft: r.getBoundingClientRect().left };
      })()`);
      assert.equal(depth1.padStart, 0, 'depth=1 root title keeps 0px padding-inline-start');
      assert.ok(Math.abs(depth1.textLeft - longClosed.chatTextLeft) <= 0.1, `depth=1 root aligns with Chat (${depth1.textLeft} vs ${longClosed.chatTextLeft})`);

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('aligns upper-right Chat unread and Agents live-count badges and tracks unread across view/scroll/SSE (task-29)', async () => {
      assert.ok(cdp);
      errors.length = 0;
      await setViewport(cdp, 1440, 900, false);
      await loadPage('/');

      // Mount swarm.agents_pet into the unified bottom-nav slot and seed 3 live agents + enough main messages to scroll.
      await cdp.eval(`(async () => {
        const { wb, reg, transport } = window.__t6346;
        wb.registerChromeSlot({
          id: 'swarm.agents_pet',
          plugin: 'swarm',
          region: 'bottom-nav',
          order: 20,
          icon: 'cat',
          ariaLabel: 'Agents',
          action: { kind: 'view', viewId: 'agents' },
          mountWidget(host, sig) {
            let mw = null;
            void reg.mount({ kind: 'swarm.agents_pet', paneId: 'chrome:swarm.agents_pet', root: host, signal: sig, params: { ...wb.params.peek() } })
              .then((m) => { if (sig.aborted) m.unmount(); else mw = m; });
            return () => { mw?.unmount(); mw = null; };
          },
        });
        const now = Date.now();
        const ops = [
          { PutNode: { id: 'agent:lead', tags: ['actor', 'agent'], body: { name: 'lead', role: 'lead', status: 'working', updated_at: now } } },
          { PutNode: { id: 'agent:w1', tags: ['actor', 'agent'], body: { name: 'w1', role: 'worker', status: 'idle', updated_at: now } } },
          { PutNode: { id: 'agent:w2', tags: ['actor', 'agent'], body: { name: 'w2', role: 'worker', status: 'blocked', reason: 'Waiting on review', updated_at: now } } },
        ];
        for (let i = 0; i < 24; i++) {
          ops.push({ PutNode: { id: 'msg-fill-' + i, tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'History line ' + i + ' keeping the chat feed scrollable.', seq: 20 + i, created_at: now - (30 - i) * 600_000, channel: 'main' } } });
        }
        await transport.commit({ storeId: 'default', clientOpId: 't29-seed', preconditions: [], ops }, new AbortController().signal);
      })()`);
      await waitFor(
        cdp,
        `document.querySelector('button[data-slot-id="swarm.agents_pet"] [data-part="count"]')?.textContent === '3' && document.querySelector('#imp-wb-btn-chat [data-part="count"]')?.hidden === true`,
        'agents badge shows 3 while pinned Chat badge stays hidden at 0',
      );
      await waitFrames(cdp, 3);

      // Pinned arrival on active Chat must not increment unread; capture badge DOM refs for preserveDom check.
      await cdp.eval(`(async () => {
        window.__t29ChatBadge = document.querySelector('#imp-wb-btn-chat [data-part="count"]');
        window.__t29PetBadge = document.querySelector('button[data-slot-id="swarm.agents_pet"] [data-part="count"]');
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't29-pinned', preconditions: [],
          ops: [{ PutNode: { id: 'msg-t29-pin', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Auto-followed while pinned', seq: 60, created_at: Date.now(), channel: 'main' } } }],
        }, new AbortController().signal);
      })()`);
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<boolean>(`document.querySelector('#imp-wb-btn-chat [data-part="count"]')?.hidden === true`), true, 'pinned arrival stays read');

      // Navigate away to Settings; commit 2 agent msgs + 1 own msg + 1 other-channel msg + 1 replay of msg-t29-u1.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'settings' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().view === 'settings'`, 'switched to settings');
      await cdp.eval(`(async () => {
        const now = Date.now();
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't29-away-1', preconditions: [],
          ops: [
            { PutNode: { id: 'msg-t29-u1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Unread one', seq: 61, created_at: now, channel: 'main' } } },
            { PutNode: { id: 'msg-t29-self', tags: ['message', 'channel:main'], body: { author: 'human:alex', text: 'My own post', seq: 62, created_at: now + 1, channel: 'main' } } },
            { PutNode: { id: 'msg-t29-fw', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:w1', text: 'Other channel', seq: 63, created_at: now + 2, channel: 'imp::flywheel' } } },
            { PutNode: { id: 'msg-t29-u2', tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Unread two', seq: 64, created_at: now + 3, channel: 'main' } } },
          ],
        }, new AbortController().signal);
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't29-away-dup', preconditions: [],
          ops: [{ PutNode: { id: 'msg-t29-u1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Unread one (replay)', seq: 61, created_at: now, channel: 'main' } } }],
        }, new AbortController().signal);
      })()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-btn-chat [data-part="count"]')?.textContent === '2'`, 'Chat badge increments to 2');
      await waitFrames(cdp, 2);

      const measureBadges = () => cdp!.eval<{
        chatText: string; chatAria: string; chatSame: boolean; chatCount: number;
        petText: string; petAria: string; petSame: boolean; petCount: number;
        dTop: number; dRight: number; dW: number; dH: number;
        chatTopRight: boolean; petTopRight: boolean;
        chatClipped: boolean; petClipped: boolean;
        chatBtn: { w: number; h: number }; petBtn: { w: number; h: number };
        overflowX: number;
      }>(`(() => {
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const cb = document.getElementById('imp-wb-btn-chat');
        const pb = document.querySelector('button[data-slot-id="swarm.agents_pet"]');
        const cw = cb.querySelector('.imp-wb-icon-wrap').getBoundingClientRect();
        const pw = pb.querySelector('.swarm-agents-pet-wrap').getBoundingClientRect();
        const cBadge = cb.querySelector('[data-part="count"]');
        const pBadge = pb.querySelector('[data-part="count"]');
        const cr = cBadge.getBoundingClientRect();
        const pr = pBadge.getBoundingClientRect();
        const nr = nav.getBoundingClientRect();
        const cbr = cb.getBoundingClientRect();
        const pbr = pb.getBoundingClientRect();
        const clipped = (r) => r.left < nr.left - 0.5 || r.right > nr.right + 0.5 || r.top < nr.top - 0.5 || r.bottom > nr.bottom + 0.5;
        return {
          chatText: cBadge.textContent || '', chatAria: cb.getAttribute('aria-label') || '',
          chatSame: cBadge === window.__t29ChatBadge, chatCount: cb.querySelectorAll('[data-part="count"]').length,
          petText: pBadge.textContent || '', petAria: pb.getAttribute('aria-label') || '',
          petSame: pBadge === window.__t29PetBadge, petCount: pb.querySelectorAll('[data-part="count"]').length,
          dTop: Math.abs((cr.top - cbr.top) - (pr.top - pbr.top)),
          dRight: Math.abs((cbr.right - cr.right) - (pbr.right - pr.right)),
          dW: Math.abs(cr.width - pr.width), dH: Math.abs(cr.height - pr.height),
          chatTopRight: cr.top < cw.top && cr.right > cw.right,
          petTopRight: pr.top < pw.top && pr.right > pw.right,
          chatClipped: clipped(cr), petClipped: clipped(pr),
          chatBtn: { w: cbr.width, h: cbr.height }, petBtn: { w: pbr.width, h: pbr.height },
          overflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);

      const desk = await measureBadges();
      assert.equal(desk.chatAria, 'Chat \u00b7 2 unread messages');
      assert.match(desk.petAria, /\(3 online\)/);
      assert.ok(desk.chatSame && desk.petSame && desk.chatCount === 1 && desk.petCount === 1, `preserveDom/single badge: ${JSON.stringify(desk)}`);
      assert.ok(desk.chatTopRight && desk.petTopRight && desk.dTop <= 0.5 && desk.dRight <= 0.5 && desk.dW <= 0.5 && desk.dH <= 0.5, `1440x900 matching upper-right placement: ${JSON.stringify(desk)}`);
      assert.ok(!desk.chatClipped && !desk.petClipped && desk.overflowX <= 0, `1440x900 no clipping/overflow: ${JSON.stringify(desk)}`);
      await maybeShot(cdp, 'task29_badges_1440x900');

      await setViewport(cdp, 443, 862, true);
      await waitFrames(cdp, 3);
      const mob = await measureBadges();
      assert.ok(mob.chatSame && mob.petSame && mob.chatTopRight && mob.petTopRight, `443x862 preserveDom/top-right: ${JSON.stringify(mob)}`);
      assert.ok(mob.dTop <= 0.5 && mob.dRight <= 0.5 && !mob.chatClipped && !mob.petClipped && mob.overflowX <= 0, `443x862 matching placement & no clip: ${JSON.stringify(mob)}`);
      assert.ok(mob.chatBtn.w >= 44 && mob.chatBtn.h >= 44 && mob.petBtn.w >= 44 && mob.petBtn.h >= 44, `443x862 >=44px touch targets: ${JSON.stringify(mob)}`);
      await maybeShot(cdp, 'task29_badges_443x862');

      // Return to Chat (pinned at bottom) -> clears promptly to 0.
      await setViewport(cdp, 1440, 900, false);
      await clickCenter(cdp, '#imp-wb-btn-chat');
      await waitFor(cdp, `document.querySelector('#imp-wb-btn-chat [data-part="count"]')?.hidden === true && document.getElementById('imp-wb-btn-chat')?.getAttribute('aria-label') === 'Chat'`, 'returning to pinned Chat clears badge');
      await waitFrames(cdp, 3);

      // Scroll up on Chat -> incoming message increments badge (and 99+ cap stays unclipped); jumping to bottom clears it.
      const scrolledUp = await cdp.eval<boolean>(`(() => {
        const f = document.querySelector('imp-feed.swarm-feed-stream');
        const sc = f?.scrollerElement;
        if (!sc || sc.scrollHeight <= sc.clientHeight + 100) return false;
        sc.scrollTop = 0;
        sc.dispatchEvent(new Event('scroll'));
        return true;
      })()`);
      assert.equal(scrolledUp, true, 'feed must be scrollable for scrolled-up unread check');
      await waitFor(cdp, `document.querySelector('imp-feed.swarm-feed-stream')?.pinned?.peek() === false`, 'feed unpinned after scroll up');
      await cdp.eval(`(async () => {
        const now = Date.now();
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't29-scroll-1', preconditions: [],
          ops: [{ PutNode: { id: 'msg-t29-s1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Arrived while scrolled up', seq: 70, created_at: now, channel: 'main' } } }],
        }, new AbortController().signal);
      })()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-btn-chat [data-part="count"]')?.textContent === '1'`, 'scrolled-up arrival shows badge 1');

      await cdp.eval(`(async () => {
        const now = Date.now();
        const ops = Array.from({ length: 100 }, (_, i) => ({
          PutNode: { id: 'msg-t29-cap-' + i, tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Burst ' + i, seq: 71 + i, created_at: now + i, channel: 'main' } },
        }));
        await window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't29-cap', preconditions: [], ops }, new AbortController().signal);
      })()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-btn-chat [data-part="count"]')?.textContent === '99+'`, 'badge caps at 99+');
      const capDesk = await measureBadges();
      assert.ok(!capDesk.chatClipped && capDesk.overflowX <= 0, `99+ badge unclipped in 1440x900 rail: ${JSON.stringify(capDesk)}`);
      await maybeShot(cdp, 'task29_badges_99plus_1440x900');

      await cdp.eval(`document.querySelector('imp-feed.swarm-feed-stream').jumpToLatest()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-btn-chat [data-part="count"]')?.hidden === true`, 'reaching bottom clears Chat badge');

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('supports lightweight user-channel CRUD (create, validate, rename, live SSE rename, delete) with URL sync & >=44px mobile targets (task-24)', async () => {
      assert.ok(cdp);
      errors.length = 0;
      const trigSel = '#pane-topbar button[data-view-action="true"]';
      const setField = async (sel: string, value: string): Promise<void> => {
        await cdp!.eval(`(() => {
          const host = document.querySelector(${JSON.stringify(sel)});
          const inp = host?.querySelector('input');
          if (!host || !inp) throw new Error('missing input ' + ${JSON.stringify(sel)});
          inp.focus();
          inp.value = ${JSON.stringify(value)};
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.dispatchEvent(new Event('change', { bubbles: true }));
        })()`);
      };
      const installChannelsFetch = async (): Promise<void> => {
        await cdp!.eval(`(() => {
          const origFetch = window.fetch.bind(window);
          let seq = 0;
          const recs = new Map();
          const jsonRes = (status, body) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
          const commit = (ops) => window.__t6346.transport.commit({ storeId: 'default', clientOpId: 'crud-' + (++seq), preconditions: [], ops }, new AbortController().signal);
          const countMsgs = async (id) => {
            const r = await window.__t6346.transport.read('default', { kind: 'nodes', tags: ['message'], limit: 200 }, new AbortController().signal);
            return (r.items ?? []).filter((n) => !n.deleted && n.tags.includes('channel:' + id)).length;
          };
          const moveMsgs = async (from, to) => {
            const r = await window.__t6346.transport.read('default', { kind: 'nodes', tags: ['message'], limit: 200 }, new AbortController().signal);
            const ops = [];
            for (const n of r.items ?? []) {
              if (n.deleted || !n.tags.includes('channel:' + from)) continue;
              const tags = [...n.tags.filter((t) => t !== 'channel:' + from), 'channel:' + to];
              ops.push({ PutNode: { id: n.id, tags, body: { ...n.body, channel: to } } });
            }
            return ops;
          };
          window.__crudCalls = [];
          window.fetch = async (input, init) => {
            const u = new URL(typeof input === 'string' ? input : input.url, window.location.origin);
            if (!u.pathname.startsWith('/api/channels')) return origFetch(input, init);
            const method = (init?.method || 'GET').toUpperCase();
            const body = typeof init?.body === 'string' ? JSON.parse(init.body) : {};
            window.__crudCalls.push({ method, path: u.pathname, body });
            const now = Date.now() + seq;
            if (u.pathname === '/api/channels' && method === 'POST') {
              const id = String(body.name || '').trim().toLowerCase();
              if (recs.has(id)) return jsonRes(409, { error: "channel '#" + id + "' already exists" });
              const rec = { id, label: id, description: body.description || '', source: 'user', editable: true, version: 1, created_at: now, updated_at: now, message_count: 0, task_count: 0, subscription_count: 0 };
              recs.set(id, rec);
              await commit([{ PutNode: { id: 'channel:' + id, tags: ['channel', 'user_channel', 'channel:' + id], body: { name: id, label: id, description: rec.description, source: 'user', created_at: now, updated_at: now } } }]);
              return jsonRes(201, { ok: true, channel: rec });
            }
            const id = decodeURIComponent(u.pathname.slice('/api/channels/'.length));
            if (method === 'GET') {
              const rec = recs.get(id);
              if (!rec) return jsonRes(404, { error: 'not found' });
              return jsonRes(200, { ok: true, channel: { ...rec, message_count: await countMsgs(id) } });
            }
            if (method === 'PATCH') {
              const cur = recs.get(id);
              if (!cur) return jsonRes(404, { error: 'not found' });
              const nextId = body.name ? String(body.name).trim().toLowerCase() : id;
              const desc = body.description !== undefined ? body.description : cur.description;
              const renamed = nextId !== id;
              const rec = { ...cur, id: nextId, label: nextId, description: desc, version: renamed ? 1 : cur.version + 1, updated_at: now, ...(renamed ? { renamed_from: id, renamed_at: now } : {}) };
              const ops = [{ PutNode: { id: 'channel:' + nextId, tags: ['channel', 'user_channel', 'channel:' + nextId], body: { name: nextId, label: nextId, description: desc, source: 'user', created_at: cur.created_at, updated_at: now, ...(renamed ? { renamed_from: id, renamed_at: now } : {}) } } }];
              let migrated = 0;
              if (renamed) {
                const mOps = await moveMsgs(id, nextId);
                migrated = mOps.length;
                ops.push(...mOps, { DeleteNode: { id: 'channel:' + id } });
                recs.delete(id);
              }
              recs.set(nextId, rec);
              await commit(ops);
              return jsonRes(200, { ok: true, channel: rec, previous_id: id, renamed, changed: true, migrated_messages: migrated, migrated_tasks: 0, migrated_subscriptions: 0 });
            }
            if (method === 'DELETE') {
              const cur = recs.get(id);
              if (!cur) return jsonRes(200, { ok: true, id, deleted: false, moved_messages: 0, moved_tasks: 0, removed_subscriptions: 0 });
              const mOps = await moveMsgs(id, 'main');
              recs.delete(id);
              await commit([...mOps, { DeleteNode: { id: 'channel:' + id } }]);
              return jsonRes(200, { ok: true, id, deleted: true, moved_messages: mOps.length, moved_tasks: 0, removed_subscriptions: 0 });
            }
            return jsonRes(405, { error: 'unsupported' });
          };
          window.__crudRecs = recs;
        })()`);
      };

      // 1. Single-channel mode keeps drawer unmounted until clicked, then allows creating the first user channel.
      await setViewport(cdp, 1440, 900, false);
      await loadPage('/?seed_show=0');
      await installChannelsFetch();
      assert.equal(await cdp.eval<boolean>('Boolean(document.querySelector(".swarm-channel-drawer"))'), false);
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open] [data-action=\\"new-channel\\"]"))', 'single-channel drawer opens with + button');
      assert.equal(await cdp.eval<number>('document.querySelectorAll(".swarm-channel-more").length'), 0, 'main has no edit/delete menu');

      // 2. Open Create dialog, check inline validation with zero HTTP writes, then create #design.
      await clickCenter(cdp, '.swarm-channel-drawer [data-action="new-channel"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-dialog[data-part=\\"channel-form-dialog\\"][open]"))', 'create dialog open');
      await clickCenter(cdp, '[data-action="submit-channel-form"]');
      await waitFor(cdp, 'Boolean(document.querySelector("[data-part=\\"channel-name-field\\"]")?.error)', 'empty name rejected inline');
      await setField('[data-field="channel-name"]', '#MAIN');
      await clickCenter(cdp, '[data-action="submit-channel-form"]');
      await waitFor(cdp, 'String(document.querySelector("[data-part=\\"channel-name-field\\"]")?.error || "").includes("main")', 'main rejected inline');
      assert.equal(await cdp.eval<number>('window.__crudCalls.length'), 0, 'invalid submits send zero requests');
      await setField('[data-field="channel-name"]', ' #Design ');
      await setField('[data-field="channel-description"]', 'UI critiques');
      await maybeShot(cdp, 'task24_desktop_create_dialog');
      await clickCenter(cdp, '[data-action="submit-channel-form"]');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().channel === "design" && new URLSearchParams(location.search).get("channel") === "design" && !document.querySelector("imp-dialog[data-part=\\"channel-form-dialog\\"][open]") && !document.querySelector(".swarm-channel-drawer[open]") && document.querySelector(".swarm-feed imp-state-card")?.title === "No messages in design"',
        'created empty channel selected with ?channel=design URL sync',
      );
      assert.equal(
        await cdp.eval<string>('document.querySelector(".swarm-feed imp-state-card")?.description || ""'),
        'UI critiques',
      );

      // 3. Re-enable plugin channel so main + design + imp::flywheel coexist; seed a message in #design.
      await cdp.eval(`(async () => {
        window.__t6346.fwState.showInChat = true;
        await window.__t6346.projectFlywheelChannel();
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 'seed-design-msg', preconditions: [],
          ops: [{ PutNode: { id: 'msg-design-1', tags: ['message', 'channel:design'], body: { author: 'human:alex', body: 'Hello design', channel: 'design', created_at: Date.now() } } }],
        }, new AbortController().signal);
      })()`);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-feed article.swarm-entry[data-message-id=\\"msg-design-1\\"]"))', 'design message visible');

      // 4. Open drawer -> verify only user channel has options menu -> duplicate check -> rename design -> ux.
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'document.querySelectorAll(".swarm-channel-drawer[open] .swarm-channel-row").length === 3', '3 channels listed');
      assert.deepEqual(
        await cdp.eval<string[]>('[...document.querySelectorAll(".swarm-channel-more")].map((b) => b.dataset.channelMenu)'),
        ['design'],
        'only user channel exposes edit/delete menu',
      );
      assert.equal(await cdp.eval<number>('document.documentElement.scrollWidth - document.documentElement.clientWidth'), 0);
      await maybeShot(cdp, 'task24_desktop_drawer');
      await clickCenter(cdp, '[data-channel-menu="design"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]"))', 'row menu open');
      await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="edit"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-dialog[data-part=\\"channel-form-dialog\\"][open]"))', 'edit dialog open');
      await setField('[data-field="channel-name"]', 'ux');
      await setField('[data-field="channel-description"]', 'UX reviews');
      await clickCenter(cdp, '[data-action="submit-channel-form"]');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().channel === "ux" && new URLSearchParams(location.search).get("channel") === "ux" && Boolean(document.querySelector(".swarm-channel-row[data-channel=\\"ux\\"]")) && !document.querySelector(".swarm-channel-row[data-channel=\\"design\\"]") && Boolean(document.querySelector(".swarm-feed article.swarm-entry[data-message-id=\\"msg-design-1\\"]"))',
        'renamed channel migrates active URL and preserves message',
      );

      // 4b. Duplicate check on create + remote live SSE rename (ux -> ux-live) keeps active ?channel= synced.
      await clickCenter(cdp, '.swarm-channel-drawer [data-action="new-channel"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-dialog[data-part=\\"channel-form-dialog\\"][open]"))', 'dup dialog open');
      const callsBeforeDup = await cdp.eval<number>('window.__crudCalls.length');
      await setField('[data-field="channel-name"]', 'channel:UX');
      await clickCenter(cdp, '[data-action="submit-channel-form"]');
      await waitFor(cdp, 'String(document.querySelector("[data-part=\\"channel-name-field\\"]")?.error || "").includes("already exists")', 'duplicate rejected inline');
      assert.equal(await cdp.eval<number>('window.__crudCalls.length'), callsBeforeDup, 'duplicate submit sends zero requests');
      await clickCenter(cdp, '[data-action="cancel-channel-form"]');
      await waitFor(cdp, '!document.querySelector("imp-dialog[data-part=\\"channel-form-dialog\\"][open]")', 'dup dialog closed');
      await cdp.eval(`(async () => {
        const now = Date.now() + 5000;
        const cur = window.__crudRecs.get('ux');
        const next = { ...cur, id: 'ux-live', label: 'ux-live', version: 1, updated_at: now, renamed_from: 'ux', renamed_at: now };
        window.__crudRecs.delete('ux');
        window.__crudRecs.set('ux-live', next);
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 'sse-rename-ux', preconditions: [],
          ops: [
            { PutNode: { id: 'channel:ux-live', tags: ['channel', 'user_channel', 'channel:ux-live'], body: { name: 'ux-live', label: 'ux-live', description: cur.description, source: 'user', created_at: cur.created_at, updated_at: now, renamed_from: 'ux', renamed_at: now } } },
            { PutNode: { id: 'msg-design-1', tags: ['message', 'channel:ux-live'], body: { author: 'human:alex', body: 'Hello design', channel: 'ux-live', created_at: now } } },
            { DeleteNode: { id: 'channel:ux' } },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().channel === "ux-live" && new URLSearchParams(location.search).get("channel") === "ux-live" && Boolean(document.querySelector(".swarm-channel-row[data-channel=\\"ux-live\\"]"))',
        'remote SSE rename follows active ?channel=ux-live without reload',
      );

      // 5. Mobile 375x812: verify >=44px touch targets & 0px overflow on drawer, menu, and delete confirmation dialog.
      await setViewport(cdp, 375, 812, true);
      await waitFrames(cdp, 3);
      const mobDrawer = await cdp.eval<{overflow: number; drawerOverflow: number; sizes: Array<{k: string; w: number; h: number}>}>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        const pick = [
          ['add', d.querySelector('[data-action="new-channel"]')],
          ['more', d.querySelector('[data-channel-menu="ux-live"]')],
          ['row', d.querySelector('.swarm-channel-row[data-channel="ux-live"]')],
        ];
        return {
          overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          drawerOverflow: d.scrollWidth - d.clientWidth,
          sizes: pick.map(([k, el]) => { const r = el.getBoundingClientRect(); return { k, w: r.width, h: r.height }; }),
        };
      })()`);
      assert.equal(mobDrawer.overflow, 0, 'mobile 0px doc overflow');
      assert.equal(mobDrawer.drawerOverflow, 0, 'mobile 0px drawer overflow');
      for (const s of mobDrawer.sizes) {
        assert.ok(s.w >= 44 && s.h >= 44, `mobile ${s.k} target ${s.w}x${s.h} < 44px`);
      }
      await maybeShot(cdp, 'task24_mobile_drawer');

      await clickCenter(cdp, '[data-channel-menu="ux-live"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]"))', 'mobile row menu open');
      const menuMinH = await cdp.eval<number>('Math.min(...[...document.querySelectorAll("imp-menu[data-part=\\"channel-row-menu\\"] [role=\\"menuitem\\"]")].map((e) => e.getBoundingClientRect().height))');
      assert.ok(menuMinH >= 44, `mobile menuitem height ${menuMinH} < 44px`);
      await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="delete"]');
      await waitFor(
        cdp,
        'Boolean(document.querySelector("imp-dialog[data-part=\\"channel-delete-dialog\\"][open]")) && (document.querySelector("[data-part=\\"delete-impact\\"]")?.textContent || "").includes("1 message will move to #main")',
        'delete dialog shows message impact',
      );
      const delBtnsOk = await cdp.eval<boolean>('[...document.querySelectorAll("imp-dialog[data-part=\\"channel-delete-dialog\\"] imp-button")].every((b) => { const r = b.getBoundingClientRect(); return r.width >= 44 && r.height >= 44; })');
      assert.equal(delBtnsOk, true, 'mobile delete dialog buttons >= 44px');
      await maybeShot(cdp, 'task24_mobile_delete_dialog');

      // 6. Confirm delete -> active view & ?channel= reset cleanly to main, moved message remains visible.
      await clickCenter(cdp, '[data-action="confirm-delete-channel"]');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().channel === "" && !new URLSearchParams(location.search).has("channel") && !document.querySelector("imp-dialog[data-part=\\"channel-delete-dialog\\"][open]") && !document.querySelector(".swarm-channel-drawer[open]") && Boolean(document.querySelector(".swarm-feed article.swarm-entry[data-message-id=\\"msg-design-1\\"]"))',
        'deleting active channel resets to main and preserves moved message',
      );

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });
  },
);
