/**
 * Headless Chrome CDP verification for Chat Thread anti-hang Slice A (UI):
 *  - Inline permission approval card (standing @lead fallback + thread-linked),
 *    textContent escaping, live countdown tick with preserved DOM identity,
 *    pending/disabled state, error retry, and exact Allow once / Deny RPC dispatch.
 *  - Inline 90s turn-stall banner (suppressed behind permission card, shown at >= 90s
 *    or on imp-turn-stall) with working Cancel and Retry controls.
 *  - Thread drawer bottom scroll clearance above the floating omnibox verified via
 *    document.elementsFromPoint at --imp-reserve-bottom 0px, 60px, and 104px, plus
 *    [data-omnibox-docked] floor skip and zero double-padding.
 *  - Zero console/page/HTTP errors and zero horizontal overflow across 1440x900 and
 *    390x844 in both dark and light schemes.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const SWARM_DIST_DIR = join(SWARM_UI_DIR, 'dist');
const REPO_ROOT = resolve(SWARM_UI_DIR, '../../..');
const PERM_UI_DIR = resolve(REPO_ROOT, 'packages', 'permissions', 'ui');
const PERM_DIST_DIR = join(PERM_UI_DIR, 'dist');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const SHOTS_DIR = process.env['IMP_SHOTS_DIR']?.trim() || '';

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MH = MANIFEST.asset_manifest_hash;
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
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/${MH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/`,
    '@plugin/permissions/': `${origin}/plugin-assets/permissions/`,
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
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

function buildHtml(origin: string): string {
  const uiBase = `${origin}/assets/${MH}/ui`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const swCss = ['feed.css', 'thread.css', 'activity_preview.css', 'provenance.css', 'reactions.css', 'agents_pet.css', 'agents.css']
    .map((c) => `  <link rel="stylesheet" href="${origin}/plugin-assets/swarm/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-contrast="normal" data-motion="reduce" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Swarm Thread Anti-Hang CDP</title>
  <link rel="icon" href="data:,">
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${swCss}
  <link rel="stylesheet" href="${origin}/plugin-assets/permissions/permissions.css">
  <style>
    html, body { margin: 0; padding: 0; block-size: 100%; background: var(--imp-surface-1); color: var(--imp-fg); font-family: var(--imp-font-sans); overflow: hidden; }
    #shell {
      display: grid;
      grid-template-rows: 40px minmax(0, 1fr) auto;
      grid-template-columns: minmax(0, 1fr);
      inline-size: 100%;
      block-size: 100%;
      position: relative;
      overflow: hidden;
    }
    #topbar {
      grid-row: 1;
      display: flex;
      align-items: center;
      padding-inline: var(--imp-space-4);
      border-block-end: var(--imp-border-width) solid var(--imp-border);
      background: var(--imp-surface-1);
      font-size: var(--imp-fs-sm);
      font-weight: var(--imp-fw-semibold);
    }
    #main {
      grid-row: 2;
      grid-column: 1;
      display: flex;
      min-inline-size: 0;
      min-block-size: 0;
      block-size: 100%;
      overflow: hidden;
    }
    #feed-stub {
      flex: 1 1 auto;
      min-inline-size: 0;
      padding: var(--imp-space-4);
      color: var(--imp-fg-muted);
      font-size: var(--imp-fs-sm);
      background: var(--imp-surface-2);
    }
    #thread-slot {
      flex: none;
      block-size: 100%;
      min-inline-size: 0;
      min-block-size: 0;
    }
    #pane-bottombar {
      grid-row: 3;
      grid-column: 1;
      display: flex;
      justify-content: center;
      padding: var(--imp-space-1) var(--imp-space-3) var(--imp-space-3);
      background: var(--imp-surface-1);
      border-block-start: var(--imp-border-width) solid var(--imp-border);
      box-sizing: border-box;
    }
    #floating-omnibox {
      display: flex;
      align-items: center;
      justify-content: space-between;
      inline-size: min(980px, 100%);
      block-size: 44px;
      padding-inline: var(--imp-space-3);
      border: var(--imp-border-width) solid var(--imp-accent);
      border-radius: var(--imp-radius-md);
      background: var(--imp-surface-overlay);
      box-shadow: var(--imp-shadow-2);
      color: var(--imp-fg-muted);
      font-size: var(--imp-fs-sm);
      box-sizing: border-box;
      pointer-events: auto;
    }
    /* Mirror desktop floating omnibox overlapping the left edge of the 360px Thread drawer. */
    @media (width > 768px) {
      #shell:not([data-omnibox-docked]) > #pane-bottombar {
        grid-row: 2;
        align-self: end;
        z-index: var(--imp-z-float);
        background: transparent;
        border-block-start: 0;
        pointer-events: none;
      }
    }
    @media (width <= 768px) {
      #feed-stub { display: none; }
      #thread-slot { flex: 1 1 auto; inline-size: 100%; }
    }
  </style>
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <div id="shell" data-widget="workbench.shell" data-has-rail-start>
    <div id="topbar">Chat · #main</div>
    <div id="main" data-slot="main">
      <div id="feed-stub">#main — 10 replies</div>
      <div id="thread-slot"></div>
    </div>
    <div id="pane-bottombar" data-slot="bottombar">
      <div id="floating-omnibox" data-testid="floating-omnibox"><span>Reply in thread…</span><span>↑</span></div>
    </div>
  </div>
