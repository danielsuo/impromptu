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
  const swCss = ['feed.css', 'thread.css', 'activity_preview.css', 'provenance.css', 'reactions.css', 'agents_pet.css', 'agents.css']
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
  <link rel="stylesheet" href="${uiBase}/theme/themes/terminal-one-dark.css">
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

    const seedUnread = initSearch.get('seed_unread') === '1' || window.sessionStorage.getItem('t6346_seed_unread') === '1';
    if (seedUnread) {
      addMsg('msg-read-ment', 'agent:lead', 'Earlier read ping @alex', 420_000, { channel: 'main', tags: ['channel:main'] });
      const readSeq = seq;
      const addSeedReply = (id, author, text, offsetMs, parentId) => {
        seq += 1;
        ops.push({
          PutNode: {
            id,
            tags: ['message', 'channel:main'],
            body: { author, text, seq, created_at: baseTs + offsetMs, channel: 'main', thread_id: parentId, reply_to: parentId },
          },
        });
        ops.push({ PutEdge: { src: id, kind: 'replies_to', dst: 'node:' + parentId } });
      };
      addSeedReply('msg-u-rep-m', 'agent:lead', 'Ping @alex on main thread', 480_000, 'msg-main-1');
      addSeedReply('msg-u-rep-plain', 'agent:worker1', 'Plain follow-up without ping', 540_000, 'msg-read-ment');
      addMsg('msg-u-root-m', 'agent:lead', 'Direct @alex review needed', 600_000, { channel: 'main', tags: ['channel:main'] });
      addMsg('msg-u-root-plain', 'agent:worker1', 'Routine status with \`@alex\`', 660_000, { channel: 'main', tags: ['channel:main'] });
      addMsg('msg-u-fw-m', 'agent:lead', 'Ops ping @alex', 720_000, { channel: 'imp::flywheel', tags: ['channel:imp::flywheel'] });
      const readSeed = { v: 1, sid: 'default', b: readSeq, bf: true, t: {} };
      memState.local('persisted', 'widget:swarm.feed:swarm.channel.read', null).value = readSeed;
      memState.local('persisted', 'widget:swarm.feed:swarm.thread.read', null).value = readSeed;
    }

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
          id: 'plugins.flywheel',
          category: 'plugins',
          title: 'Flywheel',
          description: 'Autonomous task lifecycle plugin.',
          order: 50,
          plugin: 'flywheel',
          enabledField: {
            path: 'plugins.flywheel.enabled',
            key: 'enabled',
            title: 'Enabled',
            description: 'Enable the flywheel plugin.',
            owner: { kind: 'group', id: 'flywheel', groupKind: 'capability', scope: 'agent' },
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
              path: 'plugins.flywheel.show_in_chat',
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
      initialPages: [
        {
          id: 'chat',
          plugin: 'swarm',
          title: 'Chat',
          icon: 'message-circle',
          nav: 'primary',
          navOrder: 20,
          defaultPriority: 10,
          layout: 'split',
          widget: 'swarm.feed',
          detailWidget: 'swarm.thread',
          detailTitle: 'Thread',
          detailParam: 'thread',
          params: ['channel', 'thread', 'focus', 'q', 'filter'],
          scopeParam: 'channel',
          filterParams: ['q', 'filter'],
          unwindParams: ['thread'],
          slash: 'chat',
          search: { enabled: true, label: 'Chat', placeholder: 'Search Chat\u2026', detailLabel: 'Thread', detailPlaceholder: 'Search Thread\u2026', icon: 'message-circle' },
        },
        {
          id: 'agents',
          plugin: 'swarm',
          title: 'Agents',
          icon: 'cat',
          nav: 'primary',
          navOrder: 40,
          defaultPriority: 40,
          navWidget: 'swarm.agents_pet',
          widget: 'swarm.agents',
          params: ['agent', 'human', 'focus', 'status', 'q'],
          filterParams: ['status', 'q'],
          unwindParams: ['agent', 'human', 'focus'],
          slash: 'agents',
        },
      ],
      url: createBrowserUrlDriver(window),
      draftPersistence: { loadSync: () => ({}), save: () => {} },
      backend: {
        settings: {
          async getSettings() { return makeSnapshot(); },
          async getRawSettings() {
            return {
              file: makeSnapshot().file,
              toml: '[plugins.flywheel]\\nenabled = ' + fwState.enabled + '\\nshow_in_chat = ' + fwState.showInChat + '\\n',
            };
          },
          async patchSettings(_baseHash, patchOps) {
            const changedPaths = [];
            for (const op of patchOps) {
              patchLog.push(op);
              if (op.path === 'plugins.flywheel.show_in_chat') {
                fwState.showInChat = op.op === 'unset' ? true : Boolean(op.value);
                changedPaths.push(op.path);
              } else if (op.path === 'plugins.flywheel.enabled') {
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
    swarm.registerWorkbenchPlugin(wb);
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
        'document.querySelector("#pane-chat-detail .swarm-thread[data-open=\\"true\\"]") && (document.querySelector("#pane-chat-detail")?.textContent || "").includes("Approved (1/1)")',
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
        '(document.querySelector("#pane-chat-detail")?.textContent || "").includes("Follow-up inside flywheel thread")',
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
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "settings", section: "plugins.flywheel" })',
      );
      await waitFor(
        cdp,
        'Boolean(document.querySelector(\'[data-setting-input="plugins.flywheel.show_in_chat"]\'))',
        'plugins.flywheel.show_in_chat switch rendered in Settings > Plugins > plugins.flywheel',
      );
      await waitFrames(cdp, 4);
      await maybeShot(cdp, 'desktop_1440_settings_flywheel');

      // Toggle `show_in_chat` OFF via the real <imp-switch>.
      await clickCenter(cdp, '[data-setting-input="plugins.flywheel.show_in_chat"]');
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
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "settings", section: "plugins.flywheel" })',
      );
      await waitFor(
        cdp,
        '(() => { const el = document.querySelector(\'[data-setting-input="plugins.flywheel.show_in_chat"]\'); if (!el || el.hasAttribute("disabled")) return false; const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && !el.checked; })()',
        'plugins.flywheel.show_in_chat switch re-shown and unchecked',
      );
      await waitFrames(cdp, 4);
      await clickCenter(cdp, '[data-setting-input="plugins.flywheel.show_in_chat"]');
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
        'document.querySelectorAll(\'.swarm-channel-list .swarm-channel-row\').length === 2 && document.querySelector("#pane-chat-detail .swarm-thread[data-open=\\"true\\"]")',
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

      // Also verify `plugins.flywheel.enabled` switch in Settings > Plugins > plugins.flywheel.
      await cdp.eval(
        'window.__t6346.wb.dispatcher.dispatch("workbench.navigate", { view: "settings", section: "plugins.flywheel" })',
      );
      await waitFor(
        cdp,
        '(() => { const el = document.querySelector(\'[data-setting-input="plugins.flywheel.enabled"]\'); if (!el || el.hasAttribute("disabled")) return false; const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && el.checked; })()',
        'plugins.flywheel.enabled switch visible and checked',
      );
      await waitFrames(cdp, 4);
      await clickCenter(cdp, '[data-setting-input="plugins.flywheel.enabled"]');
      await waitFor(
        cdp,
        'window.__t6346.fwState.enabled === false',
        'plugins.flywheel.enabled patched to false',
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
          'Boolean(document.querySelector("#pane-chat-detail .swarm-thread[data-open=\\"true\\"]"))',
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

    it('keeps active feed filter consolidated in page-scoped search with zero reply-count overlap, truncation, Escape clear & SSE focus preservation', async () => {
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

      const searchBtnSel = '#pane-topbar [data-action="toggle-chat-filter"]';
      const activeEditSel = '[data-part="active-filters"]:not([hidden]) [data-action="edit-active-filter"][data-scope-id="chat"]';
      const pressEscape = async (): Promise<void> => {
        await cdp!.send('Input.dispatchKeyEvent', {type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27});
        await cdp!.send('Input.dispatchKeyEvent', {type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27});
      };
      const openPageSearch = async (): Promise<void> => {
        const hasPill = await cdp!.eval<boolean>(`Boolean(document.querySelector(${JSON.stringify(activeEditSel)}))`);
        if (hasPill) {
          await clickCenter(cdp!, activeEditSel);
        } else {
          await cdp!.eval(`window.__t6346.wb.omnibox.element.openBrowse('?', '')`);
        }
        await waitFor(
          cdp!,
          '(() => { const p = document.querySelector("#workbench-omnibox[data-page-search] [data-part=\\"popup\\"]"); return Boolean(p && p.dataset.state === "open" && p.getAnimations().length === 0); })()',
          'omnibox ? page search open',
        );
      };
      const measureFilterLayout = async () =>
        cdp!.eval<{
          barHidden: boolean;
          barH: number;
          pillInBar: boolean;
          pillVisible: boolean;
          pillText: string;
          indicatorLit: boolean;
          searchExpanded: string | null;
          navRect: {left: number; top: number; right: number; bottom: number; width: number; height: number} | null;
          searchRect: {left: number; top: number; right: number; bottom: number; width: number; height: number} | null;
          docOverflow: number;
          navOverflow: number;
          overlapsFeedStream: boolean;
          overlapsNav: boolean;
          overlapsReplyPill: boolean;
          replyText: string;
          indicatorWidth: number;
          channelElCount: number;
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
          const pill = document.querySelector('.swarm-feed-filter');
          const nav = document.querySelector('#pane-topbar button[data-view-action="true"]');
          const searchBtn = document.querySelector(${JSON.stringify(searchBtnSel)});
          const activeEdit = document.querySelector(${JSON.stringify(activeEditSel)});
          const stream = document.querySelector('.swarm-feed-stream');
          const reply = document.querySelector('.swarm-feed article[data-message-id="msg-main-1"] .swarm-entry-actions');
          const ind = nav ? nav.querySelector('.imp-wb-breadcrumb-label') : null;
          const pr = rect(pill);
          const br = rect(bar);
          const nr = rect(nav);
          const sbr = rect(activeEdit);
          const sr = rect(stream);
          const rr = rect(reply);
          const de = document.documentElement;
          return {
            barHidden: Boolean(bar?.hidden),
            barH: br?.height ?? 0,
            pillInBar: Boolean(bar && pill && bar.contains(pill)),
            pillVisible: Boolean(pill && (!pill.hidden || pill.open || (pr && (pr.width > 0 || pr.height > 0)))),
            pillText: pill ? (pill.value ?? '') : '',
            indicatorLit: !searchBtn && Boolean(activeEdit && sbr && sbr.width > 0 && sbr.height > 0),
            searchExpanded: activeEdit?.getAttribute('aria-expanded') ?? null,
            navRect: nr,
            searchRect: sbr,
            docOverflow: de.scrollWidth - de.clientWidth,
            navOverflow: nav ? nav.scrollWidth - nav.clientWidth : 0,
            overlapsFeedStream: overlaps(sbr, sr) || overlaps(br, sr),
            overlapsNav: overlaps(sbr, nr),
            overlapsReplyPill: overlaps(sbr, rr) || overlaps(br, rr),
            replyText: reply?.textContent?.trim() ?? '',
            indicatorWidth: ind ? ind.getBoundingClientRect().width : 0,
            channelElCount: (feedWrap ? feedWrap.querySelectorAll('[class*="channel"], [data-channel]').length : 0) + document.querySelectorAll('.swarm-channel-drawer').length,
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
        '(() => { const sc = document.querySelector(".swarm-feed-stream")?.scrollerElement; if (sc && sc.scrollTop > 0) { sc.scrollTop = 0; sc.dispatchEvent(new Event("scroll")); } return Boolean(document.querySelector(\'.swarm-feed article[data-message-id="msg-main-1"] .swarm-reply-bar\')?.textContent?.includes("11 replies")) && Boolean(document.querySelector("#pane-chat-detail .swarm-thread[data-open=\\"true\\"]")); })()',
        '11 replies + open thread in 1680x1822 split view',
      );
      await cdp.eval(`(() => {
        const sc = document.querySelector('.swarm-feed-stream')?.scrollerElement;
        if (sc) { sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll')); }
      })()`);
      await waitFrames(cdp, 5);

      const m1680 = await measureFilterLayout();
      assert.equal(m1680.barHidden && m1680.barH === 0 && !m1680.pillVisible, true, 'legacy docked filter bar stays hidden in shell on ?q=%40alex');
      assert.equal(m1680.pillInBar, true, 'backing filter box stays mounted inside .swarm-feed-bar');
      assert.equal(m1680.pillText, '@alex');
      assert.equal(m1680.indicatorLit, true, 'topbar search indicator lit for ?q=%40alex');
      assert.equal(m1680.searchExpanded, 'false');
      assert.equal(m1680.overlapsReplyPill, false, `search chrome must not overlap 11 replies: ${JSON.stringify(m1680)}`);
      assert.equal(m1680.overlapsFeedStream, false, 'search chrome must sit strictly above feed stream');
      assert.equal(m1680.overlapsNav, false, 'search button must not overlap channel trigger');
      assert.ok(m1680.indicatorWidth > 0, 'active channel trigger label must measure non-zero width');
      assert.ok(m1680.docOverflow <= 0 && m1680.navOverflow <= 0, `1680 overflow: ${JSON.stringify(m1680)}`);
      await maybeShot(cdp, 'filter_1680x1822_terminal_light');

      // Also verify page-search overlay query chip and terminal dark theme token updates cleanly.
      await openPageSearch();
      const readChipColors = () => cdp!.eval<{bg: string; fg: string; border: string; text: string}>(`(() => {
        const chip = document.querySelector('#workbench-omnibox[data-page-search] [data-part="page-filter-query"]');
        const lbl = chip?.querySelector('.imp-wb-page-search-query-label');
        const cs = getComputedStyle(chip);
        const pcs = getComputedStyle(chip, '::before');
        const strip = getComputedStyle(document.querySelector('#workbench-omnibox[data-page-search] [data-part="page-filters"]'));
        return { bg: pcs.backgroundColor, fg: cs.color, border: strip.borderBlockEndColor, text: lbl?.textContent ?? '' };
      })()`);
      const cLight = await readChipColors();
      assert.equal(cLight.text, '@alex');
      await cdp.eval(`document.documentElement.dataset.scheme = 'dark'`);
      await waitFrames(cdp, 3);
      const cDark = await readChipColors();
      assert.notEqual(cDark.bg, cLight.bg, 'terminal dark must update query chip background token');
      assert.notEqual(cDark.fg, cLight.fg, 'terminal dark must update query chip foreground token');
      assert.notEqual(cDark.border, cLight.border, 'terminal dark must update filter strip border token');
      await maybeShot(cdp, 'filter_1680x1822_terminal_dark');
      await pressEscape();
      await waitFor(cdp, '!document.querySelector("#workbench-omnibox[data-page-search]")', 'close page search after theme check');
      await cdp.eval(`document.documentElement.dataset.scheme = 'light'`);

      // 2. Check 1440x900 split view (top + scrolled), 768x1024 tablet, and 375x812 mobile (short + long query).
      await setViewport(cdp, 1440, 900, false);
      await cdp.eval(`(() => {
        const sc = document.querySelector('.swarm-feed-stream')?.scrollerElement;
        if (sc) { sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll')); }
      })()`);
      await waitFrames(cdp, 4);
      const m1440Top = await measureFilterLayout();
      assert.equal(m1440Top.barHidden && !m1440Top.overlapsFeedStream && !m1440Top.overlapsReplyPill, true, '1440x900 top: no docked bar or overlap');
      assert.ok(m1440Top.docOverflow <= 0);
      await cdp.eval(`(() => {
        const sc = document.querySelector('.swarm-feed-stream')?.scrollerElement;
        if (sc) { sc.scrollTop = 180; sc.dispatchEvent(new Event('scroll')); }
      })()`);
      await waitFrames(cdp, 4);
      const m1440Scrolled = await measureFilterLayout();
      assert.equal(m1440Scrolled.barHidden && !m1440Scrolled.overlapsFeedStream, true, '1440x900 scrolled: no stream overlap');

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
        `document.querySelectorAll('.swarm-channel-list .swarm-channel-row').length === 3 && document.querySelector('.swarm-feed-filter')?.value === ${JSON.stringify(longQ)}`,
        '3 channels + long filter query',
      );
      for (const vp of [
        {w: 768, h: 1024, coarse: true, name: 'tablet_768x1024'},
        {w: 375, h: 812, coarse: true, name: 'mobile_375x812'},
      ] as const) {
        await setViewport(cdp, vp.w, vp.h, vp.coarse);
        const m = await measureFilterLayout();
        assert.equal(m.barHidden && !m.pillVisible && m.indicatorLit, true, `${vp.name} docked bar hidden & indicator lit`);
        assert.equal(m.overlapsNav, false, `${vp.name} search button does not overlap trigger`);
        assert.ok(m.navRect!.width >= 44 && m.navRect!.height >= 44 && m.indicatorWidth > 16, `${vp.name} top-left Chat trigger keeps >=44x44 readable size (${m.navRect!.width}x${m.navRect!.height})`);
        assert.ok(m.searchRect!.height >= 44 && m.searchRect!.width >= 44, `${vp.name} search touch target >= 44x44`);
        assert.ok(m.docOverflow <= 0 && m.navOverflow <= 0, `${vp.name} overflow: doc=${m.docOverflow} nav=${m.navOverflow}`);
        await openPageSearch();
        const qg = await cdp.eval<{w: number; h: number; fitsPop: boolean; ellipsis: boolean; iconInside: boolean; popOv: number; docOv: number}>(`(() => {
          const pop = document.querySelector('#workbench-omnibox[data-page-search] [data-part="popup"]');
          const chip = document.querySelector('#workbench-omnibox[data-page-search] [data-part="page-filter-query"]');
          const lbl = chip.querySelector('.imp-wb-page-search-query-label');
          const ic = chip.querySelector('imp-icon');
          const pr = pop.getBoundingClientRect();
          const cr = chip.getBoundingClientRect();
          const ir = ic.getBoundingClientRect();
          return {
            w: cr.width, h: cr.height,
            fitsPop: cr.right <= pr.right + 0.5,
            ellipsis: getComputedStyle(lbl).textOverflow === 'ellipsis' && lbl.scrollWidth > lbl.clientWidth,
            iconInside: ir.width > 0 && ir.right <= cr.right + 0.5 && ir.left >= cr.left - 0.5,
            popOv: pop.scrollWidth - pop.clientWidth,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          };
        })()`);
        assert.ok(qg.w >= 44 && qg.h >= 44 && qg.fitsPop && qg.ellipsis && qg.iconInside && qg.popOv <= 0 && qg.docOv <= 0, `${vp.name} long query chip: ${JSON.stringify(qg)}`);
        await maybeShot(cdp, `filter_${vp.name}_long`);
        await pressEscape();
        await waitFor(cdp, '!document.querySelector("#workbench-omnibox[data-page-search]")', `${vp.name} close page search`);
      }

      // 4. Focus preservation across live Store/SSE updates + click clear + @mention/about: + Escape clear.
      await setViewport(cdp, 1440, 900, false);
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-main-1', q: '@alex' })`);
      await waitFor(cdp, 'document.querySelector(".swarm-feed-filter")?.value === "@alex" && Boolean(document.querySelector("#pane-chat-detail .swarm-thread[data-open=\\"true\\"]"))', 'restore @alex + thread');
      await openPageSearch();
      await cdp.eval(`(() => {
        window.__pillRef = document.querySelector('.swarm-feed-filter');
        window.__omniRef = document.querySelector('#workbench-omnibox[data-page-search]');
        window.__omniRef.inputElement.focus();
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
      const focusKept = await cdp.eval<{sameBox: boolean; sameOmni: boolean; focused: boolean}>(`(() => {
        const o = document.querySelector('#workbench-omnibox[data-page-search]');
        return {
          sameBox: document.querySelector('.swarm-feed-filter') === window.__pillRef,
          sameOmni: o === window.__omniRef,
          focused: document.activeElement === o?.inputElement,
        };
      })()`);
      assert.deepEqual(focusKept, {sameBox: true, sameOmni: true, focused: true}, 'page-search DOM node and focus preserved across live Store update');

      // Clearing via page-search query chip clears q without opening docked bar; Escape closes overlay WITHOUT closing thread.
      await clickCenter(cdp, '#workbench-omnibox [data-action="clear-page-query"]');
      await waitFor(
        cdp,
        'window.__t6346.wb.params.peek().q === "" && document.querySelector(".swarm-feed-filter")?.hidden === true && Boolean(document.querySelector("#workbench-omnibox[data-page-search]"))',
        'query chip clears filter while keeping overlay open and docked bar hidden',
      );
      assert.equal(await cdp.eval<string | null>('new URLSearchParams(window.location.search).get("q")'), null, 'q removed from URL');
      await pressEscape();
      await waitFor(
        cdp,
        '!document.querySelector("#workbench-omnibox[data-page-search]") && document.querySelector(".swarm-feed-bar")?.hidden === true && document.querySelector(".swarm-feed-bar")?.getBoundingClientRect().height === 0',
        'Escape closes overlay and keeps feed bar collapsed at 0px',
      );
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().thread'), 'msg-main-1', 'Escape on page search preserves open thread');

      // Click @mention chip -> navigates to human profile & Back returns to Chat; about: chip sets q + URL; omnibox Clear clears.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
      await waitFrames(cdp, 3);
      await cdp.eval(`(() => {
        const f = document.querySelector('.swarm-feed-stream');
        f?.scrollToItem?.('msg-main-chip', { align: 'center' });
      })()`);
      await waitFor(cdp, 'Boolean(document.querySelector(\'.swarm-feed article[data-message-id="msg-main-chip"] .swarm-mention-chip\'))', 'mention chip mounted');
      await clickCenter(cdp, '.swarm-feed article[data-message-id="msg-main-chip"] .swarm-mention-chip');
      await waitFor(cdp, '(() => { const sp = new URLSearchParams(window.location.search); return sp.get("view") === "agents" && sp.get("human") === "alex"; })()', '@mention click navigates to human profile');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.nav.back')`);
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("view") === null && new URLSearchParams(window.location.search).get("human") === null', 'Back returns from profile to Chat');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', q: '@alex' })`);
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === "@alex"', 'filter query syncs URL q');
      await openPageSearch();
      await clickCenter(cdp, '#workbench-omnibox [data-action="clear-page-filters"]');
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === null && document.querySelector(".swarm-feed-filter")?.value === "" && !document.querySelector("#workbench-omnibox[data-page-search]") && document.querySelector(".swarm-feed-filter")?.hidden === true', 'clicking omnibox Clear clears URL q and dismisses overlay with docked box hidden');

      await cdp.eval(`document.querySelector('.swarm-feed-stream')?.scrollToItem?.('msg-main-chip', { align: 'center' })`);
      await waitFor(cdp, 'Boolean(document.querySelector(\'.swarm-feed article[data-message-id="msg-main-chip"] .swarm-link-chip\'))', 'about chip mounted');
      await clickCenter(cdp, '.swarm-feed article[data-message-id="msg-main-chip"] .swarm-link-chip');
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === "about:note-77"', 'about: click syncs URL q');
      // Escape with no open thread clears active filter.
      await pressEscape();
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === null', 'Escape clears active filter when no thread is open');

      // Editing/updating the filter via /find in the omnibox updates backing filter state & URL q without opening docked bar.
      await sendViaOmnibox(cdp, '/find @alex');
      await waitFor(
        cdp,
        'new URLSearchParams(window.location.search).get("q") === "@alex" && document.querySelector(".swarm-feed-filter")?.value === "@alex" && document.querySelector(".swarm-feed-filter")?.hidden === true',
        '/find updates filter state and URL q while keeping docked bar hidden',
      );
      await sendViaOmnibox(cdp, '/find');
      await waitFor(
        cdp,
        'new URLSearchParams(window.location.search).get("q") === null && document.querySelector(".swarm-feed-filter")?.hidden === true',
        'empty /find clears filter state and URL q',
      );

      // 5. Single-channel mode: active filter keeps bar collapsed with 0 channel elements and clears via page search.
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
      assert.equal(mSingle.barHidden && mSingle.pillInBar && mSingle.indicatorLit, true, 'single-channel keeps bar collapsed and lights search indicator');
      assert.equal(mSingle.channelElCount, 0, 'single-channel renders 0 channel DOM elements');
      assert.equal(mSingle.overlapsFeedStream, false, 'single-channel search chrome never overlaps feed stream');
      assert.equal(mSingle.overlapsReplyPill, false, 'single-channel search chrome never overlaps 11 replies');
      await openPageSearch();
      await clickCenter(cdp, '#workbench-omnibox [data-action="clear-page-query"]');
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === null', 'single-channel clear removes q');
      await pressEscape();
      await waitFor(cdp, '!document.querySelector("#workbench-omnibox[data-page-search]") && document.querySelector(".swarm-feed-bar")?.hidden === true', 'single-channel bar stays collapsed after clear');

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
        'Boolean(document.querySelector("#pane-chat-detail .swarm-thread[data-open=\\"true\\"]")) && document.querySelector(".swarm-feed-filter")?.value === "Morning"',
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
        const t = document.querySelector('#pane-chat-detail');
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

      // 6. Long active channel name in topbar breadcrumb + active q= filter on 375x812 truncates with 0 overflow; docked bar stays hidden.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::extra-01', q: 'long filter query text' })`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === ${JSON.stringify(longLabel)}`, 'long channel active in breadcrumb');
      await waitFrames(cdp, 3);
      const longBar = await cdp.eval<{topOv: number; docOv: number; barHidden: boolean; indicatorLit: boolean; crumbEllipsis: boolean; overlap: boolean; trigW: number; trigH: number; searchW: number; searchH: number}>(`(() => {
        const top = document.querySelector('.imp-wb-topbar');
        const cur = document.querySelector('#pane-topbar [data-part="breadcrumb-current"]');
        const bar = document.querySelector('.swarm-feed-bar');
        const searchBtn = document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]');
        const activeEdit = document.querySelector('[data-part="active-filters"]:not([hidden]) [data-action="edit-active-filter"][data-scope-id="chat"]');
        const rightBtn = document.querySelector('#pane-topbar button[data-action="reload-ui"], #imp-wb-feedback-btn');
        const tr = document.querySelector(${JSON.stringify(trigSel)}).getBoundingClientRect();
        const cr = cur.getBoundingClientRect();
        const sr = activeEdit.getBoundingClientRect();
        const rr = rightBtn?.getBoundingClientRect();
        const cs = getComputedStyle(cur);
        return {
          topOv: top.scrollWidth - top.clientWidth,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          barHidden: Boolean(bar?.hidden) && bar.getBoundingClientRect().height === 0,
          indicatorLit: !searchBtn && sr.width > 0 && sr.height > 0,
          crumbEllipsis: cs.textOverflow === 'ellipsis' && cur.scrollWidth > cur.clientWidth,
          overlap: tr.right > cr.left + 0.5 || Boolean(rr && cr.right > rr.left + 0.5),
          trigW: tr.width,
          trigH: tr.height,
          searchW: sr.width,
          searchH: sr.height,
        };
      })()`);
      assert.ok(longBar.topOv <= 0 && longBar.docOv <= 0 && longBar.barHidden && longBar.indicatorLit && longBar.crumbEllipsis && !longBar.overlap && longBar.trigW >= 44 && longBar.trigH >= 44 && longBar.searchW >= 44 && longBar.searchH >= 44, `long channel + filter on 375px: ${JSON.stringify(longBar)}`);
      await clickCenter(cdp, '[data-action="edit-active-filter"][data-scope-id="chat"]');
      await waitFor(cdp, '(() => { const p = document.querySelector("#workbench-omnibox[data-page-search] [data-part=\\"popup\\"]"); return Boolean(p && p.dataset.state === "open" && p.getAnimations().length === 0 && p.querySelector("[data-action=\\"clear-page-query\\"]")); })()', 'page search query chip ready');
      await clickCenter(cdp, '#workbench-omnibox [data-action="clear-page-query"]');
      await waitFor(cdp, 'new URLSearchParams(window.location.search).get("q") === null', 'clearing filter on non-main channel removes q');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(cdp, '!document.querySelector("#workbench-omnibox[data-page-search]") && document.querySelector(".swarm-feed-bar")?.hidden === true && document.querySelector(".swarm-feed-bar")?.getBoundingClientRect().height === 0', 'closing search on non-main channel keeps feed bar at 0px');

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
      await clickCenter(cdp, '#imp-wb-nav-chat');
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
              `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '3' && document.querySelector('#pane-topbar [data-part="breadcrumb-ancestor"]')?.textContent === ${JSON.stringify(ch.label)} && document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]')`,
              `${tag} open thread breadcrumb ready`,
            );
            await waitFrames(cdp, 3);
            const open = await measureCrumbs();
            if (ch.slug === 'main' || (vp.name === '443x862' && th.scheme === 'light')) {
              await maybeShot(cdp, `task15_${vp.name}_${th.theme}_${th.scheme}_${ch.slug}_open`);
            }

            assert.equal(closed.navAriaLabel, 'Breadcrumb', tag);
            assert.equal(closed.channelTag, 'BUTTON', tag);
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
        `document.querySelector('button[data-slot-id="swarm.agents_pet"] [data-part="count"]')?.textContent === '3' && document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true`,
        'agents badge shows 3 while pinned Chat badge stays hidden at 0',
      );
      await waitFrames(cdp, 3);

      // Pinned arrival on active Chat must not increment unread; capture badge DOM refs for preserveDom check.
      await cdp.eval(`(async () => {
        window.__t29ChatBadge = document.querySelector('#imp-wb-nav-chat [data-part="count"]');
        window.__t29PetBadge = document.querySelector('button[data-slot-id="swarm.agents_pet"] [data-part="count"]');
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't29-pinned', preconditions: [],
          ops: [{ PutNode: { id: 'msg-t29-pin', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Auto-followed while pinned', seq: 60, created_at: Date.now(), channel: 'main' } } }],
        }, new AbortController().signal);
      })()`);
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<boolean>(`document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true`), true, 'pinned arrival stays read');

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
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '3'`, 'Chat badge increments to 3 across main + visible other channel');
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
        const cb = document.getElementById('imp-wb-nav-chat');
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
      assert.equal(desk.chatAria, 'Chat \u00b7 3 unread messages');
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

      // Return to Chat (main) -> preserves unread badge (3 = 2 main + 1 imp::flywheel) and renders New divider until scrolled past (task-154).
      const scrollPastNew = () => cdp!.eval(`(() => {
        const f = document.querySelector('imp-feed.swarm-feed-stream');
        const sc = f?.scrollerElement;
        if (!sc) return;
        if (sc.scrollHeight - sc.clientHeight - sc.scrollTop > 24) f.jumpToLatest();
        else sc.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, bubbles: true }));
      })()`);
      await setViewport(cdp, 1440, 900, false);
      await clickCenter(cdp, '#imp-wb-nav-chat');
      await waitFor(cdp, `Boolean(document.querySelector('imp-feed.swarm-feed-stream .imp-feed-unread'))`, 'returning to main renders New divider');
      await waitFrames(cdp, 3);
      assert.equal(await cdp.eval<string>(`document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent || ''`), '3', 'returning to main keeps aggregate unread badge until scrolling past New bar');
      assert.equal(await cdp.eval<string>(`document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]')?.textContent || ''`), '2', 'main topbar badge shows 2 unread roots before scrolling');
      assert.equal(await cdp.eval<string>(`document.querySelector('.swarm-channel-row[data-channel="main"]')?.dataset.unread || ''`), '2', 'main drawer row shows 2 unread roots before scrolling');
      assert.equal(await cdp.eval<boolean>(`document.querySelector('.swarm-feed-bar')?.hidden === true`), true, 'closed filter bar stays collapsed on unread entry');
      await maybeShot(cdp, 'task154_new_bar_1440x900');
      await setViewport(cdp, 443, 862, true);
      await waitFrames(cdp, 3);
      assert.equal(await cdp.eval<string>(`document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]')?.textContent || ''`), '2', 'viewport resize keeps unread roots intact');
      assert.ok(await cdp.eval<number>(`document.documentElement.scrollWidth - document.documentElement.clientWidth`) <= 0, '443x862 New bar has 0 horizontal overflow');
      await maybeShot(cdp, 'task154_new_bar_443x862');
      await setViewport(cdp, 1440, 900, false);
      await waitFrames(cdp, 3);
      await scrollPastNew();
      await waitFor(
        cdp,
        `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '1' && document.getElementById('imp-wb-nav-chat')?.getAttribute('aria-label') === 'Chat \u00b7 1 unread message' && document.querySelector('#pane-topbar button[data-view-action="true"]')?.dataset.indicatorCount === '1' && !document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]:not([hidden])')`,
        'scrolling past New bar on main decrements Chat badge to 1 for unread imp::flywheel message',
      );
      // Visit imp::flywheel -> preserves its 1 unread + New divider on entry; scrolling/overscrolling clears to 0; return to main.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::flywheel', thread: '' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().channel === 'imp::flywheel' && Boolean(document.querySelector('imp-feed.swarm-feed-stream .imp-feed-unread'))`, 'visiting imp::flywheel renders New divider');
      await waitFrames(cdp, 3);
      assert.equal(await cdp.eval<string>(`document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent || ''`), '1', 'visiting imp::flywheel preserves unread until scroll interaction');
      assert.equal(await cdp.eval<string>(`document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]')?.textContent || ''`), '1', 'imp::flywheel topbar badge shows 1 unread before scroll');
      await scrollPastNew();
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true && document.getElementById('imp-wb-nav-chat')?.getAttribute('aria-label') === 'Chat'`, 'scrolling past New bar on imp::flywheel clears Chat badge');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', thread: '' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().channel === '' && document.querySelector('#pane-topbar button[data-view-action="true"]')?.dataset.indicatorCount === '0'`, 'back on main with 0 unread');
      await waitFrames(cdp, 3);

      // Unread thread reply on main while pinned at bottom increments badge once; opening thread clears it and suppresses pinned replies.
      await cdp.eval(`(async () => {
        const now = Date.now();
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't68-thread-r1', preconditions: [],
          ops: [
            { PutNode: { id: 'msg-t68-r1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Thread reply 1', reply_to: 'msg-t29-pin', seq: 65, created_at: now, channel: 'main' } } },
            { PutNode: { id: 'msg-t68-r-self', tags: ['message', 'channel:main'], body: { author: 'human:owner', text: 'Own reply', reply_to: 'msg-t29-pin', seq: 66, created_at: now + 1, channel: 'main' } } },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(
        cdp,
        `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '1' && document.querySelector('#pane-topbar button[data-view-action="true"]')?.dataset.indicatorCount === '0'`,
        'unread thread reply on active main shows badge 1 without flagging other-channel dot',
      );
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-t29-pin' })`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true`, 'opening thread at bottom clears Chat badge');
      await cdp.eval(`(async () => {
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't68-thread-r2', preconditions: [],
          ops: [{ PutNode: { id: 'msg-t68-r2', tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Live pinned reply', reply_to: 'msg-t29-pin', seq: 67, created_at: Date.now(), channel: 'main' } } }],
        }, new AbortController().signal);
      })()`);
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<boolean>(`document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true`), true, 'reply while thread is open & pinned stays read');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().thread === ''`, 'closed thread');
      await waitFrames(cdp, 3);

      // task-98: Unread thread replies on active `main` roll up into topbar channel badge, active drawer row, and Chat nav badge;
      // own replies are excluded, scrolling the main feed never zeroes them, and opening/reading each thread decrements accurately.
      await cdp.eval(`(async () => {
        const now = Date.now();
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't98-replies-1', preconditions: [],
          ops: [
            { PutNode: { id: 'msg-t98-r1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Thread A reply 1', reply_to: 'msg-t29-pin', seq: 68, created_at: now, channel: 'main' } } },
            { PutNode: { id: 'msg-t98-r-self', tags: ['message', 'channel:main'], body: { author: 'human:alex', text: 'Own reply', reply_to: 'msg-t29-pin', seq: 69, created_at: now + 1, channel: 'main' } } },
            { PutNode: { id: 'msg-t98-r2', tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Thread B reply 1', reply_to: 'msg-t29-u2', seq: 70, created_at: now + 2, channel: 'main' } } },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(
        cdp,
        `document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]')?.textContent === '2' && document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '2' && document.querySelector('.swarm-channel-row[data-channel="main"]')?.dataset.unread === '2' && document.querySelector('#pane-topbar button[data-view-action="true"]')?.dataset.indicatorCount === '0'`,
        'active main rolls up 2 unread thread replies across topbar, drawer row, and Chat nav badge',
      );
      await cdp.eval(`window.__t98CrumbBadge = document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]');`);
      await cdp.eval(`window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't98-replies-2', preconditions: [], ops: [{ PutNode: { id: 'msg-t98-r3', tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Thread B reply 2', reply_to: 'msg-t29-u2', seq: 71, created_at: Date.now(), channel: 'main' } } }] }, new AbortController().signal)`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]')?.textContent === '3'`, 'live SSE reply bumps topbar badge to 3');
      assert.equal(await cdp.eval<boolean>(`document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]') === window.__t98CrumbBadge`), true, 'topbar badge preserves DOM identity');
      await setViewport(cdp, 443, 862, true);
      await waitFrames(cdp, 2);
      const t98Mob = await cdp.eval<{ topOv: number; docOv: number; clipped: boolean; fvn: string }>(`(() => {
        const top = document.querySelector('.imp-wb-topbar');
        const b = document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]');
        const nav = document.querySelector('#pane-topbar [data-part="context-title"]').getBoundingClientRect();
        const br = b.getBoundingClientRect();
        return { topOv: top.scrollWidth - top.clientWidth, docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth, clipped: br.right > nav.right + 0.5 || br.width === 0, fvn: getComputedStyle(b).fontVariantNumeric };
      })()`);
      assert.ok(t98Mob.topOv <= 0 && t98Mob.docOv <= 0 && !t98Mob.clipped && t98Mob.fvn.includes('tabular-nums'), `443x862 topbar badge layout: ${JSON.stringify(t98Mob)}`);
      await maybeShot(cdp, 'task98_rollup_443x862');
      await setViewport(cdp, 1440, 900, false);
      await waitFrames(cdp, 2);
      await maybeShot(cdp, 'task98_rollup_1440x900');
      // Open & read Thread B (2 unread) -> decrements 3 -> 1; live reply while pinned stays read; closing keeps topbar badge at 1.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-t29-u2' })`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '1' && document.querySelector('.swarm-channel-row[data-channel="main"]')?.dataset.unread === '1'`, 'reading Thread B decrements rollup 3 -> 1');
      await cdp.eval(`window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't98-pinned-r', preconditions: [], ops: [{ PutNode: { id: 'msg-t98-r4', tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Pinned reply', reply_to: 'msg-t29-u2', seq: 72, created_at: Date.now(), channel: 'main' } } }] }, new AbortController().signal)`);
      await waitFrames(cdp, 3);
      assert.equal(await cdp.eval<string>(`document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent || ''`), '1', 'reply in pinned open thread stays read');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]')?.textContent === '1'`, 'closing Thread B preserves topbar badge 1 for Thread A');
      // Open & read Thread A (1 unread) -> clears to 0 and hides badges.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-t29-pin' })`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true && document.querySelector('.swarm-channel-row[data-channel="main"] [data-slot="trailing"]')?.hidden === true`, 'reading Thread A clears rollup to 0');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().thread === '' && !document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]:not([hidden])')`, 'topbar badge hidden at 0');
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
          ops: [{ PutNode: { id: 'msg-t29-s1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Arrived while scrolled up', seq: 73, created_at: now, channel: 'main' } } }],
        }, new AbortController().signal);
      })()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '1'`, 'scrolled-up arrival shows badge 1');

      await cdp.eval(`(async () => {
        const now = Date.now();
        const ops = Array.from({ length: 100 }, (_, i) => ({
          PutNode: { id: 'msg-t29-cap-' + i, tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Burst ' + i, seq: 74 + i, created_at: now + i, channel: 'main' } },
        }));
        await window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't29-cap', preconditions: [], ops }, new AbortController().signal);
      })()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '99+'`, 'badge caps at 99+');
      const capDesk = await measureBadges();
      assert.ok(!capDesk.chatClipped && capDesk.overflowX <= 0, `99+ badge unclipped in 1440x900 rail: ${JSON.stringify(capDesk)}`);
      await maybeShot(cdp, 'task29_badges_99plus_1440x900');

      await cdp.eval(`document.querySelector('imp-feed.swarm-feed-stream').jumpToLatest()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true`, 'reaching bottom clears Chat badge');

      // task-197: distinct @mention vs unread/new cues, rollup, WCAG AA, 0px clip (375/443/1440), and mark-read clear.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'settings' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().view === 'settings'`, 'away before mention arrivals');
      await cdp.eval(`(async () => {
        const now = Date.now();
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't197-mentions', preconditions: [],
          ops: [
            { PutNode: { id: 'msg-t197-r1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Ping @alex please review', reply_to: 'msg-t29-cap-99', seq: 200, created_at: now, channel: 'main' } } },
            { PutNode: { id: 'msg-t197-r2', tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Routine follow-up', reply_to: 'msg-t29-cap-99', seq: 201, created_at: now + 1, channel: 'main' } } },
            { PutNode: { id: 'msg-t197-r3', tags: ['message', 'channel:main'], body: { author: 'agent:w2', text: 'Unread only reply', reply_to: 'msg-t29-cap-98', seq: 202, created_at: now + 2, channel: 'main' } } },
            { PutNode: { id: 'msg-t197-m1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'Hey @alex, @w1 shipped the build.', seq: 203, created_at: now + 3, channel: 'main' } } },
            { PutNode: { id: 'msg-t197-u1', tags: ['message', 'channel:main'], body: { author: 'agent:w1', text: 'Routine note with \`@alex\` and a@alex', seq: 204, created_at: now + 4, channel: 'main' } } },
            { PutNode: { id: 'msg-t197-fw1', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:lead', text: 'Ops ping @alex', seq: 205, created_at: now + 5, channel: 'imp::flywheel' } } },
            { PutNode: { id: 'msg-t197-fw2', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:w2', text: 'Ops status', seq: 206, created_at: now + 6, channel: 'imp::flywheel' } } },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '@3'`, 'nav badge rolls up 3 direct mentions');
      await clickCenter(cdp, '#imp-wb-nav-chat');
      await waitFor(cdp, `Boolean(document.querySelector('[data-message-id="msg-t197-m1"] .swarm-mention-chip[data-mention-self="true"]'))`, 'self-mention chip rendered');
      await waitFrames(cdp, 3);
      const checkT197 = () => cdp!.eval<{
        navText: string; navKind: string; navTone: string; navVar: string; navAria: string; navSame: boolean; navClip: boolean;
        dotText: string; dotKind: string; dotClip: boolean; crumbM: string; crumbU: string; crumbClip: boolean;
        replyM: string; replyU: string; replyOnlyU: string; replyClip: boolean;
        m1Unread: boolean; u1Self: boolean; otherChipSelf: boolean; docOv: number; topOv: number;
      }>(`(() => {
        const nav = document.querySelector('[data-widget="workbench.nav"]').getBoundingClientRect();
        const cb = document.getElementById('imp-wb-nav-chat');
        const nb = cb.querySelector('[data-part="count"]');
        const nr = nb.getBoundingClientRect();
        const trig = document.querySelector('#pane-topbar button[data-view-action="true"]');
        const dot = trig.querySelector('[data-part="breadcrumb-indicator"]');
        const dr = dot.getBoundingClientRect(), tr = trig.getBoundingClientRect();
        const titleR = document.querySelector('#pane-topbar [data-part="context-title"]').getBoundingClientRect();
        const cm = document.querySelector('#pane-topbar [data-part="breadcrumb-mention-badge"]:not([hidden])');
        const cu = document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]:not([hidden])');
        const top = document.querySelector('.imp-wb-topbar');
        const bar99 = document.querySelector('[data-message-id="msg-t29-cap-99"] .swarm-reply-bar');
        const art99 = bar99?.closest('article.swarm-entry');
        const b99r = bar99?.getBoundingClientRect(), a99r = art99?.getBoundingClientRect();
        const m1 = document.querySelector('[data-message-id="msg-t197-m1"]');
        const u1 = document.querySelector('[data-message-id="msg-t197-u1"]');
        return {
          navText: nb.textContent || '', navKind: nb.dataset.kind || '', navTone: nb.dataset.tone || '', navVar: nb.dataset.variant || '',
          navAria: cb.getAttribute('aria-label') || '', navSame: nb === window.__t29ChatBadge,
          navClip: nr.left < nav.left - 0.5 || nr.right > nav.right + 0.5 || nr.top < nav.top - 0.5 || nr.bottom > nav.bottom + 0.5,
          dotText: dot.textContent || '', dotKind: dot.getAttribute('data-kind') || '',
          dotClip: dr.right > tr.right + 0.5 || dr.left < tr.left - 0.5 || dr.top < tr.top - 0.5,
          crumbM: cm?.textContent || '', crumbU: cu?.textContent || '',
          crumbClip: !cm || !cu || cu.getBoundingClientRect().right > titleR.right + 0.5,
          replyM: bar99?.querySelector('.swarm-reply-mention:not([hidden])')?.textContent || '',
          replyU: bar99?.querySelector('.swarm-reply-unread:not([hidden])')?.textContent || '',
          replyOnlyU: document.querySelector('[data-message-id="msg-t29-cap-98"] .swarm-reply-unread:not([hidden])')?.textContent || '',
          replyClip: Boolean(b99r && a99r && (b99r.right > a99r.right + 1 || bar99.scrollWidth > bar99.clientWidth + 1)),
          m1Unread: m1?.dataset.unreadMention === 'true', u1Self: u1?.dataset.mentionsSelf === 'true',
          otherChipSelf: Boolean(m1?.querySelector('.swarm-mention-chip[data-mention="w1"][data-mention-self]')),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          topOv: top.scrollWidth - top.clientWidth,
        };
      })()`);
      const t197d = await checkT197();
      assert.deepEqual(
        [t197d.navText, t197d.navKind, t197d.navTone, t197d.navVar, t197d.dotText, t197d.dotKind, t197d.crumbM, t197d.crumbU, t197d.replyM, t197d.replyU, t197d.replyOnlyU],
        ['@3', 'mention', 'warn', 'solid', '@', 'mention', '@2', '3', '@1', '1 new', '1 new'],
      );
      assert.equal(t197d.navAria, 'Chat \u00b7 3 unread mentions, 4 other unread messages');
      assert.ok(t197d.navSame && t197d.m1Unread && !t197d.u1Self && !t197d.otherChipSelf, `t197 state: ${JSON.stringify(t197d)}`);
      assert.ok(!t197d.navClip && !t197d.dotClip && !t197d.crumbClip && !t197d.replyClip && t197d.docOv <= 0 && t197d.topOv <= 0, `t197 1440 clip: ${JSON.stringify(t197d)}`);
      // Verify WCAG AA contrast across dark, light, and high-contrast, then restore default theme.
      const t197Contrast = await cdp.eval<Array<{ mode: string; min: number; distinct: boolean }>>(`(() => {
        const html = document.documentElement;
        const prev = [html.dataset.theme, html.dataset.scheme, html.dataset.contrast];
        const ctx = Object.assign(document.createElement('canvas'), { width: 1, height: 1 }).getContext('2d');
        const lum = (c) => {
          ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
          const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
          const f = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
          return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
        };
        const cr = (el) => { const s = getComputedStyle(el); const a = lum(s.color), b = lum(s.backgroundColor); return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05); };
        const pillOf = (sel) => { const el = document.querySelector(sel); return el?.querySelector('imp-badge') ?? el; };
        const els = [
          document.querySelector('#imp-wb-nav-chat [data-part="count"]'),
          document.querySelector('#pane-topbar [data-part="breadcrumb-indicator"]'),
          pillOf('#pane-topbar [data-part="breadcrumb-mention-badge"]'),
          pillOf('#pane-topbar [data-part="breadcrumb-badge"]'),
          document.querySelector('[data-message-id="msg-t197-m1"] .swarm-mention-chip[data-mention-self="true"]'),
          document.querySelector('[data-message-id="msg-t197-m1"] .swarm-mention-chip[data-mention="w1"]'),
        ];
        const out = [];
        for (const [th, sc, ct] of [['terminal-one-dark', 'dark', 'normal'], ['warm-paper', 'light', 'normal'], ['terminal-one-dark', 'dark', 'more'], ['warm-paper', 'light', 'more']]) {
          html.dataset.theme = th; html.dataset.scheme = sc; html.dataset.contrast = ct;
          const bg = (i) => getComputedStyle(els[i]).backgroundColor;
          out.push({ mode: th + '/' + sc + '/' + ct, min: Math.min(...els.map(cr)), distinct: bg(2) !== bg(3) && bg(4) !== bg(3) && bg(5) !== bg(3) });
        }
        const restore = (k, v) => { if (v === undefined) delete html.dataset[k]; else html.dataset[k] = v; };
        restore('theme', prev[0]); restore('scheme', prev[1]); restore('contrast', prev[2]);
        return out;
      })()`);
      for (const c of t197Contrast) assert.ok(c.min >= 4.5 && c.distinct, `t197 contrast/distinct: ${JSON.stringify(c)}`);
      await maybeShot(cdp, 'task197_mentions_1440x900');
      for (const [w, h] of [[443, 862], [375, 812]] as const) {
        await setViewport(cdp, w, h, true);
        await waitFrames(cdp, 3);
        const m = await checkT197();
        assert.ok(!m.navClip && !m.dotClip && !m.crumbClip && !m.replyClip && m.docOv <= 0 && m.topOv <= 0, `t197 ${w}x${h} clip: ${JSON.stringify(m)}`);
        if (w === 443) await maybeShot(cdp, 'task197_mentions_443x862');
      }
      await setViewport(cdp, 443, 862, true);
      await cdp.eval(`document.documentElement.dataset.theme = 'terminal-one-dark'; document.documentElement.dataset.scheme = 'dark';`);
      await waitFrames(cdp, 3);
      const t197Dark = await checkT197();
      assert.ok(!t197Dark.navClip && !t197Dark.dotClip && !t197Dark.crumbClip && !t197Dark.replyClip && t197Dark.docOv <= 0 && t197Dark.topOv <= 0, `t197 dark 443 clip: ${JSON.stringify(t197Dark)}`);
      await maybeShot(cdp, 'task197_mentions_dark_443x862');
      await clickCenter(cdp, '#pane-topbar button[data-view-action="true"]');
      await waitFor(cdp, `Boolean(document.querySelector('.swarm-channel-drawer[open] .swarm-channel-row[data-channel="imp::flywheel"] .swarm-channel-mention:not([hidden])'))`, 'drawer mention badge visible');
      await waitFrames(cdp, 8);
      await maybeShot(cdp, 'task197_drawer_443x862');
      // Muting a channel with an unread mention (task-188) drops it from the nav/topbar rollup and softens its row badge.
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open] [data-item-id=\\"toggle-mute\\"]"))', 't197 flywheel menu open');
      await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="toggle-mute"]');
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '@2' && document.querySelector('#pane-topbar button[data-view-action="true"]')?.dataset.indicatorCount === '0'`, 'muting imp::flywheel drops mention badge to @2');
      const mutedMent = await cdp.eval<{ mTone: string; mVar: string; mTxt: string; uTone: string; uVar: string; uTxt: string; icoVis: boolean; trOv: number; drwOv: number; indMent: number }>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        const r = d.querySelector('.swarm-channel-row[data-channel="imp::flywheel"]');
        const tr = r.querySelector('[data-slot="trailing"]');
        const ico = r.querySelector('.swarm-channel-muted');
        const mb = r.querySelector('.swarm-channel-mention');
        const ub = r.querySelector('.swarm-channel-badge');
        const trig = document.querySelector('#pane-topbar button[data-view-action="true"]');
        return {
          mTone: mb.tone, mVar: mb.variant, mTxt: mb.textContent || '',
          uTone: ub.tone, uVar: ub.variant, uTxt: ub.textContent || '',
          icoVis: !ico.hidden && ico.getBoundingClientRect().width > 0,
          trOv: tr.scrollWidth - tr.clientWidth,
          drwOv: d.scrollWidth - d.clientWidth,
          indMent: Number(trig?.dataset.indicatorMentions || 0),
        };
      })()`);
      assert.deepEqual(mutedMent, { mTone: 'warn', mVar: 'soft', mTxt: '@1', uTone: 'neutral', uVar: 'soft', uTxt: '1', icoVis: true, trOv: 0, drwOv: 0, indMent: 0 });
      await maybeShot(cdp, 'task197_muted_drawer_443x862');
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open] [data-item-id=\\"toggle-mute\\"]"))', 't197 flywheel unmute menu open');
      await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="toggle-mute"]');
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '@3' && document.querySelector('.swarm-channel-row[data-channel="imp::flywheel"] .swarm-channel-mention')?.variant === 'solid'`, 'unmuting imp::flywheel restores @3 and solid mention badge');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('swarm.chat.mark_read')`);
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true && !document.querySelector('[data-message-id="msg-t197-m1"]')?.dataset.unreadMention && document.querySelector('[data-message-id="msg-t197-m1"]')?.dataset.mentionsSelf === 'true'`, 'mark-read clears mention badges while keeping self-mention tint');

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
      assert.deepEqual(
        await cdp.eval<string[]>('[...document.querySelectorAll(".swarm-channel-more")].map((b) => b.dataset.channelMenu)'),
        ['main'],
        'main renders unified actions trigger',
      );
      await clickCenter(cdp, '[data-channel-menu="main"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]"))', 'main row menu open');
      assert.deepEqual(
        await cdp.eval<string[]>('[...document.querySelectorAll("imp-menu[data-part=\\"channel-row-menu\\"] [role=\\"menuitem\\"]")].map((e) => e.dataset.itemId)'),
        ['mark-read', 'toggle-mute', 'copy-link'],
        'main menu exposes only non-destructive actions',
      );
      await clickCenter(cdp, '[data-channel-menu="main"]');
      await waitFor(cdp, '!document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]")', 'main row menu closed');

      // 2. Open Create dialog, check inline validation with zero HTTP writes, then create #design.
      await clickCenter(cdp, '.swarm-channel-drawer [data-action="new-channel"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-dialog[data-part=\\"channel-form-dialog\\"][open]"))', 'create dialog open');
      await clickCenter(cdp, '[data-action="submit-channel-form"]');
      await waitFor(cdp, 'Boolean(document.querySelector("[data-part=\\"channel-name-field\\"]")?.error)', 'empty name rejected inline');
      await setField('[data-field="channel-name"]', '>MAIN');
      await clickCenter(cdp, '[data-action="submit-channel-form"]');
      await waitFor(cdp, 'String(document.querySelector("[data-part=\\"channel-name-field\\"]")?.error || "").includes("main")', 'main rejected inline');
      assert.equal(await cdp.eval<number>('window.__crudCalls.length'), 0, 'invalid submits send zero requests');
      await setField('[data-field="channel-name"]', ' >Design ');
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

      // 4. Open drawer -> verify unified options menu scoped per channel type -> duplicate check -> rename design -> ux.
      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'document.querySelectorAll(".swarm-channel-drawer[open] .swarm-channel-row").length === 3', '3 channels listed');
      assert.deepEqual(
        await cdp.eval<string[]>('[...document.querySelectorAll(".swarm-channel-more")].map((b) => b.dataset.channelMenu)'),
        ['main', 'design', 'imp::flywheel'],
        'all channel types render unified options trigger',
      );
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]"))', 'plugin row menu open');
      assert.deepEqual(
        await cdp.eval<string[]>('[...document.querySelectorAll("imp-menu[data-part=\\"channel-row-menu\\"] [role=\\"menuitem\\"]")].map((e) => e.dataset.itemId)'),
        ['mark-read', 'toggle-mute', 'copy-link'],
        'plugin channel menu omits edit/delete',
      );
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'design', 'opening plugin row menu does not switch channels');
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, '!document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]")', 'plugin row menu closed');
      assert.equal(await cdp.eval<number>('document.documentElement.scrollWidth - document.documentElement.clientWidth'), 0);
      await maybeShot(cdp, 'task24_desktop_drawer');
      await clickCenter(cdp, '[data-channel-menu="design"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]"))', 'row menu open');
      assert.deepEqual(
        await cdp.eval<string[]>('[...document.querySelectorAll("imp-menu[data-part=\\"channel-row-menu\\"] [role=\\"menuitem\\"]")].map((e) => e.dataset.itemId)'),
        ['mark-read', 'toggle-mute', 'copy-link', 'edit', 'delete'],
        'user channel menu includes edit/delete',
      );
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
        'Boolean(document.querySelector("imp-dialog[data-part=\\"channel-delete-dialog\\"][open]")) && (document.querySelector("[data-part=\\"delete-impact\\"]")?.textContent || "").includes("1 message will move to > main")',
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

    it('aligns unread badges and three-dot triggers across main, user & plugin channels with preserveDom and mark-read (task-54)', async () => {
      assert.ok(cdp);
      errors.length = 0;
      const trigSel = '#pane-topbar button[data-view-action="true"]';
      await setViewport(cdp, 1440, 900, false);
      await loadPage('/');
      await cdp.eval(`(async () => {
        document.documentElement.dataset.theme = 'terminal-one-dark';
        document.documentElement.dataset.scheme = 'dark';
        const now = Date.now();
        await window.__t6346.transport.commit({
          storeId: 'default', clientOpId: 't54-channels', preconditions: [],
          ops: [
            { PutNode: { id: 'channel:alpha', tags: ['channel', 'user_channel', 'channel:alpha'], body: { name: 'alpha', label: 'alpha', description: 'Active', source: 'user', created_at: now, updated_at: now } } },
            { PutNode: { id: 'channel:notes', tags: ['channel', 'user_channel', 'channel:notes'], body: { name: 'notes', label: 'notes', description: 'Notes', source: 'user', created_at: now, updated_at: now } } },
            { PutNode: { id: 'channel:imp::very-long-plugin-channel', tags: ['channel', 'plugin_channel', 'channel:imp::very-long-plugin-channel'], body: { name: 'imp::very-long-plugin-channel', label: 'imp::very-long-plugin-channel', plugin: 'very-long-plugin-channel', source: 'plugin', enabled: true, show_in_chat: true, visible: true, order: 20 } } },
          ],
        }, new AbortController().signal);
      })()`);
      await waitFor(cdp, 'document.querySelectorAll(".swarm-channel-row").length === 5', '5 channels projected');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'alpha', thread: '' })`);
      await waitFor(cdp, 'window.__t6346.wb.params.peek().channel === "alpha"', 'switched to alpha');

      // Seed unread counts: main=3, notes=12, imp::flywheel=105 (99+), imp::very-long-plugin-channel=5, alpha=0 (active).
      await cdp.eval(`(async () => {
        const base = Date.now() + 10000;
        const ops = [];
        const add = (ch, n) => {
          for (let i = 0; i < n; i++) {
            ops.push({ PutNode: { id: 't54-' + ch + '-' + i, tags: ['message', 'channel:' + ch], body: { author: 'agent:peer', body: 'm' + i, channel: ch, created_at: base + i } } });
          }
        };
        add('main', 3); add('notes', 12); add('imp::flywheel', 105); add('imp::very-long-plugin-channel', 5);
        await window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't54-msgs', preconditions: [], ops }, new AbortController().signal);
      })()`);
      await waitFor(cdp, 'document.querySelector(\'.swarm-channel-row[data-channel="imp::flywheel"] .swarm-channel-badge\')?.textContent === "99+"', '99+ unread badge projected');

      await clickCenter(cdp, trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open]"))', 'drawer open');
      const measure = async () => cdp!.eval<{
        docOv: number; drwOv: number; navOv: number; longTrunc: boolean;
        rows: Array<{ id: string; text: string; hidden: boolean; bRight: number; mLeft: number; mRight: number; mW: number; mH: number; rY: number; rX: number }>;
      }>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        const nav = d.querySelector('.swarm-channel-list');
        const lt = d.querySelector('.swarm-channel-row[data-channel="imp::very-long-plugin-channel"] [data-part="title"]');
        const rows = [...d.querySelectorAll('.swarm-channel-item')].map((it) => {
          const row = it.querySelector('.swarm-channel-row');
          const tr = row.querySelector('[data-slot="trailing"]');
          const b = row.querySelector('.swarm-channel-badge').getBoundingClientRect();
          const m = it.querySelector('.swarm-channel-more').getBoundingClientRect();
          const rr = row.getBoundingClientRect();
          return { id: row.dataset.channel, text: row.querySelector('.swarm-channel-badge').textContent, hidden: tr.hidden, bRight: b.right, mLeft: m.left, mRight: m.right, mW: m.width, mH: m.height, rX: rr.left + rr.width / 2, rY: rr.top + rr.height / 2 };
        });
        return {
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          drwOv: d.scrollWidth - d.clientWidth,
          navOv: nav.scrollWidth - nav.clientWidth,
          longTrunc: lt.scrollWidth > lt.clientWidth,
          rows,
        };
      })()`);

      for (const vp of [{ w: 1440, h: 900, mobile: false, tag: '1440x900' }, { w: 443, h: 862, mobile: true, tag: '443x862' }]) {
        await setViewport(cdp, vp.w, vp.h, vp.mobile);
        await waitFrames(cdp, 3);
        const m = await measure();
        assert.equal(m.docOv, 0, `${vp.tag} doc overflow`);
        assert.equal(m.drwOv, 0, `${vp.tag} drawer overflow`);
        assert.equal(m.navOv, 0, `${vp.tag} nav overflow`);
        assert.equal(m.longTrunc, true, `${vp.tag} long plugin channel truncates`);
        assert.equal(m.rows.find((r) => r.id === 'alpha')?.hidden, true, `${vp.tag} 0-unread badge hidden`);
        const vis = m.rows.filter((r) => !r.hidden);
        assert.deepEqual(vis.map((r) => [r.id, r.text]), [['main', '3'], ['notes', '12'], ['imp::flywheel', '99+'], ['imp::very-long-plugin-channel', '5']]);
        const bRights = vis.map((r) => r.bRight);
        const mLefts = m.rows.map((r) => r.mLeft);
        const mRights = m.rows.map((r) => r.mRight);
        assert.ok(Math.max(...bRights) - Math.min(...bRights) <= 1, `${vp.tag} badge right edges align: ${bRights}`);
        assert.ok(Math.max(...mLefts) - Math.min(...mLefts) <= 1, `${vp.tag} more left edges align: ${mLefts}`);
        assert.ok(Math.max(...mRights) - Math.min(...mRights) <= 1, `${vp.tag} more right edges align: ${mRights}`);
        for (const r of vis) assert.ok(r.bRight <= r.mLeft, `${vp.tag} ${r.id} badge does not overlap more button`);
        if (vp.mobile) {
          for (const r of m.rows) assert.ok(r.mW >= 44 && r.mH >= 44, `${vp.tag} ${r.id} more target ${r.mW}x${r.mH} < 44px`);
        } else {
          const notes = vis.find((r) => r.id === 'notes')!;
          await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: notes.rX, y: notes.rY });
          await waitFrames(cdp, 2);
          const afterHover = (await measure()).rows.find((r) => r.id === 'notes')!;
          assert.ok(Math.abs(afterHover.bRight - notes.bRight) <= 0.5, 'hover does not shift unread badge');
        }
        await maybeShot(cdp, `task54_${vp.tag}_drawer`);
      }

      // Open `main` menu on mobile 443x862, verify preserveDom across live SSE unread bump, then Mark as read.
      await clickCenter(cdp, '[data-channel-menu="main"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]"))', 'main menu open');
      await cdp.eval(`(() => { window.__t54Btn = document.querySelector('[data-channel-menu="main"]'); window.__t54Menu = document.querySelector('imp-menu[data-part="channel-row-menu"]'); })()`);
      await cdp.eval(`window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't54-sse-bump', preconditions: [], ops: [{ PutNode: { id: 't54-main-3', tags: ['message', 'channel:main'], body: { author: 'agent:peer', body: 'live', channel: 'main', created_at: Date.now() + 20000 } } }] }, new AbortController().signal)`);
      await waitFor(cdp, 'document.querySelector(\'.swarm-channel-row[data-channel="main"] .swarm-channel-badge\')?.textContent === "4"', 'live SSE bumps main badge to 4');
      const preserved = await cdp.eval<{ sameBtn: boolean; open: boolean; expanded: string | null; anchored: boolean; inBounds: boolean; ch: string }>(`(() => {
        const btn = document.querySelector('[data-channel-menu="main"]');
        const menu = document.querySelector('imp-menu[data-part="channel-row-menu"]');
        const mr = menu.getBoundingClientRect();
        return { sameBtn: btn === window.__t54Btn, open: menu === window.__t54Menu && menu.open, expanded: btn.getAttribute('aria-expanded'), anchored: menu.anchor === btn, inBounds: mr.left >= 0 && mr.right <= window.innerWidth && mr.bottom <= window.innerHeight, ch: window.__t6346.wb.params.peek().channel };
      })()`);
      assert.deepEqual(preserved, { sameBtn: true, open: true, expanded: 'true', anchored: true, inBounds: true, ch: 'alpha' });
      await maybeShot(cdp, 'task54_443x862_menu');

      await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="mark-read"]');
      await waitFor(cdp, '!document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open]") && document.querySelector(\'.swarm-channel-row[data-channel="main"] [data-slot="trailing"]\')?.hidden === true', 'mark-read clears main unread badge');
      assert.equal(await cdp.eval<boolean>('Boolean(document.activeElement?.closest("imp-omnibox, imp-composer"))'), false, 'closing menu does not focus composer');
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'alpha', 'mark-read keeps active channel');

      // Mute/Unmute (task-188): remaining unreads are notes(12) + imp::flywheel(99+) + long(5).
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open] [data-item-id=\\"toggle-mute\\"]"))', 'flywheel menu open');
      const muteBtnInfo = await cdp.eval<{ text: string; h: number }>(`(() => {
        const el = document.querySelector('imp-menu[data-part="channel-row-menu"] [data-item-id="toggle-mute"]');
        return { text: (el?.textContent || '').trim(), h: el?.getBoundingClientRect().height || 0 };
      })()`);
      assert.equal(muteBtnInfo.text, 'Mute channel');
      assert.ok(muteBtnInfo.h >= 44, `mobile mute menuitem height ${muteBtnInfo.h} < 44px`);
      await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="toggle-mute"]');
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '17' && document.querySelector('${trigSel}')?.dataset.indicatorCount === '17'`, 'muting imp::flywheel drops badge and topbar indicator to 17');
      const mutedRow = await cdp.eval<{ muted: boolean; iconVis: boolean; iconMissing: boolean; tone: string; variant: string; badge: string; aria: string; ch: string; drwOv: number; docOv: number }>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        const r = d.querySelector('.swarm-channel-row[data-channel="imp::flywheel"]');
        const ico = r.querySelector('.swarm-channel-muted');
        const b = r.querySelector('.swarm-channel-badge');
        return {
          muted: r.hasAttribute('data-muted'),
          iconVis: !ico.hidden && ico.getBoundingClientRect().width > 0,
          iconMissing: ico.hasAttribute('data-missing'),
          tone: b.tone, variant: b.variant, badge: b.textContent || '',
          aria: r.getAttribute('aria-label') || '',
          ch: window.__t6346.wb.params.peek().channel,
          drwOv: d.scrollWidth - d.clientWidth,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.equal(mutedRow.muted, true);
      assert.equal(mutedRow.iconVis, true);
      assert.equal(mutedRow.iconMissing, false, 'bell-off glyph renders cleanly');
      assert.equal(mutedRow.tone, 'neutral');
      assert.equal(mutedRow.variant, 'soft');
      assert.equal(mutedRow.badge, '99+');
      assert.match(mutedRow.aria, /imp::flywheel, muted, \d+ unread/);
      assert.equal(mutedRow.ch, 'alpha', 'muting does not switch channels');
      assert.equal(mutedRow.drwOv, 0);
      assert.equal(mutedRow.docOv, 0);
      await maybeShot(cdp, 'task188_443x862_muted_drawer');

      // Mute remaining unread channels -> bottom badge & topbar dot hide cleanly; verify desktop rail too.
      for (const id of ['notes', 'imp::very-long-plugin-channel']) {
        await clickCenter(cdp, `[data-channel-menu="${id}"]`);
        await waitFor(cdp, 'Boolean(document.querySelector("imp-menu[data-part=\\"channel-row-menu\\"][open] [data-item-id=\\"toggle-mute\\"]"))', `${id} menu open`);
        await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="toggle-mute"]');
      }
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.hidden === true && document.querySelector('${trigSel}')?.dataset.indicatorCount === '0' && !document.querySelector('${trigSel}')?.hasAttribute('data-has-indicator')`, 'all-muted hides Chat badge and topbar dot');
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, `document.querySelector('imp-menu[data-part="channel-row-menu"][open] [data-item-id="toggle-mute"]')?.textContent?.trim() === 'Unmute channel'`, 'Unmute channel shown');
      await maybeShot(cdp, 'task188_443x862_unmute_menu');
      await clickCenter(cdp, 'imp-menu[data-part="channel-row-menu"] [data-item-id="toggle-mute"]');
      await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '99+' && document.querySelector('.swarm-channel-row[data-channel="imp::flywheel"]')?.hasAttribute('data-muted') === false`, 'unmuting restores 99+ badge');
      await setViewport(cdp, 1440, 900, false);
      await waitFrames(cdp, 2);
      assert.equal(await cdp.eval<string>('document.querySelector("#pane-rail #imp-wb-nav-chat [data-part=\\"count\\"]")?.textContent || ""'), '99+', 'desktop rail mirrors unmuted badge');
      assert.equal(await cdp.eval<number>('document.documentElement.scrollWidth - document.documentElement.clientWidth'), 0);
      await maybeShot(cdp, 'task188_1440x900_muted_drawer');

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('prevents channel three-dot menu click-through after anchor-ID overlap and on outside dismiss (task-135)', async () => {
      assert.ok(cdp);
      errors.length = 0;
      const trigSel = '#pane-topbar button[data-view-action="true"]';
      const menuSel = 'imp-menu[data-part="channel-row-menu"]';
      const tapCenter = async (selector: string, xFrac = 0.5, yFrac = 0.5): Promise<{ x: number; y: number }> => {
        const pt = await cdp!.eval<{ x: number; y: number } | null>(`(() => {
          const el = document.querySelector(${JSON.stringify(selector)});
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return r.width > 0 && r.height > 0 ? { x: r.left + r.width * ${xFrac}, y: r.top + r.height * ${yFrac} } : null;
        })()`);
        assert.ok(pt, `tappable element not found/visible: ${selector}`);
        await cdp!.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: pt.x, y: pt.y }] });
        await new Promise((r) => setTimeout(r, 30));
        await cdp!.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        return pt;
      };
      const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
        const text = key === 'Enter' ? '\r' : key === ' ' ? ' ' : undefined;
        await cdp!.send('Input.dispatchKeyEvent', {
          type: 'keyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk,
          ...(text ? { text, unmodifiedText: text } : {}),
        });
        await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
      };

      await setViewport(cdp, 443, 862, true);
      await loadPage('/');
      await cdp.eval(`(async () => {
        document.documentElement.dataset.theme = 'terminal-one-dark';
        document.documentElement.dataset.scheme = 'dark';
        await Promise.all([
          import('@imp/components/popover.js'),
          import('@imp/components/tooltip.js'),
          import('@imp/components/menu.js'),
        ]);
        // Reproduce prior outside popover/tooltip/menu usage that previously minted colliding imp-anc-N IDs.
        const holder = document.createElement('div');
        holder.style.cssText = 'position:fixed;inset:0 auto auto 0;inline-size:1px;block-size:1px;overflow:hidden;opacity:0;pointer-events:none;';
        for (let i = 0; i < 4; i++) {
          const pb = document.createElement('button');
          const pop = document.createElement('imp-popover');
          pop.textContent = 'p' + i;
          holder.append(pb, pop);
          const tb = document.createElement('button');
          const tip = document.createElement('imp-tooltip');
          tip.text = 't' + i;
          holder.append(tb, tip);
        }
        const priorMenu = document.createElement('imp-menu');
        holder.append(priorMenu);
        document.body.prepend(holder);
        for (const pop of holder.querySelectorAll('imp-popover')) { pop.anchor = pop.previousElementSibling; pop.show(); pop.hide(); }
        for (const tip of holder.querySelectorAll('imp-tooltip')) { tip.anchor = tip.previousElementSibling; tip.show(); tip.hide(); }

        const now = Date.now();
        const ops = [
          { PutNode: { id: 'channel:alpha', tags: ['channel', 'user_channel', 'channel:alpha'], body: { name: 'alpha', label: 'alpha', description: 'Below main', source: 'user', created_at: now, updated_at: now } } },
          { PutNode: { id: 'channel:beta', tags: ['channel', 'user_channel', 'channel:beta'], body: { name: 'beta', label: 'beta', description: 'Below alpha', source: 'user', created_at: now, updated_at: now } } },
          { PutNode: { id: 'channel:gamma', tags: ['channel', 'user_channel', 'channel:gamma'], body: { name: 'gamma', label: 'gamma', description: 'Active', source: 'user', created_at: now, updated_at: now } } },
        ];
        await window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't135-chs', preconditions: [], ops }, new AbortController().signal);
      })()`);
      await waitFor(cdp, 'document.querySelectorAll(".swarm-channel-row").length === 5', '5 channels projected');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'gamma', thread: '' })`);
      await waitFor(cdp, 'window.__t6346.wb.params.peek().channel === "gamma"', 'switched to gamma');
      await cdp.eval(`(async () => {
        const base = Date.now() + 10000;
        const ops = ['main', 'alpha', 'beta', 'imp::flywheel'].map((ch, i) => ({
          PutNode: { id: 't135-msg-' + ch, tags: ['message', 'channel:' + ch], body: { author: 'agent:peer', body: 'hi ' + ch, channel: ch, created_at: base + i } },
        }));
        await window.__t6346.transport.commit({ storeId: 'default', clientOpId: 't135-msgs', preconditions: [], ops }, new AbortController().signal);
      })()`);
      await waitFor(cdp, 'document.querySelector(\'.swarm-channel-row[data-channel="main"]\')?.dataset.unread === "1"', 'unread seeded');

      // 1. Mobile 443x862: open drawer & tap main `⋯`; verify non-inert, unique IDs, Top-Layer hit-test above alpha row.
      await tapCenter(trigSel);
      await waitFor(cdp, 'Boolean(document.querySelector(".swarm-channel-drawer[open][data-state=\\"open\\"]"))', 'drawer open');
      await waitFrames(cdp, 2);
      await tapCenter('[data-channel-menu="main"]');
      await waitFor(cdp, `Boolean(document.querySelector('${menuSel}[open]'))`, 'main menu open');
      await waitFrames(cdp, 3);
      const hitState = await cdp.eval<{
        inert: boolean; popOpen: boolean; hitInMenu: boolean; overlapsRow: string | null;
        ownerMatches: boolean; dups: string[]; overflow: number; ch: string;
      }>(`(() => {
        const m = document.querySelector('${menuSel}');
        const btn = document.querySelector('[data-channel-menu="main"]');
        const mk = m.querySelector('[data-item-id="mark-read"]');
        const r = mk.getBoundingClientRect();
        const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
        const hit = document.elementFromPoint(cx, cy);
        const under = [...document.querySelectorAll('.swarm-channel-row')].find((row) => {
          const rr = row.getBoundingClientRect();
          return cx >= rr.left && cx <= rr.right && cy >= rr.top && cy <= rr.bottom;
        });
        const counts = new Map();
        for (const el of document.querySelectorAll('[id]')) counts.set(el.id, (counts.get(el.id) || 0) + 1);
        return {
          inert: m.inert,
          popOpen: m.matches(':popover-open'),
          hitInMenu: Boolean(hit && m.contains(hit)),
          overlapsRow: under?.dataset.channel ?? null,
          ownerMatches: document.getElementById(m.getAttribute('data-anchor-owner') || '') === btn,
          dups: [...counts.entries()].filter(([, n]) => n > 1).map(([id]) => id),
          overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          ch: window.__t6346.wb.params.peek().channel,
        };
      })()`);
      assert.equal(hitState.inert, false, 'menu must not be inerted by modal drawer');
      assert.equal(hitState.popOpen, true, 'menu sits in Top Layer');
      assert.equal(hitState.hitInMenu, true, 'Mark as read receives hit-test instead of channel underneath');
      assert.ok(hitState.overlapsRow && hitState.overlapsRow !== 'gamma', `expected Mark as read to overlap another channel row, got ${hitState.overlapsRow}`);
      assert.equal(hitState.ownerMatches, true, 'data-anchor-owner resolves to exact row button');
      assert.deepEqual(hitState.dups, [], 'zero duplicate element IDs');
      assert.equal(hitState.overflow, 0);
      assert.equal(hitState.ch, 'gamma', 'opening main menu does not switch channels');
      await maybeShot(cdp, 'task135_443x862_menu');

      // 2. Touch-tap Mark as read -> clears main unread, closes menu, keeps drawer open & stays on gamma.
      await tapCenter(`${menuSel} [data-item-id="mark-read"]`);
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]') && document.querySelector('.swarm-channel-row[data-channel="main"] [data-slot="trailing"]')?.hidden === true`, 'touch mark-read clears main');
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'gamma', 'no click-through to underlying channel');
      assert.equal(await cdp.eval<boolean>('Boolean(document.querySelector(".swarm-channel-drawer[open]"))'), true, 'drawer stays open');

      // 3. Reopen main menu: disabled Mark as read absorbs touch tap without closing or clicking through.
      await tapCenter('[data-channel-menu="main"]');
      await waitFor(cdp, `Boolean(document.querySelector('${menuSel}[open] [data-item-id="mark-read"][disabled]'))`, 'disabled mark-read shown');
      await tapCenter(`${menuSel} [data-item-id="mark-read"]`);
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<boolean>(`Boolean(document.querySelector('${menuSel}[open]'))`), true, 'disabled item keeps menu open');
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'gamma', 'disabled item does not click through');

      // 4. Outside touch tap on another channel row dismisses ONLY the menu (no channel switch, drawer stays open).
      await tapCenter('.swarm-channel-row[data-channel="imp::flywheel"]', 0.25, 0.5);
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]')`, 'outside row tap closes menu');
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'gamma', 'outside row tap does not switch channel');
      assert.equal(await cdp.eval<boolean>('Boolean(document.querySelector(".swarm-channel-drawer[open]"))'), true, 'outside row tap keeps drawer open');

      // 5. Outside touch tap on another row's `⋯` dismisses ONLY the menu; next tap immediately opens it.
      await tapCenter('[data-channel-menu="main"]');
      await waitFor(cdp, `Boolean(document.querySelector('${menuSel}[open]'))`, 'main menu reopened');
      await tapCenter('[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]')`, 'outside trigger tap closes menu');
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<boolean>(`Boolean(document.querySelector('${menuSel}[open]'))`), false, 'other row menu stayed closed');
      await tapCenter('[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, `document.querySelector('${menuSel}[open]')?.getAttribute('aria-label')?.includes('imp::flywheel') === true`, 'second tap opens other row menu');

      // 6. Outside touch tap on drawer scrim dismisses ONLY the menu (drawer stays open).
      await tapCenter('.imp-drawer-scrim', 0.9, 0.5);
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]')`, 'scrim tap closes menu');
      await waitFrames(cdp, 4);
      assert.equal(await cdp.eval<boolean>('Boolean(document.querySelector(".swarm-channel-drawer[open]"))'), true, 'scrim tap keeps drawer open');

      // 7. Confirm action (Delete channel…) opens delete dialog with zero click-through; Escape closes only dialog.
      await tapCenter('[data-channel-menu="alpha"]');
      await waitFor(cdp, `Boolean(document.querySelector('${menuSel}[open] [data-item-id="delete"]'))`, 'alpha menu open');
      await tapCenter(`${menuSel} [data-item-id="delete"]`);
      await waitFor(cdp, 'Boolean(document.querySelector("imp-dialog[data-part=\\"channel-delete-dialog\\"][open]"))', 'delete dialog open');
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'gamma', 'delete action does not click through');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(cdp, '!document.querySelector("imp-dialog[data-part=\\"channel-delete-dialog\\"][open]")', 'delete dialog closed');

      // 8. Keyboard Escape, Enter, and Space on Mark as read (alpha via Enter, beta via Space).
      await tapCenter('[data-channel-menu="alpha"]');
      await waitFor(cdp, `document.activeElement?.getAttribute('data-item-id') === 'mark-read'`, 'alpha mark-read focused');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]')`, 'Escape closes menu');
      assert.equal(await cdp.eval<boolean>('Boolean(document.querySelector(".swarm-channel-drawer[open]"))'), true, 'Escape keeps drawer open');
      await cdp.eval('document.querySelector(\'[data-channel-menu="alpha"]\').focus()');
      await pressKey('Enter', 'Enter', 13);
      await waitFor(cdp, `document.activeElement?.getAttribute('data-item-id') === 'mark-read'`, 'Enter opens alpha menu');
      await pressKey('Enter', 'Enter', 13);
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]') && document.querySelector('.swarm-channel-row[data-channel="alpha"] [data-slot="trailing"]')?.hidden === true`, 'Enter marks alpha read');
      await cdp.eval('document.querySelector(\'[data-channel-menu="beta"]\').focus()');
      await pressKey(' ', 'Space', 32);
      await waitFor(cdp, `document.activeElement?.getAttribute('data-item-id') === 'mark-read'`, 'Space opens beta menu');
      await pressKey(' ', 'Space', 32);
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]') && document.querySelector('.swarm-channel-row[data-channel="beta"] [data-slot="trailing"]')?.hidden === true`, 'Space marks beta read');
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'gamma');
      assert.equal(await cdp.eval<boolean>('Boolean(document.activeElement?.closest("imp-omnibox, imp-composer"))'), false);

      // 9. Desktop 1440x900: mouse outside click dismisses only menu; mouse click on Mark as read clears imp::flywheel.
      await setViewport(cdp, 1440, 900, false);
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, `Boolean(document.querySelector('${menuSel}[open]'))`, 'desktop menu open');
      assert.equal(await cdp.eval<number>('document.documentElement.scrollWidth - document.documentElement.clientWidth'), 0);
      await maybeShot(cdp, 'task135_1440x900_menu');
      await clickCenter(cdp, '.swarm-channel-row[data-channel="main"]');
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]')`, 'desktop outside click closes menu');
      await waitFrames(cdp, 3);
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'gamma', 'desktop outside click does not switch channel');
      assert.equal(await cdp.eval<boolean>('Boolean(document.querySelector(".swarm-channel-drawer[open]"))'), true);
      await clickCenter(cdp, '[data-channel-menu="imp::flywheel"]');
      await waitFor(cdp, `Boolean(document.querySelector('${menuSel}[open]'))`, 'desktop menu reopened');
      await clickCenter(cdp, `${menuSel} [data-item-id="mark-read"]`);
      await waitFor(cdp, `!document.querySelector('${menuSel}[open]') && document.querySelector('.swarm-channel-row[data-channel="imp::flywheel"] [data-slot="trailing"]')?.hidden === true`, 'desktop mark-read clears flywheel');
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().channel'), 'gamma');

      // 10. [data-imp-preserve-overlays] stays clickable & keeps menu open (e.g. feedback button).
      const preserved = await cdp.eval<boolean>(`(() => {
        const d = document.querySelector('.swarm-channel-drawer');
        const keep = document.createElement('button');
        keep.setAttribute('data-imp-preserve-overlays', '');
        let clicks = 0;
        keep.addEventListener('click', () => { clicks++; });
        d.append(keep);
        document.querySelector('[data-channel-menu="main"]').click();
        const m = document.querySelector('${menuSel}');
        keep.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, isPrimary: true, pointerId: 7 }));
        keep.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, button: 0, isPrimary: true, pointerId: 7 }));
        keep.click();
        const ok = Boolean(m?.open) && clicks === 1;
        m?.hide();
        keep.remove();
        return ok;
      })()`);
      assert.equal(preserved, true, '[data-imp-preserve-overlays] click preserved while menu stays open');

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('toggles channel unread filter from the topbar channel-name leaf and stays synced (task-233)', async () => {
      assert.ok(cdp);
      errors.length = 0;
      const curSel = '#pane-topbar [data-part="breadcrumb-current"]';
      const activePillSel = '[data-part="active-filters"]:not([hidden]) [data-part="active-filter"][data-scope-id="chat"]';
      const openChatSearch = async (): Promise<void> => {
        await cdp!.eval(`window.__t6346.wb.omnibox.element.openBrowse('?', '')`);
        await waitFor(cdp!, `Boolean(document.querySelector('#workbench-omnibox[data-page-search] [data-part="popup"][data-state="open"]'))`, 'omnibox ? search open');
      };
      const pressKey = async (key: string, code: string, vk: number, text?: string): Promise<void> => {
        await cdp!.send('Input.dispatchKeyEvent', {
          type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...(text ? {text} : {}),
        });
        if (text) {
          await cdp!.send('Input.dispatchKeyEvent', {
            type: 'char', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, text,
          });
        }
        await cdp!.send('Input.dispatchKeyEvent', {
          type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk,
        });
      };
      const snap = () => cdp!.eval<{
        tag: string; type: string | null; text: string; ariaCurrent: string | null; pressed: string | null;
        ariaLabel: string | null; same: boolean; focused: boolean; focusVis: boolean; outlineW: number;
        w: number; h: number; pillBg: string; pillBorder: string; color: string;
        filter: string; q: string; urlFilter: string | null; urlQ: string | null;
        barHidden: boolean; boxOpen: boolean; searchOpen: boolean; indicator: boolean;
        topOv: number; docOv: number; topbarH: number;
      }>(`(() => {
        const el = document.querySelector(${JSON.stringify(curSel)});
        const r = el.getBoundingClientRect();
        const cs = getComputedStyle(el);
        const before = getComputedStyle(el, '::before');
        const p = window.__t6346.wb.params.peek();
        const sp = new URLSearchParams(window.location.search);
        const bar = document.querySelector('.swarm-feed-bar');
        const box = document.querySelector('.swarm-feed-filter');
        const pip = document.querySelector('${activePillSel}');
        const top = document.querySelector('#pane-topbar .imp-wb-topbar');
        return {
          tag: el.tagName, type: el.getAttribute('type'), text: el.textContent || '',
          ariaCurrent: el.getAttribute('aria-current'), pressed: el.getAttribute('aria-pressed'),
          ariaLabel: el.getAttribute('aria-label'), same: el === window.__t233Btn,
          focused: document.activeElement === el, focusVis: el.matches(':focus-visible'),
          outlineW: parseFloat(cs.outlineWidth) || 0, w: r.width, h: r.height,
          pillBg: before.backgroundColor, pillBorder: before.borderTopColor, color: cs.color,
          filter: p.filter || '', q: p.q || '', urlFilter: sp.get('filter'), urlQ: sp.get('q'),
          barHidden: Boolean(bar?.hidden), boxOpen: Boolean(box?.open),
          searchOpen: Boolean(document.querySelector('#workbench-omnibox[data-page-search]')),
          indicator: Boolean(pip && !pip.hidden),
          topOv: top.scrollWidth - top.clientWidth,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          topbarH: top.getBoundingClientRect().height,
        };
      })()`);

      await setViewport(cdp, 443, 862, true);
      await loadPage('/');
      await waitFor(cdp, `document.querySelector('${curSel}')?.textContent === 'main' && document.querySelector('${curSel}')?.tagName === 'BUTTON'`, 'interactive main leaf ready');
      await cdp.eval(`window.__t233Btn = document.querySelector('${curSel}');`);
      const off = await snap();
      assert.equal(off.type, 'button');
      assert.equal(off.ariaCurrent, 'page');
      assert.equal(off.pressed, 'false');
      assert.equal(off.ariaLabel, 'main, filter unread');
      assert.ok(off.w >= 44 && off.h >= 44, `443x862 hit area ${off.w}x${off.h}`);

      // Tap toggles unread on without opening search overlay or docked <imp-filter-box>, preserving DOM identity.
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true'`, 'tap enables unread filter');
      await waitFrames(cdp, 2);
      const on = await snap();
      assert.equal(on.urlFilter, 'unread');
      assert.equal(on.same, true, 'leaf button preserves DOM identity on toggle');
      assert.equal(on.barHidden, true, 'docked feed filter bar stays hidden');
      assert.equal(on.boxOpen, false, 'docked imp-filter-box stays closed');
      assert.equal(on.searchOpen, false, 'page search overlay stays closed');
      assert.equal(on.indicator, true, 'topbar search active indicator turns on');
      assert.ok(on.pillBg !== off.pillBg && on.pillBorder !== off.pillBorder, `active pill style distinct: off=${off.pillBg}/${off.pillBorder} on=${on.pillBg}/${on.pillBorder}`);
      await maybeShot(cdp, 'task233_443x862_unread_on');

      // Hit area & 0px overflow across 375x812, 443x862, and 1440x900 (plus imp::flywheel + per-channel/view persistence).
      for (const [w, h, coarse] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
        await setViewport(cdp, w, h, coarse);
        await waitFrames(cdp, 2);
        const m = await snap();
        assert.ok(m.topOv <= 0 && m.docOv <= 0 && m.topbarH <= 52.5, `${w}x${h} overflow/height: ${JSON.stringify(m)}`);
        if (coarse) assert.ok(m.w >= 44 && m.h >= 44, `${w}x${h} hit area ${m.w}x${m.h}`);
      }
      await setViewport(cdp, 443, 862, true);
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::flywheel' })`);
      await waitFor(cdp, `document.querySelector('${curSel}')?.textContent === 'imp::flywheel' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false'`, 'imp::flywheel starts unfiltered');
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true'`, 'imp::flywheel toggles unread on');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'settings' })`);
      await waitFor(cdp, `document.querySelector('${curSel}')?.textContent === 'Settings' && document.querySelector('${curSel}')?.tagName === 'SPAN'`, 'Settings leaf stays plain SPAN');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '' })`);
      await waitFor(cdp, `document.querySelector('${curSel}')?.textContent === 'main' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true'`, 'main restores persisted unread filter');

      // Tap again toggles unread off.
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false'`, 'second tap disables unread filter');
      const off2 = await snap();
      assert.equal(off2.urlFilter, null);
      assert.equal(off2.indicator, false);
      assert.equal(off2.barHidden, true);
      assert.equal(off2.searchOpen, false);

      // Keyboard activation (Tab -> :focus-visible, Enter on, Space off) keeps focus on the leaf button.
      await cdp.eval(`document.querySelector('#pane-topbar button[data-view-action="true"]').focus()`);
      await pressKey('Tab', 'Tab', 9);
      await waitFrames(cdp, 1);
      const focused = await snap();
      assert.ok(focused.focused && focused.focusVis && focused.outlineW >= 2, `keyboard focus-visible: ${JSON.stringify(focused)}`);
      await pressKey('Enter', 'Enter', 13, '\r');
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true'`, 'Enter toggles unread on');
      assert.equal((await snap()).focused, true, 'Enter keeps focus on channel leaf');
      await pressKey(' ', 'Space', 32, ' ');
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false'`, 'Space toggles unread off');
      assert.equal((await snap()).focused, true, 'Space keeps focus on channel leaf');

      // Preserves working, waiting, and ?q= while keeping docked filter box & search overlay closed.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', filter: 'working,waiting', q: 'Morning' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'working,waiting' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false'`, 'working,waiting + q active');
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread,working,waiting' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true'`, 'adds unread preserving working,waiting');
      const combo = await snap();
      assert.equal(combo.q, 'Morning');
      assert.equal(combo.urlQ, 'Morning');
      assert.equal(combo.barHidden, true);
      assert.equal(combo.searchOpen, false);
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'working,waiting' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false'`, 'removes unread preserving working,waiting');
      assert.equal((await snap()).q, 'Morning');

      // Bidirectional sync with page-scoped search omnibox Unread shortcut + Clear.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', filter: '', q: '' })`);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && window.__t6346.wb.params.peek().q === ''`, 'filters reset');
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true'`, 'unread on before opening search');
      await openChatSearch();
      await waitFor(cdp, `document.querySelector('#workbench-omnibox [data-shortcut-id="unread"]')?.getAttribute('aria-pressed') === 'true'`, 'search omnibox Unread chip reflects active state');
      await clickCenter(cdp, '#workbench-omnibox [data-shortcut-id="unread"]');
      await waitFor(cdp, `!document.querySelector('#workbench-omnibox[data-page-search]') && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false' && window.__t6346.wb.params.peek().filter === ''`, 'omnibox Unread toggles leaf off');
      await openChatSearch();
      await waitFor(cdp, `document.querySelector('#workbench-omnibox [data-shortcut-id="unread"]')?.getAttribute('aria-pressed') === 'false'`, 'search omnibox reopened');
      await clickCenter(cdp, '#workbench-omnibox [data-shortcut-id="unread"]');
      await waitFor(cdp, `document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true' && window.__t6346.wb.params.peek().filter === 'unread'`, 'omnibox Unread toggles leaf on');
      await openChatSearch();
      await waitFor(cdp, `Boolean(document.querySelector('#workbench-omnibox [data-action="clear-page-filters"]'))`, 'omnibox Clear chip visible');
      await clickCenter(cdp, '#workbench-omnibox [data-action="clear-page-filters"]');
      await waitFor(cdp, `document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false' && window.__t6346.wb.params.peek().filter === ''`, 'omnibox Clear syncs leaf off');
      if (await cdp.eval<boolean>(`Boolean(document.querySelector('#workbench-omnibox[data-page-search]'))`)) {
        await pressKey('Escape', 'Escape', 27);
        await waitFor(cdp, `!document.querySelector('#workbench-omnibox[data-page-search]')`, 'search overlay closed');
      }

      // Filtered empty-state Clear syncs leaf off.
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('swarm.feed.mark_read')`);
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true' && Boolean(document.querySelector('.swarm-feed [data-action="reset-filter"]:not([hidden])'))`, 'empty-state Clear visible');
      await clickCenter(cdp, '.swarm-feed [data-action="reset-filter"]');
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false'`, 'empty-state Clear syncs leaf off');
      assert.equal((await snap()).indicator, false);

      // Inside a thread: thread leaf is SPAN, middle channel segment closes thread without toggling unread,
      // and closing restores the interactive channel leaf button; Chat root still opens the drawer.
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'true'`, 'unread on before thread');
      await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('swarm.thread.open', { threadId: 'msg-main-1' })`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '3' && document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]')`, 'thread open');
      const inThread = await cdp.eval<{leafTag: string; leafPressed: string | null; ancPressed: string | null}>(`(() => {
        const leaf = document.querySelector('${curSel}');
        const anc = document.querySelector('#pane-topbar [data-part="breadcrumb-ancestor"]');
        return { leafTag: leaf.tagName, leafPressed: leaf.getAttribute('aria-pressed'), ancPressed: anc.getAttribute('aria-pressed') };
      })()`);
      assert.deepEqual(inThread, {leafTag: 'SPAN', leafPressed: null, ancPressed: null});
      await clickCenter(cdp, '#pane-topbar [data-part="breadcrumb-ancestor"]');
      await waitFor(cdp, `window.__t6346.wb.params.peek().thread === '' && document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '2'`, 'thread closed via ancestor');
      await waitFrames(cdp, 2);
      const afterThread = await snap();
      assert.equal(afterThread.filter, 'unread', 'closing thread via middle channel crumb must not toggle unread');
      assert.equal(afterThread.tag, 'BUTTON', 'closing thread preserves interactive channel leaf button');
      assert.equal(afterThread.pressed, 'true');
      await clickCenter(cdp, '#pane-topbar button[data-view-action="true"]');
      await waitFor(cdp, `Boolean(document.querySelector('.swarm-channel-drawer[open]'))`, 'Chat root still opens channel drawer');
      assert.equal(await cdp.eval<string>('window.__t6346.wb.params.peek().filter'), 'unread');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(cdp, `!document.querySelector('.swarm-channel-drawer[open]')`, 'drawer closed');
      await clickCenter(cdp, curSel);
      await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && document.querySelector('${curSel}')?.getAttribute('aria-pressed') === 'false'`, 'restored leaf toggles unread off');

      assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
      assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
    });

    it('filters Chat by @mentions or unread via enlarged topbar badge toggles (task-305)', async () => {
      assert.ok(cdp);
      errors.length = 0;
      const trigSel = '#pane-topbar button[data-view-action="true"]';
      const curSel = '#pane-topbar [data-part="breadcrumb-current"]';
      const mentSel = '#pane-topbar [data-part="breadcrumb-mention-badge"]';
      const unSel = '#pane-topbar [data-part="breadcrumb-badge"]';
      const searchSel = '#pane-topbar [data-action="toggle-chat-filter"]';
      const activePillSel = '[data-part="active-filters"]:not([hidden]) [data-part="active-filter"][data-scope-id="chat"]';
      const openChatSearch = async (): Promise<void> => {
        await cdp!.eval(`window.__t6346.wb.omnibox.element.openBrowse('?', '')`);
        await waitFor(cdp!, `Boolean(document.querySelector('#workbench-omnibox[data-page-search] [data-part="popup"][data-state="open"]'))`, 'omnibox ? search open');
      };
      const feedIdsExpr = `(document.querySelector('.swarm-feed imp-feed')?.items ?? []).filter((r) => r.kind === 'message').map((r) => r.message.id).sort()`;
      const expectedMentions = ['msg-main-1', 'msg-u-root-m'];
      const expectedUnread = ['msg-main-1', 'msg-read-ment', 'msg-u-root-m', 'msg-u-root-plain'];
      const expectedAll = ['msg-legacy-gen', 'msg-main-1', 'msg-read-ment', 'msg-u-root-m', 'msg-u-root-plain', 'msg-unknown-ns'];
      const pressKey = async (key: string, code: string, vk: number, text?: string): Promise<void> => {
        await cdp!.send('Input.dispatchKeyEvent', {
          type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...(text ? {text} : {}),
        });
        if (text) {
          await cdp!.send('Input.dispatchKeyEvent', {
            type: 'char', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, text,
          });
        }
        await cdp!.send('Input.dispatchKeyEvent', {
          type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk,
        });
      };
      const measure = () => cdp!.eval<{
        topH: number; topOv: number; docOv: number; titleRight: number; searchLeft: number;
        drawerOpen: boolean; indicator: boolean; barHidden: boolean; searchOpen: boolean;
        filter: string; urlFilter: string | null; ids: string[];
        cur: { w: number; h: number; left: number; right: number; pressed: string | null; pillH: number } | null;
        ment: { tag: string; type: string | null; hidden: boolean; text: string; pressed: string | null; aria: string | null; w: number; h: number; left: number; right: number; pillW: number; pillH: number; pillShadow: string; pillBg: string; outlineW: number; focusVis: boolean; focused: boolean } | null;
        un: { tag: string; type: string | null; hidden: boolean; text: string; pressed: string | null; aria: string | null; w: number; h: number; left: number; right: number; pillW: number; pillH: number; pillShadow: string; pillBg: string; outlineW: number; focusVis: boolean; focused: boolean } | null;
      }>(`(() => {
        const top = document.querySelector('#pane-topbar .imp-wb-topbar');
        const titleR = document.querySelector('#pane-topbar [data-part="context-title"]').getBoundingClientRect();
        const rightR = document.querySelector('#pane-topbar .imp-wb-topbar-right').getBoundingClientRect();
        const searchBtn = document.querySelector('${searchSel}');
        const activePill = document.querySelector('${activePillSel}');
        const curEl = document.querySelector('${curSel}');
        const cr = curEl?.getBoundingClientRect();
        const badgeInfo = (sel) => {
          const el = document.querySelector(sel);
          if (!el) return null;
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const pill = el.querySelector('imp-badge') ?? el;
          const pr = pill.getBoundingClientRect();
          const pcs = getComputedStyle(pill);
          return {
            tag: el.tagName, type: el.getAttribute('type'), hidden: Boolean(el.hidden),
            text: el.textContent || '', pressed: el.getAttribute('aria-pressed'), aria: el.getAttribute('aria-label'),
            w: r.width, h: r.height, left: r.left, right: r.right,
            pillW: pr.width, pillH: pr.height, pillShadow: pcs.boxShadow, pillBg: pcs.backgroundColor,
            outlineW: parseFloat(cs.outlineWidth) || 0, focusVis: el.matches(':focus-visible'),
            focused: document.activeElement === el,
          };
        };
        return {
          topH: top.getBoundingClientRect().height,
          topOv: top.scrollWidth - top.clientWidth,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          titleRight: titleR.right,
          searchLeft: rightR.left,
          drawerOpen: Boolean(document.querySelector('.swarm-channel-drawer[open]')),
          indicator: !searchBtn && Boolean(activePill && activePill.getBoundingClientRect().height > 0),
          barHidden: Boolean(document.querySelector('.swarm-feed-bar')?.hidden),
          searchOpen: Boolean(document.querySelector('#workbench-omnibox[data-page-search]')),
          filter: window.__t6346.wb.params.peek().filter || '',
          urlFilter: new URLSearchParams(window.location.search).get('filter'),
          ids: ${feedIdsExpr},
          cur: curEl && cr ? {
            w: cr.width, h: cr.height, left: cr.left, right: cr.right,
            pressed: curEl.getAttribute('aria-pressed'),
            pillH: parseFloat(getComputedStyle(curEl, '::before').height) || 0,
          } : null,
          ment: badgeInfo('${mentSel}'),
          un: badgeInfo('${unSel}'),
        };
      })()`);

      try {
        await setViewport(cdp, 443, 862, true);
        await loadPage('/?seed_unread=1');
        await cdp.eval(`window.sessionStorage.setItem('t6346_seed_unread', '1');`);
        await waitFor(
          cdp,
          `document.querySelector('${mentSel}:not([hidden])')?.textContent === '@2' && document.querySelector('${unSel}:not([hidden])')?.textContent === '2'`,
          'seeded @2 and 2 breadcrumb badges visible',
        );
        await waitFrames(cdp, 2);

        const init = await measure();
        assert.equal(init.ment?.tag, 'BUTTON', '@mention badge must be a semantic <button>');
        assert.equal(init.ment?.type, 'button');
        assert.equal(init.ment?.pressed, 'false');
        assert.equal(init.un?.tag, 'BUTTON', 'unread badge must be a semantic <button>');
        assert.equal(init.un?.type, 'button');
        assert.equal(init.un?.pressed, 'false');
        assert.ok(init.ment?.aria && init.un?.aria && init.ment.aria !== init.un.aria, 'distinct badge aria-labels');
        assert.deepEqual(init.ids, expectedAll);
        assert.equal(init.indicator, false);
        await cdp.eval(`window.__t305M = document.querySelector('${mentSel}'); window.__t305U = document.querySelector('${unSel}');`);

        // 1. Tap @2 -> ?filter=mentions (only unread direct viewer mentions, no drawer/search open, 0px height jump).
        await clickCenter(cdp, mentSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'mentions' && document.querySelector('${mentSel}')?.getAttribute('aria-pressed') === 'true'`, 'tap @2 enables mentions filter');
        await waitFrames(cdp, 2);
        const onMent = await measure();
        assert.equal(onMent.urlFilter, 'mentions');
        assert.deepEqual(onMent.ids, expectedMentions);
        assert.equal(onMent.un?.pressed, 'false');
        assert.equal(onMent.cur?.pressed, 'false');
        assert.equal(onMent.drawerOpen, false);
        assert.equal(onMent.barHidden, true);
        assert.equal(onMent.searchOpen, false);
        assert.equal(onMent.indicator, true);
        assert.equal(onMent.topH, init.topH, 'zero topbar height jump on @mention toggle');
        assert.notEqual(onMent.ment?.pillShadow, init.ment?.pillShadow, 'pressed @mention pill has distinct visual ring');
        assert.equal(await cdp.eval<boolean>(`document.querySelector('${mentSel}') === window.__t305M && document.querySelector('${unSel}') === window.__t305U`), true, 'badge buttons preserve DOM identity');
        await maybeShot(cdp, 'task305_mentions_443x862');

        // 2. Switch directly from @2 to unread 2 -> ?filter=unread (all 4 unread roots, including unread thread replies).
        await clickCenter(cdp, unSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread' && document.querySelector('${unSel}')?.getAttribute('aria-pressed') === 'true'`, 'tap 2 switches to unread filter');
        await waitFrames(cdp, 2);
        const onUn = await measure();
        assert.equal(onUn.urlFilter, 'unread');
        assert.deepEqual(onUn.ids, expectedUnread);
        assert.equal(onUn.ment?.pressed, 'false');
        assert.equal(onUn.cur?.pressed, 'true');
        assert.equal(onUn.drawerOpen, false);
        assert.equal(onUn.indicator, true);
        assert.equal(onUn.topH, init.topH, 'zero topbar height jump on unread switch');
        assert.notEqual(onUn.un?.pillBg, init.un?.pillBg, 'pressed unread pill flips to solid accent');
        await maybeShot(cdp, 'task305_unread_443x862');

        // 3. Measure hit-target geometry, non-overlap, and 0px overflow at 375x812, 443x862, 1440x900 (plus hover & keyboard).
        const geom: Record<string, unknown> = {};
        for (const [w, h, coarse] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
          await setViewport(cdp, w, h, coarse);
          await waitFrames(cdp, 2);
          const g = await measure();
          assert.ok(g.cur && g.ment && g.un);
          assert.ok(g.topOv <= 0 && g.docOv <= 0 && g.topH <= 52.5, `${w}x${h} overflow/height: ${JSON.stringify(g)}`);
          assert.ok(g.un.right <= g.titleRight + 0.5 && g.titleRight <= g.searchLeft + 0.5, `${w}x${h} clipped/overlap: un.right=${g.un.right} titleRight=${g.titleRight} searchLeft=${g.searchLeft}`);
          const gapCurM = g.ment.left - g.cur.right;
          const gapMU = g.un.left - g.ment.right;
          assert.ok(gapCurM >= 2 && gapMU >= 2, `${w}x${h} non-overlapping inline gaps: cur->m=${gapCurM} m->u=${gapMU}`);
          assert.ok(g.ment.pillH >= 24 && g.ment.pillH <= 32 && g.un.pillH >= 24 && g.un.pillH <= 32 && g.ment.pillW >= 24 && g.un.pillW >= 24 && g.cur.pillH >= 28 && g.cur.pillH <= 34, `${w}x${h} pill size: curH=${g.cur.pillH} m=${g.ment.pillW}x${g.ment.pillH} u=${g.un.pillW}x${g.un.pillH}`);
          if (coarse) {
            assert.ok(g.ment.h >= 44 && g.un.h >= 44 && g.cur.h >= 44, `${w}x${h} coarse height: cur=${g.cur.h} m=${g.ment.h} u=${g.un.h}`);
            const minW = w <= 420 ? 28 : 34;
            assert.ok(g.ment.w >= minW && g.un.w >= minW, `${w}x${h} coarse width: m=${g.ment.w} u=${g.un.w}`);
          } else {
            assert.ok(g.ment.h >= 32 && g.un.h >= 32 && g.ment.w >= 30 && g.un.w >= 30, `${w}x${h} desktop hit box: m=${g.ment.w}x${g.ment.h} u=${g.un.w}x${g.un.h}`);
          }
          // Toggle off & back via @ to confirm zero topbar height jump at this viewport.
          await clickCenter(cdp, mentSel);
          await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'mentions'`, `${w}x${h} switch to mentions`);
          const gM = await measure();
          assert.equal(gM.topH, g.topH, `${w}x${h} height unchanged on switch`);
          if (w === 375) await maybeShot(cdp, 'task305_mentions_375x812');
          if (w === 1440) await maybeShot(cdp, 'task305_mentions_1440x900');
          await clickCenter(cdp, unSel);
          await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread'`, `${w}x${h} switch back to unread`);
          geom[`${w}x${h}`] = {
            topH: g.topH, cur: `${Math.round(g.cur.w)}x${Math.round(g.cur.h)}`,
            curPillH: Math.round(g.cur.pillH),
            ment: `${Math.round(g.ment.w)}x${Math.round(g.ment.h)}`,
            mentPill: `${Math.round(g.ment.pillW)}x${Math.round(g.ment.pillH)}`,
            un: `${Math.round(g.un.w)}x${Math.round(g.un.h)}`,
            unPill: `${Math.round(g.un.pillW)}x${Math.round(g.un.pillH)}`,
            gapCurM: Math.round(gapCurM), gapMU: Math.round(gapMU),
          };
        }
        // Desktop hover state on unpressed @2 (headless Linux lacks a physical pointer so also verify the
        // fine-pointer @media rule matches the live :hover pill), then re-tap active unread 2 & @2 to clear,
        // then keyboard Tab/Enter/Space.
        const preHoverShadow = (await measure()).ment!.pillShadow;
        const mPt = await cdp.eval<{ x: number; y: number }>(`(() => { const r = document.querySelector('${mentSel}').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()`);
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: mPt.x, y: mPt.y, button: 'none' });
        await waitFrames(cdp, 2);
        const hoverDiag = await cdp.eval<{ shadow: string; isHover: boolean; mq: boolean; hit: string; matchedHoverShadow: string; hasAccentHover: boolean }>(`(() => {
          const el = document.querySelector('${mentSel}');
          const pill = el?.querySelector('imp-badge');
          const r = el.getBoundingClientRect();
          const h = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          let matchedHoverShadow = '';
          let hasAccentHover = false;
          const walk = (rules, inFineHover) => {
            for (const rule of rules) {
              if (inFineHover && rule.selectorText?.includes('.imp-wb-breadcrumb-badge-btn')) {
                if (pill && pill.matches(rule.selectorText) && rule.style.boxShadow) matchedHoverShadow = rule.style.boxShadow;
                if (rule.selectorText.includes('accent') && rule.style.borderColor) hasAccentHover = true;
              }
              if (rule.media) {
                const mt = rule.media.mediaText;
                walk(rule.cssRules, inFineHover || (mt.includes('hover: hover') && mt.includes('pointer: fine')));
              } else if (rule.cssRules?.length) {
                walk(rule.cssRules, inFineHover);
              }
            }
          };
          for (const s of document.styleSheets) { try { walk(s.cssRules, false); } catch {} }
          return {
            shadow: pill ? getComputedStyle(pill).boxShadow : '',
            isHover: Boolean(el?.matches(':hover')),
            mq: matchMedia('(hover: hover) and (pointer: fine)').matches,
            hit: h ? h.tagName + ':' + (h.getAttribute('data-part') || h.className) : 'null',
            matchedHoverShadow,
            hasAccentHover,
          };
        })()`);
        assert.equal(hoverDiag.hit, 'BUTTON:breadcrumb-mention-badge', `hover hit target: ${JSON.stringify(hoverDiag)}`);
        assert.equal(hoverDiag.isHover, true, `badge button matches :hover: ${JSON.stringify(hoverDiag)}`);
        assert.ok(hoverDiag.matchedHoverShadow.length > 0 && hoverDiag.hasAccentHover, `fine-pointer hover rule matches live hovered pill: ${JSON.stringify(hoverDiag)}`);
        if (hoverDiag.mq) assert.notEqual(hoverDiag.shadow, preHoverShadow, `desktop hover updates @mention pill ring: ${JSON.stringify(hoverDiag)}`);
        // Verify pressed unread & mention pill WCAG AA contrast across dark, light, and high-contrast.
        const pressedContrast = await cdp.eval<Array<{ mode: string; min: number }>>(`(() => {
          const html = document.documentElement;
          const prev = [html.dataset.theme, html.dataset.scheme, html.dataset.contrast];
          const ctx = Object.assign(document.createElement('canvas'), { width: 1, height: 1 }).getContext('2d');
          const lum = (c) => {
            ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
            const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
            const f = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
            return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
          };
          const cr = (el) => { const s = getComputedStyle(el); const a = lum(s.color), b = lum(s.backgroundColor); return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05); };
          const pills = [document.querySelector('${mentSel} imp-badge'), document.querySelector('${unSel} imp-badge')];
          const out = [];
          for (const [th, sc, ct] of [['terminal-one-dark', 'dark', 'normal'], ['warm-paper', 'light', 'normal'], ['terminal-one-dark', 'dark', 'more'], ['warm-paper', 'light', 'more']]) {
            html.dataset.theme = th; html.dataset.scheme = sc; html.dataset.contrast = ct;
            out.push({ mode: th + '/' + sc + '/' + ct, min: Math.min(...pills.map(cr)) });
          }
          ['theme', 'scheme', 'contrast'].forEach((k, i) => { if (prev[i] === undefined) delete html.dataset[k]; else html.dataset[k] = prev[i]; });
          return out;
        })()`);
        for (const c of pressedContrast) assert.ok(c.min >= 4.5, `pressed pill contrast: ${JSON.stringify(c)}`);
        await clickCenter(cdp, unSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === ''`, 're-tap unread clears filter');
        await clickCenter(cdp, mentSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'mentions'`, 'tap @2 enables mentions before re-tap clear');
        await clickCenter(cdp, mentSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === ''`, 're-tap @2 clears mentions filter');
        const cleared = await measure();
        assert.equal(cleared.urlFilter, null);
        assert.equal(cleared.indicator, false);
        assert.deepEqual(cleared.ids, expectedAll);

        await cdp.eval(`document.querySelector('${curSel}').focus()`);
        await pressKey('Tab', 'Tab', 9);
        await waitFrames(cdp, 1);
        const mFocus = await measure();
        assert.ok(mFocus.ment?.focused && mFocus.ment.focusVis && mFocus.ment.outlineW >= 2, `mention focus-visible: ${JSON.stringify(mFocus.ment)}`);
        await pressKey('Enter', 'Enter', 13, '\r');
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'mentions' && document.querySelector('${mentSel}')?.getAttribute('aria-pressed') === 'true'`, 'Enter toggles mentions on');
        assert.equal((await measure()).ment?.focused, true, 'Enter keeps focus on @mention badge');
        await pressKey('Tab', 'Tab', 9);
        await waitFrames(cdp, 1);
        const uFocus = await measure();
        assert.ok(uFocus.un?.focused && uFocus.un.focusVis && uFocus.un.outlineW >= 2, `unread focus-visible: ${JSON.stringify(uFocus.un)}`);
        await pressKey(' ', 'Space', 32, ' ');
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread' && document.querySelector('${unSel}')?.getAttribute('aria-pressed') === 'true'`, 'Space switches to unread');
        await pressKey(' ', 'Space', 32, ' ');
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === ''`, 'Space clears unread');

        // 4. Sync with <imp-filter-box> / page-search omnibox Mentions shortcut + dark-theme 443x862 capture + sync-chip/slot 0px overflow.
        await setViewport(cdp, 443, 862, true);
        await openChatSearch();
        await waitFor(cdp, `document.querySelector('#workbench-omnibox [data-shortcut-id="mentions"] .imp-wb-page-search-chip-count')?.textContent === '2'`, 'omnibox Mentions chip shows live count 2');
        await clickCenter(cdp, '#workbench-omnibox [data-shortcut-id="mentions"]');
        await waitFor(cdp, `!document.querySelector('#workbench-omnibox[data-page-search]') && window.__t6346.wb.params.peek().filter === 'mentions' && document.querySelector('${mentSel}')?.getAttribute('aria-pressed') === 'true'`, 'omnibox Mentions chip syncs topbar @ pill');
        await cdp.eval(`document.documentElement.dataset.theme = 'terminal-one-dark'; document.documentElement.dataset.scheme = 'dark';`);
        await waitFrames(cdp, 2);
        await maybeShot(cdp, 'task305_mentions_dark_443x862');
        // Verify 0px overflow alongside search + compact sync chip + top-status pet slot + reload + feedback at 375/443.
        for (const [w, h] of [[375, 812], [443, 862]] as const) {
          await setViewport(cdp, w, h, true);
          const crowded = await cdp.eval<{ ov: number; overlap: boolean }>(`(async () => {
            const { signal } = await import('@imp/core/reactive.js');
            const { mountWorkbenchTopbar } = await import('@plugin/workbench/index.js');
            const host = document.createElement('div');
            host.style.inlineSize = '100%';
            document.body.appendChild(host);
            const ac = new AbortController();
            mountWorkbenchTopbar(host, {
              view: signal('chat'),
              breadcrumbs: signal([
                { label: 'Chat', action: { onActivate: () => {}, hasPopup: 'dialog', expanded: false, indicator: true, indicatorCount: 1, indicatorMentions: 1 } },
                {
                  label: 'main', badge: 12, mentionBadge: 3,
                  action: {
                    onActivate: () => {}, pressed: false, ariaLabel: 'main, filter unread',
                    mentionBadgeAction: { onActivate: () => {}, pressed: true, ariaLabel: '3 unread mentions, filter mentions' },
                    badgeAction: { onActivate: () => {}, pressed: false, ariaLabel: '9 other unread (12 total), filter unread' },
                  },
                },
              ]),
              slots: signal([{ id: 'swarm.agents_pet', plugin: 'swarm', region: 'top-status', order: 20, icon: 'cat', ariaLabel: 'Agents', action: { kind: 'view', viewId: 'agents' } }]),
              viewActions: signal([{ id: 'filter', icon: 'search', ariaLabel: 'Filter messages', indicator: true, onActivate: () => {} }]),
              navigateView: () => {},
              dispatcher: window.__t6346.wb.dispatcher,
              signal: ac.signal,
              sync: {
                state: {
                  sync: signal({ phase: 'live', lastSeq: 1, pendingCount: 0, visiblePendingCount: 0, conflictCount: 2, unknownCount: 0, failedCount: 0, authRequired: false, uiUpdateAvailable: false, lastSyncedAt: null, storageDegraded: false }),
                  outbox: signal([]),
                  retryNow: () => {},
                },
              },
              feedback: { enabled: signal(true), open: signal(false) },
            });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const bar = host.querySelector('.imp-wb-topbar');
            const tr = host.querySelector('[data-part="context-title"]').getBoundingClientRect();
            const rr = host.querySelector('.imp-wb-topbar-right').getBoundingClientRect();
            const res = { ov: bar.scrollWidth - bar.clientWidth, overlap: rr.left < tr.right - 0.5 };
            ac.abort();
            host.remove();
            return res;
          })()`);
          assert.ok(crowded.ov <= 0 && !crowded.overlap, `${w}x${h} crowded topbar: ${JSON.stringify(crowded)}`);
        }

        // 5. Cold deep-links /?filter=mentions & /?filter=unread + reload + thread return + count-drops-to-0 clear.
        await setViewport(cdp, 443, 862, true);
        const mentTok = await loadPage('/?filter=mentions');
        await waitFor(cdp, `document.querySelector('${mentSel}')?.getAttribute('aria-pressed') === 'true' && document.querySelector('${mentSel}')?.textContent === '@2'`, 'cold /?filter=mentions active');
        assert.deepEqual((await measure()).ids, expectedMentions);
        assert.equal((await measure()).indicator, true);
        await cdp.send('Page.reload', {});
        await waitFor(cdp, `window.__t6346?.pageToken && window.__t6346.pageToken !== ${JSON.stringify(mentTok)} && document.querySelector('${mentSel}')?.getAttribute('aria-pressed') === 'true' && JSON.stringify(${feedIdsExpr}) === ${JSON.stringify(JSON.stringify(expectedMentions))}`, 'reload preserves /?filter=mentions');
        await waitFrames(cdp, 4);

        // Open mentioned thread msg-main-1 (reads msg-u-rep-m) -> return via ancestor -> @1 remains active with msg-u-root-m.
        await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('swarm.thread.open', { threadId: 'msg-main-1' })`);
        await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '3' && document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]')`, 'mentioned thread open');
        await waitFor(cdp, `document.querySelector('#imp-wb-nav-chat [data-part="count"]')?.textContent === '@2'`, 'reading msg-main-1 decrements total mentions from @3 to @2');
        await clickCenter(cdp, '#pane-topbar [data-part="breadcrumb-ancestor"]');
        await waitFor(cdp, `window.__t6346.wb.params.peek().thread === '' && document.querySelector('${mentSel}')?.textContent === '@1' && document.querySelector('${mentSel}')?.getAttribute('aria-pressed') === 'true'`, 'return from thread restores active @1 pill');
        assert.deepEqual((await measure()).ids, ['msg-u-root-m']);
        assert.equal((await measure()).urlFilter, 'mentions');
        assert.equal((await measure()).indicator, true);

        // Mark all read while ?filter=mentions is active -> @0 stays visible & pressed alongside empty-state Clear.
        const hBeforeZero = (await measure()).topH;
        const mr1 = await cdp.eval<{ ok?: boolean }>(`window.__t6346.wb.dispatcher.dispatch('swarm.chat.mark_read')`);
        assert.equal(mr1?.ok, true, `swarm.chat.mark_read failed: ${JSON.stringify(mr1)}`);
        await waitFor(cdp, `document.querySelector('${mentSel}:not([hidden])')?.textContent === '@0' && Boolean(document.querySelector('.swarm-feed [data-action="reset-filter"]:not([hidden])'))`, '@0 pill and empty-state Clear stay visible');
        const zeroMent = await measure();
        assert.equal(zeroMent.ment?.pressed, 'true');
        assert.equal(zeroMent.un?.hidden, true);
        assert.equal(zeroMent.urlFilter, 'mentions');
        assert.equal(zeroMent.topH, hBeforeZero, 'zero topbar height jump at @0');
        assert.equal(await cdp.eval<string>(`document.querySelector('.swarm-feed .swarm-feed-state')?.description || ''`), 'No unread mentions in this channel.');
        await maybeShot(cdp, 'task305_mentions_zero_443x862');
        // Keyboard-clear active @0 -> hides pill, clears URL, restores focus to channel leaf button.
        await cdp.eval(`document.querySelector('${mentSel}').focus()`);
        await pressKey('Enter', 'Enter', 13, '\r');
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && !document.querySelector('${mentSel}:not([hidden])')`, 'Enter on @0 clears mentions filter and hides pill');
        assert.equal(await cdp.eval<boolean>(`document.activeElement === document.querySelector('${curSel}')`), true, 'clearing focused @0 restores focus to channel leaf');
        assert.deepEqual((await measure()).ids, expectedAll);
        // Also verify empty-state Clear and search Clear reset ?filter=mentions at 0 count.
        await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'mentions' })`);
        await waitFor(cdp, `document.querySelector('${mentSel}:not([hidden])')?.textContent === '@0' && Boolean(document.querySelector('.swarm-feed [data-action="reset-filter"]:not([hidden])'))`, 're-entered @0 empty state');
        await clickCenter(cdp, '.swarm-feed [data-action="reset-filter"]');
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && !document.querySelector('${mentSel}:not([hidden])')`, 'empty-state Clear clears @0 filter');
        await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'mentions' })`);
        await waitFor(cdp, `document.querySelector('${mentSel}:not([hidden])')?.textContent === '@0'`, 're-entered @0 for search Clear');
        await openChatSearch();
        await waitFor(cdp, `Boolean(document.querySelector('#workbench-omnibox [data-action="clear-page-filters"]'))`, 'search Clear visible for @0');
        await cdp.eval(`document.querySelector('#workbench-omnibox [data-action="clear-page-filters"]')?.scrollIntoView({ inline: 'nearest', block: 'nearest' })`);
        await waitFrames(cdp, 1);
        await clickCenter(cdp, '#workbench-omnibox [data-action="clear-page-filters"]');
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && !document.querySelector('${mentSel}:not([hidden])') && !document.querySelector('#workbench-omnibox[data-page-search]')`, 'search Clear clears @0 filter');

        // Cold /?filter=unread + reload + browser Back from thread view.
        const unTok = await loadPage('/?filter=unread');
        await waitFor(cdp, `document.querySelector('${unSel}')?.getAttribute('aria-pressed') === 'true' && document.querySelector('${unSel}')?.textContent === '2'`, 'cold /?filter=unread active');
        assert.deepEqual((await measure()).ids, expectedUnread);
        await cdp.send('Page.reload', {});
        await waitFor(cdp, `window.__t6346?.pageToken && window.__t6346.pageToken !== ${JSON.stringify(unTok)} && document.querySelector('${unSel}')?.getAttribute('aria-pressed') === 'true' && JSON.stringify(${feedIdsExpr}) === ${JSON.stringify(JSON.stringify(expectedUnread))}`, 'reload preserves /?filter=unread');
        await waitFrames(cdp, 4);
        await cdp.eval(`window.__t6346.wb.dispatcher.dispatch('swarm.thread.open', { threadId: 'msg-read-ment' })`);
        await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '3' && document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]')`, 'unread thread open');
        await cdp.eval(`window.history.back()`);
        await waitFor(cdp, `window.__t6346.wb.params.peek().thread === '' && window.__t6346.wb.params.peek().filter === 'unread' && document.querySelector('${unSel}')?.getAttribute('aria-pressed') === 'true'`, 'browser Back preserves active unread filter');

        // 6. Single-channel root (depth 1): @2 and 2 are independent toggle buttons that never open the channel drawer.
        await loadPage('/?seed_show=0');
        await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset.depth === '1' && document.querySelector('${mentSel}:not([hidden])')?.textContent === '@2' && document.querySelector('${unSel}:not([hidden])')?.textContent === '2'`, 'single-channel root badges visible');
        const soloInit = await measure();
        assert.ok(soloInit.cur && soloInit.ment && soloInit.un);
        assert.ok(soloInit.ment.left - soloInit.cur.right >= 2 && soloInit.un.left - soloInit.ment.right >= 2, 'single-channel root badges do not overlap Chat drawer trigger');
        await clickCenter(cdp, mentSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'mentions' && document.querySelector('${mentSel}')?.getAttribute('aria-pressed') === 'true'`, 'single-channel @2 toggles mentions');
        assert.equal((await measure()).drawerOpen, false, 'single-channel @2 must not open drawer');
        assert.deepEqual((await measure()).ids, expectedMentions);
        await maybeShot(cdp, 'task305_solo_mentions_443x862');
        await clickCenter(cdp, unSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === 'unread' && document.querySelector('${unSel}')?.getAttribute('aria-pressed') === 'true'`, 'single-channel 2 switches to unread');
        assert.equal((await measure()).drawerOpen, false, 'single-channel 2 must not open drawer');
        assert.deepEqual((await measure()).ids, expectedUnread);
        const mr2 = await cdp.eval<{ ok?: boolean }>(`window.__t6346.wb.dispatcher.dispatch('swarm.chat.mark_read')`);
        assert.equal(mr2?.ok, true, `single-channel swarm.chat.mark_read failed: ${JSON.stringify(mr2)}`);
        await waitFor(cdp, `document.querySelector('${unSel}:not([hidden])')?.textContent === '0' && document.querySelector('${unSel}')?.getAttribute('aria-pressed') === 'true'`, 'single-channel active unread stays visible as 0');
        await clickCenter(cdp, unSel);
        await waitFor(cdp, `window.__t6346.wb.params.peek().filter === '' && !document.querySelector('${unSel}:not([hidden])')`, 'single-channel 0 tap clears unread filter');
        assert.equal((await measure()).drawerOpen, false);
        await clickCenter(cdp, trigSel);
        await waitFor(cdp, `Boolean(document.querySelector('.swarm-channel-drawer[open]'))`, 'single-channel Chat root still opens drawer');
        await pressKey('Escape', 'Escape', 27);
        await waitFor(cdp, `!document.querySelector('.swarm-channel-drawer[open]')`, 'single-channel drawer closed');

        assert.ok(Object.keys(geom).length === 3);
        console.log('task-305 geometry:', JSON.stringify(geom));
        assert.deepEqual(await cdp.eval<string[]>('window.__t6346.widgetErrors'), []);
        assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join('; ')}`);
      } finally {
        await cdp.eval(`window.sessionStorage.removeItem('t6346_seed_unread');`).catch(() => {});
      }
    });
  },
);