</body>
</html>`;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (p: Record<string, unknown>) => void): void;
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

describe('Swarm Chat Thread inline permission card, 90s stall banner & omnibox clearance CDP', { skip: SKIP }, () => {
  let srv: Server | undefined;
  let origin = '';
  let chr: ChildProcess | undefined;
  let tmpDir = '';
  let cdp!: Cdp;
  const errors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', {
      expression: `(async () => {\n${body}\n})()`,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const setVp = async (width: number, height: number, mobile: boolean, scheme: 'light' | 'dark'): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await ev(`
      const h = document.documentElement;
      h.dataset.scheme = ${JSON.stringify(scheme)};
      h.dataset.theme = ${JSON.stringify(scheme === 'dark' ? 'terminal-one-dark' : 'default')};
      h.style.colorScheme = ${JSON.stringify(scheme)};
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => setTimeout(r, 40));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOTS_DIR, `${name}.png`), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

  const checkOverflow = async (): Promise<Record<string, number>> => ev(`
    const out = {};
    for (const sel of ['html', '.swarm-thread', '.swarm-thread-prompts', '.swarm-thread-perm', '.swarm-thread-stall']) {
      const el = document.querySelector(sel);
      if (el && !el.hidden) out[sel] = Math.max(0, el.scrollWidth - el.clientWidth);
    }
    return out;
  `);

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(buildHtml(origin));
        return;
      }
      let fp: string | null = null;
      if (u.startsWith(`/assets/${MH}/`)) {
        fp = resolveUiAsset(u.slice(`/assets/${MH}/`.length));
      } else if (u.startsWith('/plugin-assets/swarm/')) {
        const rel = u.slice('/plugin-assets/swarm/'.length);
        const cand = resolve(SWARM_DIST_DIR, rel);
        if (cand.startsWith(`${SWARM_DIST_DIR}/`) && existsSync(cand)) fp = cand;
      } else if (u.startsWith('/plugin-assets/permissions/')) {
        const rel = u.slice('/plugin-assets/permissions/'.length);
        const base = rel.endsWith('.css') ? PERM_UI_DIR : PERM_DIST_DIR;
        const cand = resolve(base, rel);
        if (cand.startsWith(`${base}/`) && existsSync(cand)) fp = cand;
      }
      if (fp && existsSync(fp)) {
        res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
        res.end(readFileSync(fp));
        return;
      }
      errors.push(`http404: ${u}`);
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => srv!.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-sw-thread-prompts-cdp-'));
    chr = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-first-run', `--user-data-dir=${tmpDir}`, '--remote-debugging-port=0', 'about:blank'],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const proc = chr;
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 15_000);
      proc.once('error', (err) => { clearTimeout(t); rej(err); });
      proc.once('exit', (code, sig) => { clearTimeout(t); rej(new Error(`Chrome exited early (${code ?? sig}): ${buf}`)); });
      proc.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(t); res(m[1]); }
      });
    });
    const list = (await (await fetch(`http://127.0.0.1:${new URL(wsUrl).port}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
    const pageWs = list.find((x) => x.type === 'page')?.webSocketDebuggerUrl;
    assert.ok(pageWs, 'Chrome page WS URL missing');
    cdp = await openCdp(pageWs);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && typeof r.status === 'number' && r.status >= 400) errors.push(`http${r.status}: ${r.url}`);
    });

    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: `${origin}/?view=chat&thread=th-root` });
    await ev(`
      const end = Date.now() + 8000;
      while (Date.now() < end && !document.getElementById('thread-slot')) await new Promise((r) => setTimeout(r, 20));
    `);
  });

  after(async () => {
    cdp?.close();
    try {
      await stopChromeAndCleanProfile(chr, tmpDir);
    } finally {
      if (srv) await new Promise<void>((r) => srv!.close(() => r()));
    }
  });

  it('renders inline permission card, dispatches Allow once/Deny, shows 90s stall banner + Cancel/Retry, and clears floating omnibox', async () => {
    await setVp(1440, 900, false, 'dark');

    // Mount real swarm.thread widget inside #shell[data-widget="workbench.shell"].
    await ev(`
      const [reactive, dispatch, widgets, theme, swarm, permissions] = await Promise.all([
        import('@imp/core/reactive.js'),
        import('@imp/core/dispatch.js'),
        import('@imp/core/widgets.js'),
        import('@imp/theme'),
        import('@plugin/swarm/index.js'),
        import('@plugin/permissions/index.js'),
      ]);
      permissions.registerPermissionsUi(document);
      const base = Date.now();
      let clockOffset = 0;
      const now = () => Date.now() + clockOffset;

      const mkMsg = (id, author, seq, text, replyTo = null) => ({
        id, tags: ['message'], owner: author,
        body: { body: text, author, channel: 'main', created_at: base - (20 - seq) * 30_000, seq, ...(replyTo ? { thread_id: 'th-root', reply_to: replyTo } : {}) },
        version: 1, created_at: base - (20 - seq) * 30_000, updated_at: base - (20 - seq) * 30_000, deleted: false,
      });
      const msgs = [
        mkMsg('th-root', 'human:user', 1, 'Can you help me set up a server to host imp state?'),
      ];
      const edges = [];
      for (let i = 2; i <= 9; i++) {
        const id = 'rep-' + i;
        const who = i % 2 === 0 ? 'agent:lead' : 'human:user';
        msgs.push(mkMsg(id, who, i, 'Thread message #' + i + ': checking deployment topology, region preferences, persistent disk sizing, and backup cadence.', 'th-root'));
        edges.push({ src: id, dst: 'node:th-root', kind: 'replies_to' });
      }
      msgs.push(mkMsg(
        'rep-10', 'agent:lead', 10,
        'A few quick questions so we tailor the setup properly:\\n\\n1. **Scope:** Do you want the box to run the live Store daemon or act as a remote backup target?\\n2. **Details:** Preferred region/zone and instance size (e.g., small vs. medium with a persistent disk)?\\n3. **Access & security:** How do you want to reach your machines—Tailscale, SSH, or private VPN?',
        'th-root',
      ));
      edges.push({ src: 'rep-10', dst: 'node:th-root', kind: 'replies_to' });

      const mkLead = (meta) => ({
        id: 'agent:lead', tags: ['actor', 'agent', 'standing'], owner: 'agent:lead',
        body: { principal: 'agent:lead', handle: 'lead', status: 'running', last_heartbeat_ms: now(), meta },
        version: 1, updated_at: now(), deleted: false,
      });

      const mkPerm = (id, cmd, extra = {}, withSession = true) => ({
        id,
        tags: ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:pending', 'attention:decision'],
        owner: 'agent:agents',
        version: 2,
        updated_at: now(),
        deleted: false,
        body: {
          inbox_kind: 'decision_request',
          blocked_kind: 'tool_access_request',
          status: 'pending',
          decision_status: 'open',
          title: 'Run shell command',
          agent_id: 'lead',
          principal: 'agent:agents',
          requested_by: 'agent:agents',
          origin: 'agent:acp',
          session_id: 'sess-lead-1',
          created_at_ms: now() - 5_000,
          deadline_ms: now() + 55_000,
          payload: { kind: 'permission', tool_name: 'run_shell_command', door: withSession ? 'two_way' : 'one_way', input_preview: { command: cmd } },
          decision_packet: {
            headline: 'Run shell command',
            context: 'Requested permission to run shell command.',
            options: [
              { id: 'allow_once', label: 'Allow once', door: 'one_way' },
              ...(withSession ? [{ id: 'always_allow', label: 'Always allow', summary: 'Approve for the rest of this session.', door: 'two_way' }] : []),
              { id: 'deny', label: 'Deny', door: 'two_way' },
            ],
          },
          ...extra,
        },
      });

      const nodesSig = reactive.signal([
        ...msgs,
        mkLead({ active_turn: true, active_phase: 'thinking', active_thread: 'th-root', active_turn_started_ms: now() - 95_000, session_id: 'sess-lead-1' }),
        // Unbound standing @lead prompt (no thread_id, no task_id) + excluded noise.
        mkPerm('inb-1', 'which imp gcloud'),
        mkPerm('inb-fw', 'rm -rf /', { agent_id: 'lead-flywheel' }),
        mkPerm('inb-other-task', 'cat secret', { task_id: 'task-other' }),
      ]);
      const edgesSig = reactive.signal(edges);
      const syncSig = reactive.signal({
        storeId: 'default', phase: 'live', lastSeq: 10, storeEpoch: 1,
        pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, authRequired: false,
      });
      const locals = new Map();
      const urlMap = new Map();
      const mutatedTxs = [];
      const state = {
        sync: syncSig,
        self: reactive.signal({ id: 'human:user', handle: 'user' }),
        outbox: reactive.signal([]),
        async mutate(tx) {
          mutatedTxs.push(tx);
          return { ok: true, head_seq: 11 };
        },
        query(spec) {
          return reactive.computed(() => {
            const items = nodesSig.value.filter((n) => {
              if (n.deleted) return false;
              if (spec.tags && !spec.tags.every((t) => n.tags.includes(t))) return false;
              if (spec.anyTags && !spec.anyTags.some((t) => n.tags.includes(t))) return false;
              return true;
            });
            return { items, completeness: 'complete', hasMore: false, nextCursor: null };
          });
        },
        node(id) { return reactive.computed(() => nodesSig.value.find((n) => n.id === id) ?? null); },
        local(scope, key, fb) {
          if (scope === 'url') {
            if (!urlMap.has(key)) urlMap.set(key, reactive.signal(new URLSearchParams(location.search).get(key) ?? (fb ?? '')));
            return urlMap.get(key);
          }
          const k = scope + ':' + key;
          if (!locals.has(k)) locals.set(k, reactive.signal(fb));
          return locals.get(k);
        },
      };

      const rpcCalls = [];
      let nextHandler = null;
      const fetchFn = async (url, init) => {
        const body = init?.body ? JSON.parse(String(init.body)) : null;
        rpcCalls.push({ url: String(url), method: init?.method ?? 'GET', body });
        if (nextHandler) { const h = nextHandler; nextHandler = null; return h(url, body); }
        return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'content-type': 'application/json' } });
      };

      const dispatcher = dispatch.createDispatcher();
      const registry = widgets.createWidgetRegistry({ state, theme: reactive.signal(theme.resolveTheme()), dispatcher, allowFirstParty: true });
      swarm.registerSwarmWidgets(registry, {
        getEdges: () => edgesSig.value,
        fetchFn,
        now,
        getViewerUserName: () => 'user',
      });
      const ac = new AbortController();
      await registry.mount({
        kind: 'swarm.thread',
        paneId: 'thread',
        root: document.getElementById('thread-slot'),
        signal: ac.signal,
        params: { view: 'chat', thread: 'th-root' },
      });

      const settle = async (ms = 60) => {
        await new Promise((r) => setTimeout(r, ms));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      };
      const end = Date.now() + 8000;
      while (Date.now() < end && !document.querySelector('[data-part="thread-permission-card"]')) await settle(40);
      await settle(120);

      window.__tp = {
        msgs, mkLead, mkPerm, nodesSig, rpcCalls, mutatedTxs, settle, now,
        setNextHandler: (fn) => { nextHandler = fn; },
        setClockOffset: (ms) => { clockOffset = ms; },
        destroy: () => ac.abort(),
      };
    `);

    // 1. Verify inline permission card, exclusion of noise, stall suppression, button non-occlusion, and live countdown tick.
    const permInfo = await ev<{
      count: number;
      ids: string[];
      title: string;
      cmd: string;
      timer1: string;
      timer2: string;
      sameBtn: boolean;
      buttons: Array<{ action: string; optionId: string; text: string; occluded: boolean }>;
      stallHidden: boolean;
      feedLogPadB: number;
      omniOverlapsThreadX: boolean;
    }>(`
      const cards = [...document.querySelectorAll('[data-part="thread-permission-card"]')];
      const card = cards[0];
      const omni = document.getElementById('floating-omnibox');
      const or = omni.getBoundingClientRect();
      const tr = document.querySelector('.swarm-thread').getBoundingClientRect();
      const timerEl = card.querySelector('[data-part="thread-permission-timer"]');
      const timer1 = timerEl.textContent.trim();
      const allowBtn = card.querySelector('[data-action="allow-once"]');
      const buttons = [...card.querySelectorAll('imp-button')].map((b) => {
        const r = b.getBoundingClientRect();
        const hits = document.elementsFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return {
          action: b.dataset.action,
          optionId: b.dataset.optionId,
          text: b.textContent.trim(),
          occluded: hits.some((h) => h === omni || omni.contains(h)) || r.bottom >= or.top,
        };
      });
      await new Promise((r) => setTimeout(r, 1150));
      const timer2 = timerEl.textContent.trim();
      const sameBtn = card.querySelector('[data-action="allow-once"]') === allowBtn;
      const log = document.querySelector('.swarm-thread .imp-feed-log');
      return {
        count: cards.length,
        ids: cards.map((c) => c.dataset.inboxId),
        title: card.querySelector('[data-part="thread-permission-title"]').textContent.trim(),
        cmd: card.querySelector('[data-part="thread-permission-command"]').textContent.trim(),
        timer1,
        timer2,
        sameBtn,
        buttons,
        stallHidden: document.querySelector('[data-part="thread-stall-banner"]').hidden,
        feedLogPadB: parseFloat(getComputedStyle(log).paddingBlockEnd),
        omniOverlapsThreadX: or.right > tr.left + 40,
      };
    `);
    assert.equal(permInfo.count, 1);
    assert.deepEqual(permInfo.ids, ['inb-1']);
    assert.equal(permInfo.title, 'lead · shell');
    assert.equal(permInfo.cmd, 'which imp gcloud');
    assert.match(permInfo.timer1, /^\d+s left$/);
    assert.notEqual(permInfo.timer2, permInfo.timer1, 'countdown timer must tick live');
    assert.equal(permInfo.sameBtn, true, 'timer tick must preserve button DOM identity');
    assert.equal(permInfo.omniOverlapsThreadX, true, 'floating omnibox must horizontally overlap thread drawer');
    assert.deepEqual(permInfo.buttons, [
      { action: 'allow-once', optionId: 'allow_once', text: 'Allow', occluded: false },
      { action: 'deny', optionId: 'deny', text: 'Deny', occluded: false },
    ]);
    assert.equal(permInfo.stallHidden, true, 'implicit 90s stall banner stays suppressed while permission card is shown');
    assert.ok(permInfo.feedLogPadB <= 12, `expected no double-padding on imp-feed-log, got ${permInfo.feedLogPadB}px`);

    // Capture permission card screenshots + overflow across 1440x900 & 390x844 dark/light.
    for (const [w, h, mob, scheme] of [
      [1440, 900, false, 'dark'],
      [1440, 900, false, 'light'],
      [390, 844, true, 'dark'],
      [390, 844, true, 'light'],
    ] as const) {
      await setVp(w, h, mob, scheme);
      const ov = await checkOverflow();
      for (const [sel, px] of Object.entries(ov)) assert.equal(px, 0, `${w}x${h} ${scheme} perm overflow on ${sel}: ${px}px`);
      if (mob) {
        const barCheck = await ev<{
          hiddenWhenVisible: boolean;
          promptsHiddenWhenVisible: boolean;
          srOutsidePrompts: boolean;
          srUnhidden: boolean;
          srDisplay: string;
          srRole: string | null;
          srLive: string | null;
          srText: string;
          shownWhenScrolledAway: boolean;
          hiddenAfterReturn: boolean;
          small: Array<{ action: string; w: number; h: number }>;
          smallBar: Array<{ action: string; w: number; h: number }>;
          barBtnCount: number;
          scrolledFeedLogPadB: number;
        }>(`
          const T = window.__tp;
          const promptsEl = document.querySelector('.swarm-thread-prompts');
          const bar = document.querySelector('.swarm-thread-prompts [data-part="approval-bar"]');
          const sr = document.querySelector('.swarm-thread > .stp-sr');
          const card = document.querySelector('.swarm-thread-perm');
          const sc = document.querySelector('.swarm-thread .imp-feed-scroll');
          const log = document.querySelector('.swarm-thread .imp-feed-log');
          card.scrollIntoView({ block: 'nearest' });
          await T.settle(60);
          const hiddenWhenVisible = Boolean(bar?.hidden);
          const promptsHiddenWhenVisible = Boolean(promptsEl?.hidden);
          const srOutsidePrompts = Boolean(sr && promptsEl && !promptsEl.contains(sr));
          const srUnhidden = Boolean(sr && !sr.hidden && !sr.closest('[hidden]'));
          const srDisplay = sr ? getComputedStyle(sr).display : 'missing';
          const srRole = sr?.getAttribute('role') ?? null;
          const srLive = sr?.getAttribute('aria-live') ?? null;
          const srText = sr?.textContent?.trim() ?? '';
          const small = [...document.querySelectorAll('.swarm-thread-perm imp-button:not([hidden]), .swarm-thread-perm .stp-sc-tog:not([hidden])')].map((b) => {
            const r = b.getBoundingClientRect();
            return { action: b.dataset.action || '', w: Math.round(r.width), h: Math.round(r.height) };
          }).filter((x) => x.w < 44 || x.h < 44);
          // Push inline card below the scroll viewport -> sticky bar must reappear with >= 44x44 targets & no double-padding.
          const spacer = document.createElement('div');
          spacer.style.blockSize = '1200px';
          log.prepend(spacer);
          await T.settle(30);
          sc.scrollTop = 0;
          await T.settle(80);
          const shownWhenScrolledAway = Boolean(bar && !bar.hidden && !bar.closest('[hidden]'));
          const scrolledFeedLogPadB = parseFloat(getComputedStyle(log).paddingBlockEnd);
          const barBtns = [...document.querySelectorAll('.swarm-approval-bar imp-button:not([hidden])')];
          const smallBar = barBtns.map((b) => {
            const r = b.getBoundingClientRect();
            return { action: b.dataset.action || '', w: Math.round(r.width), h: Math.round(r.height) };
          }).filter((x) => x.w < 44 || x.h < 44);
          spacer.remove();
          card.scrollIntoView({ block: 'nearest' });
          await T.settle(80);
          return {
            hiddenWhenVisible, promptsHiddenWhenVisible,
            srOutsidePrompts, srUnhidden, srDisplay, srRole, srLive, srText,
            shownWhenScrolledAway, hiddenAfterReturn: Boolean(bar?.hidden),
            small, smallBar, barBtnCount: barBtns.length, scrolledFeedLogPadB,
          };
        `);
        assert.equal(barCheck.hiddenWhenVisible, true, `${w}x${h} ${scheme} sticky bar auto-hides while inline card is visible`);
        assert.equal(barCheck.promptsHiddenWhenVisible, true, `${w}x${h} ${scheme} .swarm-thread-prompts hides while inline card is visible`);
        assert.equal(barCheck.srOutsidePrompts, true, `${w}x${h} ${scheme} .stp-sr must live outside auto-hidden .swarm-thread-prompts`);
        assert.equal(barCheck.srUnhidden, true, `${w}x${h} ${scheme} .stp-sr must stay unhidden when .swarm-thread-prompts[hidden]`);
        assert.notEqual(barCheck.srDisplay, 'none', `${w}x${h} ${scheme} .stp-sr must not be display:none`);
        assert.equal(barCheck.srRole, 'status');
        assert.equal(barCheck.srLive, 'polite');
        assert.equal(barCheck.srText, 'lead · shell which imp gcloud');
        assert.equal(barCheck.shownWhenScrolledAway, true, `${w}x${h} ${scheme} sticky bar reappears when inline card scrolls away`);
        assert.equal(barCheck.hiddenAfterReturn, true, `${w}x${h} ${scheme} sticky bar re-hides when inline card returns`);
        assert.ok(barCheck.barBtnCount >= 3, `${w}x${h} ${scheme} expected Review/Allow/Deny on revealed sticky bar`);
        assert.ok(barCheck.scrolledFeedLogPadB <= 12, `${w}x${h} ${scheme} no double-padding while sticky bar shown (${barCheck.scrolledFeedLogPadB}px)`);
        assert.deepEqual(barCheck.small, [], `${w}x${h} ${scheme} approval card hit targets < 44px`);
        assert.deepEqual(barCheck.smallBar, [], `${w}x${h} ${scheme} approval bar hit targets < 44px`);
      }
      await shot(`${w}x${h}_${scheme}_perm`);
    }

    // 1b. Calm v2 `once ▾` expands 3 flat borderless What/Where/When rows, updates CTA to `Allow & save`,
    //     and resets cleanly back to `Allow` when `once` is re-selected.
    await setVp(390, 844, true, 'dark');
    const scopeInfo = await ev<{
      initialTog: string;
      initialHidden: boolean;
      rows: string[];
      widenedTog: string;
      widenedAllow: string;
      smallOpts: Array<{ v: string; w: number; h: number }>;
      badPaintedOpts: Array<{ v: string; ph: number }>;
      overlaps: string[];
      panelH: number;
      resetTog: string;
      resetAllow: string;
    }>(`
      const T = window.__tp;
      const card = document.querySelector('[data-part="thread-permission-card"]');
      const tog = card.querySelector('[data-action="toggle-scope"]');
      const panel = card.querySelector('[data-part="permission-scope-panel"]');
      const allow = card.querySelector('[data-action="allow-once"]');
      const initialTog = tog.textContent.trim();
      const initialHidden = panel.hidden;
      tog.click();
      card.querySelector('[data-scope-axis="what"][data-value="two_way"]').click();
      card.querySelector('[data-scope-axis="where"][data-value="everywhere"]').click();
      card.querySelector('[data-scope-axis="when"][data-value="always"]').click();
      await T.settle(20);
      const rows = [...panel.querySelectorAll('.stp-sc-lbl')].map((e) => e.textContent.trim());
      const widenedTog = tog.textContent.trim();
      const widenedAllow = allow.textContent.trim();
      const optEls = [...panel.querySelectorAll('.stp-sc-opt')];
      const smallOpts = optEls.map((b) => {
        const r = b.getBoundingClientRect();
        return { v: b.dataset.value || '', w: Math.round(r.width), h: Math.round(r.height) };
      }).filter((x) => x.w < 44 || x.h < 44);
      const badPaintedOpts = optEls.map((b) => {
        const r = b.getBoundingClientRect(), cs = getComputedStyle(b);
        return { v: b.dataset.value || '', ph: Math.round(r.height - parseFloat(cs.borderTopWidth) - parseFloat(cs.borderBottomWidth)) };
      }).filter((x) => x.ph < 24 || x.ph > 30);
      const hits = [...card.querySelectorAll('imp-button:not([hidden]), .stp-sc-tog:not([hidden]), .stp-sc-opt')].map((el) => ({
        id: el.dataset.action || (el.dataset.scopeAxis + ':' + el.dataset.value), r: el.getBoundingClientRect(),
      }));
      const overlaps = [];
      for (let i = 0; i < hits.length; i++) for (let j = i + 1; j < hits.length; j++) {
        const a = hits[i].r, b = hits[j].r;
        if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5) {
          overlaps.push(hits[i].id + '/' + hits[j].id);
        }
      }
      return { initialTog, initialHidden, rows, widenedTog, widenedAllow, smallOpts, badPaintedOpts, overlaps, panelH: Math.round(panel.getBoundingClientRect().height), resetTog: '', resetAllow: '' };
    `);
    assert.equal(scopeInfo.initialTog, 'once ▾');
    assert.equal(scopeInfo.initialHidden, true);
    assert.deepEqual(scopeInfo.rows, ['What', 'Where', 'When']);
    assert.equal(scopeInfo.widenedTog, 'two-way · everywhere · always ▴');
    assert.equal(scopeInfo.widenedAllow, 'Allow & save');
    assert.deepEqual(scopeInfo.smallOpts, [], 'mobile scope option hit targets < 44px');
    assert.deepEqual(scopeInfo.badPaintedOpts, [], 'mobile scope option painted chips must stay 24..30px');
    assert.deepEqual(scopeInfo.overlaps, [], 'expanded card hit targets must not overlap');
    assert.ok(scopeInfo.panelH <= 140, `expected compact 3-row scope drawer <= 140px, got ${scopeInfo.panelH}px`);
    const expOv = await checkOverflow();
    for (const [sel, px] of Object.entries(expOv)) assert.equal(px, 0, `390x844 expanded scope overflow on ${sel}: ${px}px`);
    await shot('390x844_dark_perm_expanded');
    const scopeReset = await ev<{ tog: string; allow: string; hidden: boolean }>(`
      const T = window.__tp;
      const card = document.querySelector('[data-part="thread-permission-card"]');
      card.querySelector('[data-scope-axis="when"][data-value="once"]').click();
      card.querySelector('[data-action="toggle-scope"]').click();
      await T.settle(20);
      return {
        tog: card.querySelector('[data-action="toggle-scope"]').textContent.trim(),
        allow: card.querySelector('[data-action="allow-once"]').textContent.trim(),
        hidden: card.querySelector('[data-part="permission-scope-panel"]').hidden,
      };
    `);
    assert.deepEqual(scopeReset, { tog: 'once ▾', allow: 'Allow', hidden: true });

    // 2. Click Allow once (verify pending/disabled + double-click guard + exact RPC + instant removal).
    await setVp(1440, 900, false, 'dark');
    const allowRes = await ev<{
      pendingAttr: string | undefined;
      allDisabled: boolean;
      pendingText: string;
      calls: Array<{ url: string; method: string; body: Record<string, unknown> }>;
      remainingCards: number;
    }>(`
      const T = window.__tp;
      T.rpcCalls.length = 0;
      let release;
      T.setNextHandler(() => new Promise((r) => { release = r; }));
      const card = document.querySelector('[data-part="thread-permission-card"]');
      const btn = card.querySelector('[data-action="allow-once"]');
      btn.click();
      btn.click();
      await T.settle(20);
      const pendingAttr = card.dataset.pending;
      const allDisabled = [...card.querySelectorAll('imp-button')].every((b) => b.disabled);
      const pendingText = btn.textContent.trim();
      release(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      await T.settle(40);
      return {
        pendingAttr,
        allDisabled,
        pendingText,
        calls: [...T.rpcCalls],
        remainingCards: document.querySelectorAll('[data-part="thread-permission-card"]').length,
      };
    `);
    assert.equal(allowRes.pendingAttr, 'true');
    assert.equal(allowRes.allDisabled, true);
    assert.equal(allowRes.pendingText, 'Allowing…');
    assert.equal(allowRes.calls.length, 1, 'double-click must not dispatch twice');
    assert.equal(allowRes.calls[0]!.url, '/api/inbox/inb-1/respond');
    assert.equal(allowRes.calls[0]!.method, 'POST');
    assert.equal(allowRes.calls[0]!.body['action'], 'decide');
    assert.equal(allowRes.calls[0]!.body['option_id'], 'allow_once');
    assert.equal(allowRes.calls[0]!.body['expected_version'], 2);
    assert.equal(allowRes.remainingCards, 0);

    // 3. Thread-linked one-way prompt with HTML-like command: textContent safety, no Allow session, error -> retry Deny.
    const denyRes = await ev<{
      imgCount: number;
      cmdText: string;
      actions: string[];
      errText: string;
      reEnabled: boolean;
      calls: Array<{ url: string; body: Record<string, unknown> }>;
      remaining: number;
    }>(`
      const T = window.__tp;
      T.rpcCalls.length = 0;
      T.nodesSig.value = [
        ...T.msgs,
        T.mkLead({ active_turn: true, active_phase: 'thinking', active_thread: 'th-root', active_turn_started_ms: T.now() - 92_000, session_id: 'sess-lead-1' }),
        T.mkPerm('inb-2', 'echo "<img src=x onerror=window.__xss=1>"', { thread_id: 'th-root' }, false),
      ];
      await T.settle(60);
      const card = document.querySelector('[data-part="thread-permission-card"]');
      const cmdEl = card.querySelector('[data-part="thread-permission-command"]');
      const imgCount = cmdEl.querySelectorAll('img').length;
      const cmdText = cmdEl.textContent;
      const actions = [...card.querySelectorAll('imp-button')].map((b) => b.dataset.action);
      T.setNextHandler(() => new Response(JSON.stringify({ error: 'Temporary failure' }), { status: 500 }));
      card.querySelector('[data-action="deny"]').click();
      await T.settle(40);
      const errText = card.querySelector('[role="alert"]').textContent.trim();
      const reEnabled = !card.querySelector('[data-action="deny"]').disabled;
      card.querySelector('[data-action="deny"]').click();
      await T.settle(40);
      return {
        imgCount, cmdText, actions, errText, reEnabled,
        calls: T.rpcCalls.map((c) => ({ url: c.url, body: c.body })),
        remaining: document.querySelectorAll('[data-part="thread-permission-card"]').length,
      };
    `);
    assert.equal(denyRes.imgCount, 0);
    assert.equal(denyRes.cmdText, 'echo "<img src=x onerror=window.__xss=1>"');
    assert.deepEqual(denyRes.actions, ['allow-once', 'deny']);
    assert.equal(denyRes.errText, 'Temporary failure');
    assert.equal(denyRes.reEnabled, true);
    assert.equal(denyRes.calls.length, 2);
    assert.equal(denyRes.calls[1]!.url, '/api/inbox/inb-2/respond');
    assert.equal(denyRes.calls[1]!.body['option_id'], 'deny');
    assert.equal(denyRes.remaining, 0);

    // 3b. Verify resolved Allowed/Denied receipts, long-command expand toggle, sticky bar Review/44px,
    //     other-thread scope (no blind Allow), and persisted Expired card (then restore inb-2-cleared state).
    const uxRes = await ev<{
      resolvedAfterDeny: Array<[string, string, string]>;
      barHiddenAfterDeny: boolean;
      longBarTitle: string;
      longBarScope: string;
      expBefore: string | null;
      expAfter: string | null;
      expCollapsed: string | null;
      focusedAfterReview: string | null;
      otherScope: string | null;
      otherAllowHidden: boolean;
      otherDenyHidden: boolean;
      otherReviewHidden: boolean;
      expiredLabel: string | null;
      barHiddenAfterExpire: boolean;
    }>(`
      const T = window.__tp;
      const readRes = () => [...document.querySelectorAll('[data-part="thread-permission-resolved"]')].map((e) => [
        e.dataset.inboxId, e.dataset.state, e.querySelector('[data-part="thread-permission-status"]')?.textContent?.trim() ?? '',
      ]);
      const bar = document.querySelector('.swarm-thread-prompts [data-part="approval-bar"]');
      const resolvedAfterDeny = readRes();
      const barHiddenAfterDeny = Boolean(bar?.hidden);

      const longCmd = 'echo ' + 'a'.repeat(200);
      const stalledLead = T.mkLead({ active_turn: true, active_phase: 'thinking', active_thread: 'th-root', active_turn_started_ms: T.now() - 92_000, session_id: 'sess-lead-1' });
      T.nodesSig.value = [...T.msgs, stalledLead, T.mkPerm('inb-long', longCmd, { thread_id: 'th-root' }, false)];
      await T.settle(60);
      const longBarTitle = bar.querySelector('[data-part="approval-bar-title"]').textContent.trim();
      const longBarScope = bar.dataset.scope;
      const expBtn = document.querySelector('[data-decision-id="inb-long"] [data-action="toggle-command"]');
      const expBefore = expBtn?.getAttribute('aria-expanded') ?? null;
      expBtn?.click();
      await T.settle(20);
      const expAfter = expBtn?.getAttribute('aria-expanded') ?? null;
      expBtn?.click();
      await T.settle(20);
      const expCollapsed = expBtn?.getAttribute('aria-expanded') ?? null;
      // Scroll inline card out of view, verify sticky bar appears, click Review -> scrolls back & focuses card.
      const sc = document.querySelector('.swarm-thread .imp-feed-scroll');
      const log = document.querySelector('.swarm-thread .imp-feed-log');
      const sp = document.createElement('div');
      sp.style.blockSize = '1400px';
      log.prepend(sp);
      await T.settle(30);
      sc.scrollTop = 0;
      await T.settle(80);
      if (bar.hidden) throw new Error('sticky bar stayed hidden when inb-long scrolled out of view');
      bar.querySelector('[data-action="review-approval"]').click();
      await T.settle(80);
      const focusedAfterReview = document.activeElement?.getAttribute('data-decision-id') ?? null;
      if (!bar.hidden) throw new Error('sticky bar stayed visible after Review scrolled inb-long into view');
      sp.remove();
      await T.settle(40);

      // Other-thread approval while active inline card IS visible still shows sticky bar (Review only, no blind Allow/Deny).
      const otherNode = T.mkPerm('inb-other', 'rm -rf /tmp/x', { thread_id: 'th-other', channel: 'infra' }, false);
      T.nodesSig.value = [...T.msgs, stalledLead, T.mkPerm('inb-long', longCmd, { thread_id: 'th-root' }, false), otherNode];
      await T.settle(80);
      if (bar.hidden || bar.dataset.scope !== 'other' || !bar.querySelector('[data-action="bar-allow-once"]')?.hidden) {
        throw new Error('expected visible other-thread sticky bar while active card is in viewport: hidden=' + bar.hidden + ' scope=' + bar.dataset.scope);
      }

      // Other-thread approval alone shows indicator with Review only (never blind Allow/Deny).
      T.nodesSig.value = [...T.msgs, stalledLead, otherNode];
      await T.settle(60);
      const otherScope = bar.hidden ? null : bar.dataset.scope;
      const otherAllowHidden = Boolean(bar.querySelector('[data-action="bar-allow-once"]')?.hidden);
      const otherDenyHidden = Boolean(bar.querySelector('[data-action="bar-deny"]')?.hidden);
      const otherReviewHidden = Boolean(bar.querySelector('[data-action="review-approval"]')?.hidden);

      // Expired thread-tagged approval persists as Expired with sticky bar cleared.
      const expNode = T.mkPerm('inb-exp', 'sleep 60', { thread_id: 'th-root', status: 'cancelled', decision_status: 'cancelled', timed_out: true }, false);
      expNode.tags = ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:cancelled', 'thread:th-root'];
      T.nodesSig.value = [...T.msgs, stalledLead, expNode];
      await T.settle(60);
      const expiredLabel = document.querySelector('[data-part="thread-permission-resolved"][data-inbox-id="inb-exp"] [data-part="thread-permission-status"]')?.textContent?.trim() ?? null;
      const barHiddenAfterExpire = Boolean(bar.hidden);
      T.nodesSig.value = [...T.msgs, stalledLead];
      await T.settle(40);
      return {
        resolvedAfterDeny, barHiddenAfterDeny, longBarTitle, longBarScope,
        expBefore, expAfter, expCollapsed, focusedAfterReview,
        otherScope, otherAllowHidden, otherDenyHidden, otherReviewHidden,
        expiredLabel, barHiddenAfterExpire,
      };
    `);
    assert.deepEqual(uxRes.resolvedAfterDeny, [['inb-1', 'allowed', 'Allowed'], ['inb-2', 'denied', 'Denied']]);
    assert.equal(uxRes.barHiddenAfterDeny, true);
    assert.equal(uxRes.longBarTitle, '@lead needs permission to run shell');
    assert.equal(uxRes.longBarScope, 'active');
    assert.deepEqual([uxRes.expBefore, uxRes.expAfter, uxRes.expCollapsed], ['false', 'true', 'false']);
    assert.equal(uxRes.focusedAfterReview, 'inb-long');
    assert.equal(uxRes.otherScope, 'other');
    assert.deepEqual([uxRes.otherAllowHidden, uxRes.otherDenyHidden, uxRes.otherReviewHidden], [true, true, false]);
    assert.equal(uxRes.expiredLabel, 'Expired');
    assert.equal(uxRes.barHiddenAfterExpire, true);

    // 4. With permission card resolved and lead thinking > 90s, stall banner appears with Cancel & Retry.
    const stallText = await ev<string>(`
      const b = document.querySelector('[data-part="thread-stall-banner"]');
      if (b.hidden) return '';
      return b.querySelector('[data-part="thread-stall-text"]').textContent.trim();
    `);
    assert.match(stallText, /^lead has been quiet for \d+s — still waiting or stuck$/);

    for (const [w, h, mob, scheme] of [
      [1440, 900, false, 'dark'],
      [1440, 900, false, 'light'],
      [390, 844, true, 'dark'],
      [390, 844, true, 'light'],
    ] as const) {
      await setVp(w, h, mob, scheme);
      const ov = await checkOverflow();
      for (const [sel, px] of Object.entries(ov)) assert.equal(px, 0, `${w}x${h} ${scheme} stall overflow on ${sel}: ${px}px`);
      await shot(`${w}x${h}_${scheme}_stall`);
    }

    await setVp(1440, 900, false, 'dark');
    const stallRpc = await ev<{
      afterCancelState: string;
      afterRetryHidden: boolean;
      afterRetryState: string;
      afterRetryErr: string;
      urls: string[];
      retryOpsJson: string;
    }>(`
      const T = window.__tp;
      T.rpcCalls.length = 0;
      T.mutatedTxs.length = 0;
      const b = document.querySelector('[data-part="thread-stall-banner"]');
      const waitFor = async (pred) => {
        const end = Date.now() + 5000;
        while (Date.now() < end && !pred()) await T.settle(20);
      };
      b.querySelector('[data-action="cancel-turn"]').click();
      await waitFor(() => b.dataset.state !== 'pending' && b.dataset.state !== 'stalled');
      const afterCancelState = b.dataset.state;
      b.querySelector('[data-action="retry-turn"]').click();
      await waitFor(() => b.hidden || Boolean(b.querySelector('[role="alert"]').textContent.trim()));
      return {
        afterCancelState,
        afterRetryHidden: b.hidden,
        afterRetryState: b.dataset.state,
        afterRetryErr: b.querySelector('[role="alert"]').textContent.trim(),
        urls: T.rpcCalls.map((c) => c.url),
        retryOpsJson: JSON.stringify(T.mutatedTxs),
      };
    `);
    assert.equal(stallRpc.afterCancelState, 'cancelled', JSON.stringify(stallRpc));
    assert.equal(stallRpc.afterRetryHidden, true, JSON.stringify(stallRpc));
    assert.deepEqual(stallRpc.urls, [
      '/api/agents/agent%3Alead/stop',
      '/api/agents/agent%3Alead/resume',
    ]);
    assert.match(stallRpc.retryOpsJson, /@lead please retry/);
    assert.match(stallRpc.retryOpsJson, /th-root/);

    // 5. Thread drawer bottom scroll clearance above floating omnibox (idle thread, no bars).
    await ev(`
      const T = window.__tp;
      T.nodesSig.value = [...T.msgs, T.mkLead({ active_turn: false })];
      await T.settle(80);
    `);

    const measureClearance = async (reservePx: number, docked = false, omniHeight = 44) => ev<{
      padB: number;
      scrollPadB: number;
      lastLineBottom: number;
      omniTop: number;
      clearancePx: number;
      occluded: boolean;
      hitInLastMsg: boolean;
      lastText: string;
    }>(`
      const shell = document.getElementById('shell');
      const main = document.getElementById('main');
      const omni = document.getElementById('floating-omnibox');
      shell.toggleAttribute('data-omnibox-docked', ${JSON.stringify(docked)});
      main.style.setProperty('--imp-reserve-bottom', '${reservePx}px');
      omni.style.blockSize = '${omniHeight}px';
      await window.__tp.settle(40);
      const feed = document.querySelector('.swarm-thread > imp-feed');
      const sc = feed.scrollerElement;
      sc.scrollTop = sc.scrollHeight;
      await window.__tp.settle(60);
      sc.scrollTop = sc.scrollHeight;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const log = feed.querySelector('.imp-feed-log');
      const items = [...feed.querySelectorAll('.imp-feed-item')];
      const lastItem = items[items.length - 1];
      const walker = document.createTreeWalker(lastItem, NodeFilter.SHOW_TEXT);
      let lastNode = null, cur;
      while ((cur = walker.nextNode())) {
        if (cur.nodeValue && cur.nodeValue.trim() && cur.parentElement?.getBoundingClientRect().height > 0) lastNode = cur;
      }
      const range = document.createRange();
      range.selectNodeContents(lastNode);
      const rects = [...range.getClientRects()].filter((r) => r.width > 1 && r.height > 1);
      const lr = rects[rects.length - 1];
      const or = omni.getBoundingClientRect();
      const pts = [lr.left + 2, lr.left + lr.width / 2, lr.right - 2];
      const y = lr.top + lr.height / 2;
      let occluded = false;
      let hitInLastMsg = true;
      for (const x of pts) {
        const hits = document.elementsFromPoint(x, y);
        if (hits.some((h) => h === omni || omni.contains(h) || h.id === 'pane-bottombar')) occluded = true;
        if (!hits.some((h) => lastItem.contains(h))) hitInLastMsg = false;
      }
      return {
        padB: parseFloat(getComputedStyle(log).paddingBlockEnd),
        scrollPadB: parseFloat(getComputedStyle(sc).scrollPaddingBlockEnd),
        lastLineBottom: Math.round(lr.bottom),
        omniTop: Math.round(or.top),
        clearancePx: Math.round(or.top - lr.bottom),
        occluded,
        hitInLastMsg,
        lastText: lastNode.nodeValue.trim().slice(-40),
      };
    `);

    const c0 = await measureClearance(0, false, 44);
    assert.match(c0.lastText, /turn stalled\.$/, `expected true bottom-most message line, got ${c0.lastText}`);
    assert.ok(c0.padB >= 96, `0px reserve expected padB >= 96, got ${c0.padB}`);
    assert.ok(c0.scrollPadB >= 88, `0px reserve expected scrollPadB >= 88, got ${c0.scrollPadB}`);
    assert.ok(c0.clearancePx >= 24, `0px reserve expected >= 24px clearance, got ${c0.clearancePx}`);
    assert.equal(c0.occluded, false, `0px reserve last line occluded (${JSON.stringify(c0)})`);
    assert.equal(c0.hitInLastMsg, true);
    await shot('1440x900_dark_clearance');

    await setVp(1440, 900, false, 'light');
    const c60 = await measureClearance(60, false, 44);
    assert.ok(c60.padB >= 96 && c60.clearancePx >= 24 && !c60.occluded && c60.hitInLastMsg, JSON.stringify(c60));
    await shot('1440x900_light_clearance');

    const c104 = await measureClearance(104, false, 88);
    assert.ok(c104.padB >= 136 && c104.scrollPadB >= 128 && c104.clearancePx >= 24 && !c104.occluded && c104.hitInLastMsg, JSON.stringify(c104));

    const cDocked = await measureClearance(0, true, 44);
    assert.equal(cDocked.padB, 16, 'docked omnibox must skip the 64px floating-shell floor');
    assert.equal(cDocked.occluded, false);

    // 6. Clean unmount & 0 console/page/HTTP errors.
    await ev(`window.__tp.destroy();`);
    assert.deepEqual(errors, []);
  });

  it('gates inline one_way/policy_grant and Cancel behind confirmGate, focuses [data-decision-id] on 409, and passes 375/443/1440 LTR/RTL light/dark', async () => {
    const trustedClick = async (selector: string): Promise<void> => {
      const pt = await ev<{ x: number; y: number } | null>(`
        const el = document.querySelector(${JSON.stringify(selector)});
        if (!el) return null;
        el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
      `);
      assert.ok(pt, `clickable element not found: ${selector}`);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    };
    const pressKey = async (key: string, code = key): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code });
    };
    const setDir = async (dir: 'ltr' | 'rtl'): Promise<void> => {
      await ev(`
        document.documentElement.dir = ${JSON.stringify(dir)};
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
    };

    errors.length = 0;
    await setVp(1440, 900, false, 'dark');
    await setDir('ltr');
    await cdp.send('Page.navigate', { url: `${origin}/?view=chat&thread=` });
    await ev(`
      const end = Date.now() + 8000;
      while (Date.now() < end && !document.getElementById('thread-slot')) await new Promise((r) => setTimeout(r, 20));
    `);

    await ev(`
      const [reactive, dispatch, widgets, theme, swarm, waiting, busMod, toastMod] = await Promise.all([
        import('@imp/core/reactive.js'),
        import('@imp/core/dispatch.js'),
        import('@imp/core/widgets.js'),
        import('@imp/theme'),
        import('@plugin/swarm/index.js'),
        import('@plugin/swarm/waiting.js'),
        import('@plugin/swarm/bus.js'),
        import('@imp/components/toast.js'),
      ]);
      const now = () => Date.now();
      const base = now();
      const mkMsg = (id, author, seq, text, replyTo = null, extra = {}) => ({
        id, tags: ['message'], owner: author,
        body: { body: text, author, channel: 'main', created_at: base - (10 - seq) * 10_000, seq, ...(replyTo ? { thread_id: 'th-dec', reply_to: replyTo } : {}), ...extra },
        version: 1, created_at: base - (10 - seq) * 10_000, updated_at: base - (10 - seq) * 10_000, deleted: false,
      });
      const msgs = [
        mkMsg('th-dec', 'human:user', 1, 'Please review the protected-root change and deployment options.'),
        mkMsg('rep-pg', 'agent:lead', 2, 'Need your approval before editing core.', 'th-dec', { decision_id: 'inb-pg' }),
        mkMsg('rep-six', 'agent:lead', 3, 'Also pick a rollout region.', 'th-dec', { decision_id: 'inb-six' }),
      ];
      const edgesSig = reactive.signal([
        { src: 'rep-pg', dst: 'node:th-dec', kind: 'replies_to' },
        { src: 'rep-six', dst: 'node:th-dec', kind: 'replies_to' },
      ]);
      const pgNode = {
        id: 'inb-pg',
        tags: ['inbox', 'decision:v1', 'status:pending', 'attention:decision'],
        owner: 'agent:lead', version: 3, updated_at: base - 2_000, deleted: false,
        body: {
          inbox_kind: 'decision_request', blocked_kind: 'decision_request',
          status: 'pending', decision_status: 'open',
          requested_by: 'agent:lead', principal: 'agent:lead',
          target_ref: 'task-901', thread_id: 'th-dec', created_at: base - 2_000,
          metadata: {
            source: 'swarm.reply', message_id: 'rep-pg',
            policy_grant: {
              task_id: 'task-901', origin_message_id: 'msg-origin-901',
              roots: ['core', 'imp'], reason: 'Expose typed hook handle', option_id: 'grant_core',
            },
          },
          decision_packet: {
            headline: 'Approve protected-root edit for task-901?',
            context: 'Allows editing core and imp strictly for this task.',
            recommended_option_id: 'grant_core',
            options: [
              { id: 'grant_core', label: 'Approve core & imp', what_happens_next: 'Writes approval grant and unblocks worker.', door: 'one_way' },
              { id: 'keep_local', label: 'Keep outside core', summary: 'Use plugin-only path.', door: 'two_way' },
            ],
          },
        },
      };
      const sixNode = {
        id: 'inb-six',
        tags: ['inbox', 'decision:v1', 'status:pending', 'attention:decision'],
        owner: 'agent:lead', version: 2, updated_at: base - 1_000, deleted: false,
        body: {
          inbox_kind: 'decision_request', blocked_kind: 'decision_request',
          status: 'pending', decision_status: 'open',
          requested_by: 'agent:lead', principal: 'agent:lead',
          thread_id: 'th-dec', created_at: base - 1_000,
          metadata: { source: 'swarm.reply', message_id: 'rep-six' },
          decision_packet: {
            headline: 'Choose a deployment region',
            context: 'Pick one of six supported regions.',
            options: [
              { id: 'r1', label: 'Region 1 (us-west primary with extended replication)', door: 'two_way' },
              { id: 'r2', label: 'Region 2', door: 'two_way' },
              { id: 'r3', label: 'Region 3', door: 'two_way' },
              { id: 'r4', label: 'Region 4', door: 'two_way' },
              { id: 'r5', label: 'Region 5', door: 'two_way' },
              { id: 'r6', label: 'Region 6 (permanent)', door: 'one_way' },
            ],
          },
        },
      };
      const nodesSig = reactive.signal([...msgs]);
      const syncSig = reactive.signal({
        storeId: 'default', phase: 'live', lastSeq: 1, storeEpoch: 1,
        pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, authRequired: false,
      });
      const locals = new Map();
      const state = {
        sync: syncSig,
        self: reactive.signal({ id: 'human:user', handle: 'user' }),
        outbox: reactive.signal([]),
        async mutate() { return { ok: true, head_seq: 2 }; },
        query(spec) {
          return reactive.computed(() => ({
            items: nodesSig.value.filter((n) => !n.deleted
              && (!spec.tags || spec.tags.every((t) => n.tags.includes(t)))
              && (!spec.anyTags || spec.anyTags.some((t) => n.tags.includes(t)))),
            completeness: 'complete', hasMore: false, nextCursor: null,
          }));
        },
        node(id) { return reactive.computed(() => nodesSig.value.find((n) => n.id === id) ?? null); },
        local(scope, key, fb) {
          const k = scope + ':' + key;
          if (!locals.has(k)) locals.set(k, reactive.signal(fb));
          return locals.get(k);
        },
      };
      const rpcCalls = [];
      const waitCalls = [];
      let nextHandler = null;
      let nextWaitDecId = 'inb-pg';
      const fetchFn = async (url, init) => {
        const body = init?.body ? JSON.parse(String(init.body)) : null;
        rpcCalls.push({ url: String(url), method: init?.method ?? 'GET', body });
        if (nextHandler) { const h = nextHandler; nextHandler = null; return h(url, body); }
        return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'content-type': 'application/json' } });
      };
      const navCalls = [];
      const dispatcher = dispatch.createDispatcher();
      const origDispatch = dispatcher.dispatch.bind(dispatcher);
      dispatcher.dispatch = (cmd, args, ...rest) => {
        if (cmd === 'workbench.navigate') { navCalls.push(args); return Promise.resolve({ ok: true }); }
        return origDispatch(cmd, args, ...rest);
      };
      const registry = widgets.createWidgetRegistry({ state, theme: reactive.signal(theme.resolveTheme()), dispatcher, allowFirstParty: true });
      swarm.registerSwarmWidgets(registry, { getEdges: () => edgesSig.value, fetchFn, now, getViewerUserName: () => 'user' });
      const rootAc = new AbortController();
      let threadAc = null;
      const mountThread = async (tid) => {
        threadAc?.abort();
        const slot = document.getElementById('thread-slot');
        slot.replaceChildren();
        threadAc = new AbortController();
        await registry.mount({ kind: 'swarm.thread', paneId: 'thread', root: slot, signal: threadAc.signal, params: { view: 'chat', thread: tid } });
      };
      const bus = busMod.acquireSwarmBus(document, rootAc.signal);
      const ws = waiting.acquireWaitingStore(bus);
      ws.configure({
        autoSync: false,
        api: waiting.createHttpWaitingApi({
          fetchFn: async (url, init) => {
            const body = JSON.parse(String(init?.body ?? '{}'));
            waitCalls.push({ url: String(url), body });
            if (body.cancel_linked_decision) {
              return new Response(JSON.stringify({ ok: true, version: 5, changed: true, waiting_on: [] }), { status: 200 });
            }
            return new Response(JSON.stringify({ ok: false, code: 'E_LINKED_DECISION_OPEN', decision_id: nextWaitDecId }), { status: 409 });
          },
        }),
      });
      ws.applySnapshot({
        asOfSeq: 1,
        items: [{ nodeId: 'rep-pg', version: 1, kind: 'message', threadId: 'th-dec', linkedMessageIds: [], waitingOn: [{ kind: 'human', id: 'user', wait_target: 'human:user' }] }],
      });
      const feedStub = document.getElementById('feed-stub');
      const art = document.createElement('article');
      art.className = 'swarm-entry';
      art.dataset.messageId = 'th-dec';
      feedStub.appendChild(art);
      const emptyQ = reactive.signal({ items: [] });
      const activated = [];
      const fPane = waiting.bindFeedWaiting({
        doc: document, feed: feedStub,
        ctx: { state, signal: rootAc.signal, dispatch: (c, a) => dispatcher.dispatch(c, a) },
        bus, getSelf: () => 'user',
        onActivateWait: (_rw, mid) => { activated.push(mid); void mountThread(mid); },
      }, undefined, emptyQ);
      fPane.start(
        emptyQ, emptyQ,
        reactive.signal({ graph: { messagesById: new Map([['th-dec', { id: 'th-dec', rootId: 'th-dec' }]]) }, selfId: 'user' }),
        reactive.signal({}),
        reactive.signal({ byMessage: new Map(), byThread: new Map() }),
        () => {},
      );
      const settle = async (ms = 60) => {
        await new Promise((r) => setTimeout(r, ms));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      };
      await settle(80);
      window.__td = {
        msgs, pgNode, sixNode, nodesSig, syncSig, rpcCalls, waitCalls, navCalls, activated, ws, mountThread, settle, toastMod,
        reactive, state, bus, dispatcher, rootAc,
        setNextHandler: (fn) => { nextHandler = fn; },
        setNextWaitDecId: (id) => { nextWaitDecId = id; },
        destroy: () => { threadAc?.abort(); rootAc.abort(); toastMod.clearToasts(document); },
      };
    `);

    // 1. Feed clear-wait 409 opens thread, shows 6000ms actionable toast, and focuses [data-decision-id="inb-pg"] once inbox loads.
    await trustedClick('#feed-stub .swarm-wait-clear');
    const toastInfo = await ev<{ msg: string; dur: number; action: string; activated: string[] }>(`
      const T = window.__td;
      const end = Date.now() + 5000;
      let t = null;
      while (Date.now() < end) {
        t = [...document.querySelectorAll('imp-toast')].find((e) => !e.dismissed && e.message.includes('linked decision'));
        if (t && T.activated.length > 0 && document.querySelector('.swarm-thread')) break;
        await T.settle(30);
      }
      return { msg: t?.message ?? '', dur: t?.duration ?? 0, action: t?.action ?? '', activated: [...T.activated] };
    `);
    assert.equal(toastInfo.msg, 'Resolve or cancel linked decision first');
    assert.equal(toastInfo.dur, 6000);
    assert.ok(toastInfo.action === 'Open' || toastInfo.action === 'Cancel decision', `unexpected toast action: ${toastInfo.action}`);
    assert.deepEqual(toastInfo.activated, ['th-dec']);

    // Now deliver inbox nodes; [data-decision-id="inb-pg"] must be focused once, and unrelated SSE must not steal focus.
    const focusInfo = await ev<{ focusedId: string | null; afterSseFocusedTag: string; sixCount: number }>(`
      const T = window.__td;
      T.nodesSig.value = [...T.msgs, T.pgNode, T.sixNode];
      const end = Date.now() + 5000;
      while (Date.now() < end && !document.querySelector('[data-decision-id="inb-pg"]')) await T.settle(30);
      await T.settle(60);
      const focusedId = document.activeElement?.getAttribute('data-decision-id') ?? null;
      const stubBtn = document.createElement('button');
      stubBtn.id = 'focus-probe';
      stubBtn.textContent = 'probe';
      document.getElementById('topbar').appendChild(stubBtn);
      stubBtn.focus();
      T.nodesSig.value = [...T.msgs, { ...T.pgNode, updated_at: Date.now() }, T.sixNode];
      await T.settle(60);
      const afterSseFocusedTag = document.activeElement?.id ?? '';
      stubBtn.remove();
      const sixCount = document.querySelectorAll('[data-decision-id="inb-six"] imp-button').length;
      return { focusedId, afterSseFocusedTag, sixCount };
    `);
    assert.equal(focusInfo.focusedId, 'inb-pg', 'pending linked decision card must receive focus once loaded');
    assert.equal(focusInfo.afterSseFocusedTag, 'focus-probe', 'unrelated SSE update must not steal focus');
    assert.equal(focusInfo.sixCount, 7, '6 options + Cancel reachable');
    await shot('1440x900_dark_decision_toast');

    // 2. Responsive layout, >= 44px coarse hit targets, 0px overflow across 375x812, 443x862, 1440x900, LTR/RTL, light/dark.
    for (const [w, h, mob, scheme, dir] of [
      [1440, 900, false, 'dark', 'ltr'],
      [1440, 900, false, 'light', 'rtl'],
      [443, 862, true, 'dark', 'ltr'],
      [443, 862, true, 'light', 'rtl'],
      [375, 812, true, 'dark', 'ltr'],
      [375, 812, true, 'light', 'rtl'],
    ] as const) {
      await setVp(w, h, mob, scheme);
      await setDir(dir);
      const ov = await checkOverflow();
      for (const [sel, px] of Object.entries(ov)) {
        assert.equal(px, 0, `${w}x${h} ${scheme} ${dir} overflow on ${sel}: ${px}px`);
      }
      if (mob) {
        const small = await ev<Array<{ action: string; w: number; h: number }>>(`
          return [...document.querySelectorAll('.swarm-thread-perm imp-button')].map((b) => {
            const r = b.getBoundingClientRect();
            return { action: b.dataset.action || '', w: Math.round(r.width), h: Math.round(r.height) };
          }).filter((x) => x.w < 44 || x.h < 44);
        `);
        assert.deepEqual(small, [], `${w}x${h} ${scheme} ${dir} coarse hit targets < 44px`);
      }
      if ((w === 375 && scheme === 'dark') || (w === 443 && scheme === 'light')) {
        await shot(`${w}x${h}_${scheme}_${dir}_decisions`);
      }
    }

    // 3. one_way policy_grant confirmGate round-trip: Cancel (0 POSTs), Escape (0 POSTs), focus restore, 0 stuck inert/scroll-lock, then Confirm (1 POST).
    await setVp(1440, 900, false, 'dark');
    await setDir('ltr');
    await ev(`window.__td.toastMod.clearToasts(document); window.__td.rpcCalls.length = 0;`);
    const grantSel = '[data-decision-id="inb-pg"] [data-action="choose-grant_core"]';
    await trustedClick(grantSel);
    await ev(`await window.__td.settle(60);`);
    const gateInfo = await ev<{ open: boolean; text: string; calls: number }>(`
      const g = document.querySelector('imp-confirm-gate[open]');
      return { open: Boolean(g), text: g?.textContent ?? '', calls: window.__td.rpcCalls.length };
    `);
    assert.equal(gateInfo.open, true, 'one_way policy_grant must open imp-confirm-gate');
    assert.equal(gateInfo.calls, 0, '0 POSTs before confirming');
    for (const needle of ['task-901', 'core, imp', 'msg-origin-901', 'Expose typed hook handle']) {
      assert.ok(gateInfo.text.includes(needle), `confirmGate missing '${needle}': ${gateInfo.text}`);
    }
    assert.equal(gateInfo.text.includes('\\n'), false, `confirmGate must not show literal \\n: ${gateInfo.text}`);
    await shot('1440x900_dark_policy_grant_gate');

    const visInertExpr = `[...document.querySelectorAll('[inert]')].filter((el) => {
      if (el.hidden || el.closest('[hidden]')) return false;
      const cs = getComputedStyle(el);
      return cs.display !== 'none' && cs.visibility !== 'hidden';
    }).map((el) => el.tagName + (el.id ? '#' + el.id : '') + (el.className ? '.' + el.className : ''))`;

    // Cancel button -> 0 POSTs, focus restored, button enabled, 0 stuck visible inert/scroll-lock.
    await trustedClick('imp-confirm-gate [data-part="cancel"]');
    const afterCancel = await ev<{ gates: number; calls: number; focused: boolean; disabled: boolean; inert: string[]; locked: boolean }>(`
      await window.__td.settle(60);
      const btn = document.querySelector(${JSON.stringify(grantSel)});
      return {
        gates: document.querySelectorAll('imp-confirm-gate').length,
        calls: window.__td.rpcCalls.length,
        focused: document.activeElement === btn,
        disabled: Boolean(btn?.disabled),
        inert: ${visInertExpr},
        locked: document.documentElement.hasAttribute('data-scroll-locked') || document.body.hasAttribute('data-scroll-locked'),
      };
    `);
    assert.deepEqual(afterCancel, { gates: 0, calls: 0, focused: true, disabled: false, inert: [], locked: false });

    // Reopen via keyboard Enter, dismiss via Escape -> 0 POSTs, focus restored, 0 stuck inert.
    await pressKey('Enter');
    await ev(`await window.__td.settle(60);`);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('imp-confirm-gate[open]'));`), true, 'Enter opens confirmGate');
    await pressKey('Escape');
    const afterEsc = await ev<{ gates: number; calls: number; focused: boolean; disabled: boolean; inert: string[] }>(`
      await window.__td.settle(60);
      const btn = document.querySelector(${JSON.stringify(grantSel)});
      return {
        gates: document.querySelectorAll('imp-confirm-gate').length,
        calls: window.__td.rpcCalls.length,
        focused: document.activeElement === btn,
        disabled: Boolean(btn?.disabled),
        inert: ${visInertExpr},
      };
    `);
    assert.deepEqual(afterEsc, { gates: 0, calls: 0, focused: true, disabled: false, inert: [] });

    // Reopen and confirm (trusted click) -> 1 POST /api/inbox/inb-pg/respond, card removed.
    await trustedClick(grantSel);
    await ev(`await window.__td.settle(60);`);
    await trustedClick('imp-confirm-gate [data-part="confirm"]');
    const afterConfirm = await ev<{ calls: Array<{ url: string; body: Record<string, unknown> }>; exists: boolean; inert: string[] }>(`
      await window.__td.settle(80);
      return {
        calls: [...window.__td.rpcCalls],
        exists: Boolean(document.querySelector('[data-decision-id="inb-pg"]')),
        inert: ${visInertExpr},
      };
    `);
    assert.equal(afterConfirm.calls.length, 1);
    assert.equal(afterConfirm.calls[0]!.url, '/api/inbox/inb-pg/respond');
    assert.equal(afterConfirm.calls[0]!.body['option_id'], 'grant_core');
    assert.equal(afterConfirm.exists, false);
    assert.deepEqual(afterConfirm.inert, []);

    // 4. Explicit Cancel on inb-six: 403 shows inline error & keeps card; retry 200 sends action='cancel' + reason, no chosen_option_id.
    await ev(`
      window.__td.rpcCalls.length = 0;
      window.__td.setNextHandler(() => new Response(JSON.stringify({ error: 'Only a human may cancel' }), { status: 403 }));
    `);
    const cancelSel = '[data-decision-id="inb-six"] [data-action="cancel-decision"]';
    await trustedClick(cancelSel);
    await ev(`await window.__td.settle(60);`);
    await trustedClick('imp-confirm-gate [data-part="confirm"]');
    const err403 = await ev<{ err: string; disabled: boolean }>(`
      await window.__td.settle(60);
      const card = document.querySelector('[data-decision-id="inb-six"]');
      return {
        err: card?.querySelector('[role="alert"]')?.textContent?.trim() ?? '',
        disabled: Boolean(card?.querySelector('[data-action="cancel-decision"]')?.disabled),
      };
    `);
    assert.deepEqual(err403, { err: 'Only a human may cancel', disabled: false });

    await trustedClick(cancelSel);
    await ev(`await window.__td.settle(60);`);
    await trustedClick('imp-confirm-gate [data-part="confirm"]');
    const afterCancelOk = await ev<{ body: Record<string, unknown>; exists: boolean }>(`
      await window.__td.settle(80);
      return {
        body: window.__td.rpcCalls.at(-1)?.body ?? {},
        exists: Boolean(document.querySelector('[data-decision-id="inb-six"]')),
      };
    `);
    assert.equal(afterCancelOk.body['action'], 'cancel');
    assert.ok(String(afterCancelOk.body['reason'] ?? '').trim().length > 0);
    assert.equal('chosen_option_id' in afterCancelOk.body, false);
    assert.equal(afterCancelOk.exists, false);

    // 5. Open-thread 409 focuses an already-mounted card, and remounting cleans up imp:open-decision listener (no duplicates).
    const remountInfo = await ev<{ oldCalls: number; newCalls: number; focusedId: string | null; reactivated: number }>(`
      const T = window.__td;
      const d3 = { ...T.sixNode, id: 'inb-open', body: { ...T.sixNode.body, metadata: { source: 'swarm.reply', message_id: 'rep-pg' } } };
      T.nodesSig.value = [...T.msgs, d3];
      await T.settle(60);
      const oldCard = document.querySelector('[data-decision-id="inb-open"]');
      let oldCalls = 0;
      const origOld = oldCard.focus.bind(oldCard);
      oldCard.focus = (...a) => { oldCalls++; return origOld(...a); };
      await T.mountThread('th-dec');
      const end = Date.now() + 5000;
      while (Date.now() < end && !document.querySelector('[data-decision-id="inb-open"]')) await T.settle(30);
      await T.settle(60);
      const newCard = document.querySelector('[data-decision-id="inb-open"]');
      let newCalls = 0;
      const origNew = newCard.focus.bind(newCard);
      newCard.focus = (...a) => { newCalls++; return origNew(...a); };
      T.activated.length = 0;
      T.setNextWaitDecId('inb-open');
      document.querySelector('#feed-stub .swarm-wait-clear').click();
      await T.settle(100);
      return {
        oldCalls,
        newCalls,
        focusedId: document.activeElement?.getAttribute('data-decision-id') ?? null,
        reactivated: T.activated.length,
      };
    `);
    assert.deepEqual(remountInfo, { oldCalls: 0, newCalls: 1, focusedId: 'inb-open', reactivated: 0 });
    await ev(`window.__td.toastMod.clearToasts(document);`);

    // 6. Offline one_way fails closed with inline error and 0 POSTs.
    const offlineInfo = await ev<{ err: string; calls: number; gates: number }>(`
      const T = window.__td;
      T.rpcCalls.length = 0;
      T.syncSig.value = { ...T.syncSig.peek(), phase: 'offline' };
      document.querySelector('[data-decision-id="inb-open"] [data-action="choose-r6"]').click();
      await T.settle(40);
      const err = document.querySelector('[data-decision-id="inb-open"] [role="alert"]')?.textContent?.trim() ?? '';
      const res = { err, calls: T.rpcCalls.length, gates: document.querySelectorAll('imp-confirm-gate').length };
      T.syncSig.value = { ...T.syncSig.peek(), phase: 'live' };
      return res;
    `);
    assert.deepEqual(offlineInfo, { err: 'Unavailable offline (E_OFFLINE_ONE_WAY).', calls: 0, gates: 0 });

    // 7. Excluded decision 409 toast -> Cancel decision -> confirmGate -> cancel_linked_decision: true.
    await ev(`window.__td.setNextWaitDecId('inbox_decision_fw_42'); window.__td.waitCalls.length = 0;`);
    await trustedClick('#feed-stub .swarm-wait-clear');
    await ev(`
      const end = Date.now() + 5000;
      while (Date.now() < end && !document.querySelector('imp-toast[action="Cancel decision"]')) await window.__td.settle(30);
    `);
    await trustedClick('imp-toast[action="Cancel decision"] button[data-kind="action"]');
    await ev(`await window.__td.settle(60);`);
    await trustedClick('imp-confirm-gate [data-part="confirm"]');
    const afterFwCancel = await ev<{ last: Record<string, unknown> | null; pillGone: boolean }>(`
      await window.__td.settle(80);
      return {
        last: window.__td.waitCalls.at(-1)?.body ?? null,
        pillGone: !document.querySelector('#feed-stub .swarm-wait-pill'),
      };
    `);
    assert.equal(afterFwCancel.last?.['cancel_linked_decision'], true);
    assert.equal(afterFwCancel.pillGone, true);

    // 8. Chat feed sticky bar surfaces a thread-linked plain Decision Card (desktop 1440x900 &
    //    mobile 390x844, 0 overflow, >=44px mobile Review target, no blind Allow/Deny, Review navigates).
    await ev(`
      const T = window.__td;
      T.toastMod.clearToasts(document);
      const ab = await import('@plugin/swarm/approval_bar.js');
      const feedStub = document.getElementById('feed-stub');
      const threadSlot = document.getElementById('thread-slot');
      const prevFeedCss = feedStub.style.cssText;
      const prevThreadCss = threadSlot.style.cssText;
      feedStub.style.cssText = 'display:flex;flex-direction:column;justify-content:space-between;padding:0;inline-size:100%;';
      threadSlot.style.display = 'none';
      const host = document.createElement('div');
      host.id = 'feed-dec-host';
      host.className = 'swarm-feed';
      host.dataset.inShell = 'true';
      host.style.cssText = 'display:flex;flex-direction:column;inline-size:100%;';
      feedStub.appendChild(host);
      const feedAc = new AbortController();
      T.rootAc.signal.addEventListener('abort', () => {
        feedAc.abort();
        host.remove();
        feedStub.style.cssText = prevFeedCss;
        threadSlot.style.cssText = prevThreadCss;
      }, { once: true });
      const feedDec = {
        ...T.sixNode,
        id: 'inb-feed-dec',
        body: { ...T.sixNode.body, thread_id: 'th-dec', channel: 'main' },
      };
      const inboxQ = T.reactive.signal({ items: [feedDec] });
      const taskQ = T.reactive.signal({ items: [] });
      await ab.bindFeedApprovals({
        doc: document,
        host,
        ctx: { state: T.state, signal: feedAc.signal, owner: null, dispatch: (c, a) => T.dispatcher.dispatch(c, a) },
        bus: T.bus,
        inboxQuery: inboxQ,
        taskQuery: taskQ,
        getThread: () => '',
        getMsgs: () => new Map([['th-dec', { id: 'th-dec', rootId: 'th-dec' }]]),
        onChange: () => {},
      });
      await T.settle(60);
    `);
    for (const [w, h, mobile] of [[1440, 900, false], [390, 844, true]] as const) {
      await setVp(w, h, mobile, 'dark');
      const fb = await ev<{
        hidden: boolean; kind: string; title: string; cmd: string; icon: string;
        allowHidden: boolean; denyHidden: boolean; revVariant: string;
        revW: number; revH: number; revTop: number; revBottom: number; overflow: number;
      }>(`
        await window.__td.settle(40);
        const host = document.getElementById('feed-dec-host');
        const wrap = host.querySelector('[data-part="feed-approvals"]');
        const bar = host.querySelector('[data-part="approval-bar"]');
        const rev = bar.querySelector('[data-action="review-approval"]');
        const r = rev.getBoundingClientRect();
        return {
          hidden: Boolean(wrap.hidden || bar.hidden),
          kind: bar.dataset.kind ?? '',
          title: bar.querySelector('[data-part="approval-bar-title"]')?.textContent?.trim() ?? '',
          cmd: bar.querySelector('[data-part="approval-bar-command"]')?.textContent?.trim() ?? '',
          icon: bar.querySelector('.stp-ic')?.name ?? '',
          allowHidden: Boolean(bar.querySelector('[data-action="bar-allow-once"]')?.hidden),
          denyHidden: Boolean(bar.querySelector('[data-action="bar-deny"]')?.hidden),
          revVariant: rev.variant ?? '',
          revW: r.width,
          revH: r.height,
          revTop: r.top,
          revBottom: r.bottom,
          overflow: Math.max(0, host.scrollWidth - host.clientWidth, bar.scrollWidth - bar.clientWidth),
        };
      `);
      assert.equal(fb.hidden, false, `${w}x${h} feed decision bar must be visible`);
      assert.ok(fb.revTop >= 0 && fb.revBottom <= h, `${w}x${h} Review button in viewport: ${fb.revTop}..${fb.revBottom}`);
      assert.equal(fb.kind, 'decision');
      assert.equal(fb.title, '@lead needs a decision');
      assert.equal(fb.cmd, 'Choose a deployment region');
      assert.equal(fb.icon, 'hourglass');
      assert.equal(fb.allowHidden, true);
      assert.equal(fb.denyHidden, true);
      assert.equal(fb.revVariant, 'primary');
      assert.equal(fb.overflow, 0, `${w}x${h} feed decision bar overflow: ${fb.overflow}px`);
      if (mobile) {
        assert.ok(fb.revW >= 44 && fb.revH >= 44, `mobile Review hit target ${fb.revW}x${fb.revH}`);
      }
      await shot(`${w}x${h}_dark_feed_decision_bar`);
    }
    await ev(`window.__td.navCalls.length = 0;`);
    await trustedClick('#feed-dec-host [data-action="review-approval"]');
    const navAfter = await ev<{ nav: unknown[]; route: Record<string, unknown> }>(`
      await window.__td.settle(40);
      return { nav: [...window.__td.navCalls], route: { ...window.__td.bus.route.peek() } };
    `);
    assert.ok(
      navAfter.route['thread'] === 'th-dec' || JSON.stringify(navAfter.nav).includes('th-dec'),
      `expected Review click to navigate to th-dec: ${JSON.stringify(navAfter)}`,
    );

    await ev(`window.__td.destroy();`);
    assert.deepEqual(errors, []);
  });
});
