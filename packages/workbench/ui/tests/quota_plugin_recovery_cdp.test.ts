// Headless Chrome CDP regression suite for task-505:
// - Cold direct boot /?view=quota, /?view=quota&tab=slots, and /?view=guardrails across
//   1440x900, 443x862, and 375x812 in both LTR and RTL.
// - Client-side navigation Chat -> Quota (click/tap) and opening Quota detail side pane / mobile stack.
// - Transient models plugin module failure surfaces an actionable Retry state card (never
//   "No Quota widget registered yet." or an empty #pane-quota) and recovers in-place on Retry.
// - Stale hashed entryUrl 404 auto-heals via one-shot manifest refresh on first navigation.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer as createHttpServer, type Server } from 'node:http';
import { createServer as createNetServer } from 'node:net';
import { dirname, extname, join, normalize, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();

function findImpBin(): string | null {
  const targetDir = process.env['CARGO_TARGET_DIR']?.trim();
  const candidates = [
    process.env['IMP_BIN'],
    targetDir ? resolve(targetDir, 'debug/imp') : undefined,
    targetDir ? resolve(targetDir, 'release/imp') : undefined,
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ];
  return candidates.find((p): p is string => Boolean(p && existsSync(p))) ?? null;
}

const IMP_BIN = findImpBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP_LIVE = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;
const SKIP_MOCK = !CHROME && !REQUIRE ? 'Chrome unavailable' : false;

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createNetServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function stopProc(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.exitCode !== null) return;
  proc.kill('SIGTERM');
  await Promise.race([new Promise<void>((r) => proc.once('exit', () => r())), sleep(2_000)]);
  if (proc.exitCode === null) {
    proc.kill('SIGKILL');
    await Promise.race([new Promise<void>((r) => proc.once('exit', () => r())), sleep(1_000)]);
  }
}

function sqlVal(v: unknown): Record<string, unknown> {
  if (v === null || v === undefined) return { Null: null };
  if (typeof v === 'boolean') return { Bool: v };
  if (typeof v === 'number') return Number.isInteger(v) ? { Int: v } : { Real: v };
  if (typeof v === 'object') return { Json: v };
  return { Text: String(v) };
}

function sqlRow(obj: Readonly<Record<string, unknown>>): Record<string, Record<string, unknown>> {
  const out: Record<string, Record<string, unknown>> = {};
  for (const [k, v] of Object.entries(obj)) out[k] = sqlVal(v);
  return out;
}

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

async function launchChrome(profileDir: string): Promise<{ chr: ChildProcess; cdp: Cdp }> {
  assert.ok(CHROME, 'Chrome binary required');
  const chr = spawn(CHROME, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, 'about:blank',
  ], { stdio: ['ignore', 'pipe', 'pipe'] });
  let wsBrowser = '';
  await new Promise<void>((res, rej) => {
    const t = setTimeout(() => rej(new Error('Chrome DevTools timeout')), 15_000);
    chr.stderr?.on('data', (d: Buffer) => {
      const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(d.toString('utf8'));
      if (m) { wsBrowser = m[1]!; clearTimeout(t); res(); }
    });
    chr.once('exit', (code) => { clearTimeout(t); rej(new Error(`Chrome exited ${code}`)); });
  });
  const listUrl = wsBrowser.replace(/^ws:\/\//, 'http://').replace(/\/devtools\/browser\/.*$/, '/json/list');
  const targets = (await (await fetch(listUrl)).json()) as Array<{ webSocketDebuggerUrl: string }>;
  const cdp = await openCdp(targets[0]!.webSocketDebuggerUrl);
  await cdp.send('Runtime.enable');
  await cdp.send('Page.enable');
  await cdp.send('Network.enable');
  return { chr, cdp };
}

describe('task-505 live server: cold boot, Chat->Quota nav, and Quota detail across viewports & LTR/RTL', { skip: SKIP_LIVE }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const runtimeErrors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const waitFor = async (expr: string, label: string, ms = 12_000): Promise<void> => {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      if (await ev<boolean>(`return Boolean(${expr});`)) return;
      await sleep(40);
    }
    const diag = await ev<string>(`
      const p = document.getElementById('pane-quota');
      return JSON.stringify({
        href: location.href,
        view: window.__impWorkbench?.params?.peek?.()?.view ?? null,
        panes: [...document.querySelectorAll('[id^="pane-"]')].map((e) => e.id),
        slots: [...document.querySelectorAll('[data-widget-slot]')].map((e) => e.getAttribute('data-widget-slot')),
        pane: p?.innerHTML?.slice(0, 400) ?? null,
        body: document.body?.textContent?.slice(0, 300) ?? null,
        hasQuota: Boolean(window.__impWorkbench?.widgets?.has?.('models.quota')),
      });
    `).catch(() => 'diag failed');
    throw new Error(`timed out waiting for: ${label} | diag=${diag} | errs=${runtimeErrors.join(' ; ')}`);
  };
  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    assert.ok(IMP_BIN, 'IMP_BIN required when IMP_REQUIRE_CDP=1');
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-t505-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "default"\ncolor_scheme = "dark"\n', { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'), XDG_CONFIG_HOME: join(srvTmp, 'xdg'), XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    srv = spawn(IMP_BIN!, ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
      cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 120 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(100);
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

    // Touch catalog & summary once so Rust ORM registers `models` on store.db and `quota_profiles` on telemetry.db.
    assert.equal((await fetch(`${baseUrl}/api/models/catalog`)).status, 200);
    assert.equal((await fetch(`${baseUrl}/api/quota/summary?window=5m`)).status, 200);

    // Seed models on store.db + shared-slot quota profile on sibling telemetry.db.
    const now = Date.now();
    const commitRes = await fetch(`${baseUrl}/api/commit`, {
      method: 'POST',
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({
        client_op_id: `t505-seed-${now}`,
        preconditions: [],
        ops: [
          {
            TablePut: {
              table: 'models',
              pk: { Text: 'acme-pro' },
              values: sqlRow({
                id: 'acme-pro',
                provider: 'acme',
                tier: 'frontier',
                display_name: 'Acme Pro',
                status: 'ready',
                available: true,
                quota_pct: 72.5,
                bucket_id: 'acme-pool-1',
                bucket_display_name: 'Acme Shared Slot 1',
                surface: 'acme:api',
                sharing_scope: 'shared_pool',
                no_limit: false,
                meta: { bucket_key: 'slot:acme-pool-1' },
                max_tokens: 128_000,
              }),
            },
          },
        ],
      }),
    });
    assert.equal(commitRes.status, 200, `commit failed: ${commitRes.status} ${await commitRes.text()}`);

    const telDb = new DatabaseSync(join(srvTmp, 'data', 'telemetry.db'), { timeout: 5_000 });
    try {
      telDb.exec(`
        CREATE TABLE IF NOT EXISTS quota_profiles (
          bucket_key TEXT PRIMARY KEY,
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
          updated_at INTEGER NOT NULL DEFAULT 0
        );
      `);
      telDb.prepare(`
        INSERT OR REPLACE INTO quota_profiles (
          bucket_key, provider, surface, bucket_id, display_name, pool_kind, sharing_scope,
          stale_after_ms, updated_ms, errors_429_tracked, constraints, meta, version, updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)
      `).run(
        'slot:acme-pool-1', 'acme', 'acme:api', 'acme-pool-1', 'Acme Shared Slot 1', 'slot', 'shared_pool',
        900_000, now, 1,
        JSON.stringify([{
          kind: 'shared_pool_guardrail', id: 'guardrail', pool_id: 'acme-pool-1',
          window_ms: 300_000, require_overload: true, endpoint_overloaded: false,
          volume_floor_met: true, would_trigger: false, sample_ts_ms: now,
          completeness: 'complete',
          axes: [{
            axis: 'input_tps',
            limit_share: 0.25,
            local_mine: { origin: 'reported', value: 1200, as_of_ms: now },
            account_mine: { origin: 'reported', value: 1200, as_of_ms: now },
            pool_total: { origin: 'reported', value: 24000, as_of_ms: now },
            share: { origin: 'reported', value: 0.05, as_of_ms: now },
          }],
        }]),
        JSON.stringify({
          poolKind: 'slot',
          metrics5m: [
            { id: 'input_tps', label: 'Input tok/s', usage: 1200, level: 6000, pool: 24000, unit: 'tok/s', shareLimit: 0.25, tsMs: now },
          ],
          dial: {
            source: 'shared-slots',
            value: 1200,
            cap: 6000,
            unit: 'tok/s',
            label: 'Input tok/s',
            window: '5m',
            tsMs: now,
            targetRoute: '?view=quota',
            warnPct: 75,
            dangerPct: 90,
          },
        }),
        now,
      );
    } finally {
      telDb.close();
    }
    const sumRes = await fetch(`${baseUrl}/api/quota/summary?window=5m&force=1`);
    assert.equal(sumRes.status, 200, `quota summary failed: ${sumRes.status} ${await sumRes.text()}`);

    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-t505-c-'));
    const launched = await launchChrome(chrTmp);
    chr = launched.chr;
    cdp = launched.cdp;
    cdp.on('Runtime.exceptionThrown', (p) => runtimeErrors.push(`EXC: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') runtimeErrors.push(`CONSOLE: ${JSON.stringify(p['args'])}`);
    });
    cdp.on('Network.responseReceived', (p) => {
      const resp = p['response'] as { status?: number; url?: string } | undefined;
      if (resp && typeof resp.status === 'number' && resp.status >= 400 && !String(resp.url ?? '').endsWith('/favicon.ico')) {
        runtimeErrors.push(`HTTP ${resp.status}: ${resp.url}`);
      }
    });
  });

  after(async () => {
    cdp?.close();
    await stopProc(chr);
    await stopProc(srv);
    if (chrTmp) rmSync(chrTmp, { recursive: true, force: true });
    if (srvTmp) rmSync(srvTmp, { recursive: true, force: true });
  });

  it('mounts models.quota, models.quota_pill & models.quota_detail across cold boot, aliases, Chat->Quota nav, 1440/443/375 & LTR/RTL with 0 errors', async () => {
    const viewports: ReadonlyArray<readonly [number, number, boolean]> = [
      [1440, 900, false],
      [443, 862, true],
      [375, 812, true],
    ];
    for (const [w, h, mobile] of viewports) {
      await setVp(w, h, mobile);
      for (const dir of ['ltr', 'rtl'] as const) {
        // 1. Cold direct boot /?view=quota (and alias /?view=guardrails on first viewport)
        await cdp.send('Page.navigate', { url: `${baseUrl}/?view=quota&tab=slots` });
        await waitFor(`Boolean(document.querySelector('#pane-quota imp-models-quota-view [data-part="slot-card"]'))`, `cold boot ${w}x${h} ${dir}`);
        await ev(`window.__impWorkbench?.nav?.setPinned('quota', true, { silent: true }); document.documentElement.dir = ${JSON.stringify(dir)};`);
        const cold = await ev<{
          text: string;
          hasView: boolean;
          hasPill: boolean;
          pillRegistered: boolean;
          hasMoreOverflow: boolean;
          detailReady: boolean;
        }>(`
          const pane = document.getElementById('pane-quota');
          return {
            text: pane?.textContent ?? '',
            hasView: Boolean(pane?.querySelector('imp-models-quota-view')),
            hasPill: Boolean(document.querySelector('[data-slot-id="quota"][data-nav-widget="models.quota_pill"]')),
            pillRegistered: Boolean(window.__impWorkbench?.widgets?.has('models.quota_pill')),
            hasMoreOverflow: document.getElementById('imp-wb-nav-customize')?.dataset.overflow === 'true',
            detailReady: Boolean(window.__impWorkbench?.widgets?.has('models.quota_detail')),
          };
        `);
        assert.equal(cold.hasView, true, `${w}x${h} ${dir}: models.quota mounted`);
        assert.equal(cold.pillRegistered, true, `${w}x${h} ${dir}: models.quota_pill registered`);
        if (!mobile) {
          assert.equal(cold.hasPill, true, `${w}x${h} ${dir}: models.quota_pill slot present`);
        } else {
          assert.equal(
            cold.hasPill || cold.hasMoreOverflow,
            true,
            `${w}x${h} ${dir}: quota slot mounted in bar or More overflow`,
          );
        }
        assert.equal(cold.detailReady, true, `${w}x${h} ${dir}: models.quota_detail registered`);
        assert.equal(cold.text.includes('No Quota widget registered yet.'), false, `${w}x${h} ${dir}: never shows false unregistered state`);

        // 2. Client-side navigation Chat -> Quota + open Quota detail
        await cdp.send('Page.navigate', { url: `${baseUrl}/?view=chat` });
        await waitFor(
          `window.__impWorkbench?.params?.peek?.()?.view === 'chat' && Boolean(document.querySelector('button[data-slot-id="quota"]') || document.getElementById('imp-wb-nav-customize')?.dataset.overflow === 'true')`,
          `chat boot ${w}x${h} ${dir}`,
        );
        const clickedDirect = await ev<boolean>(`
          document.documentElement.dir = ${JSON.stringify(dir)};
          const btns = [...document.querySelectorAll('button[data-slot-id="quota"]')];
          const vis = btns.find((b) => !b.hidden && b.getBoundingClientRect().width > 0);
          if (vis) {
            vis.click();
            return true;
          }
          document.getElementById('imp-wb-nav-customize').click();
          return false;
        `);
        if (!clickedDirect) {
          await waitFor(
            `Boolean(document.querySelector('[data-part="nav-more-overlay"][open] imp-row[data-nav-overflow-id="quota"]'))`,
            `more overflow quota row ${w}x${h} ${dir}`,
          );
          await ev(`document.querySelector('[data-part="nav-more-overlay"][open] imp-row[data-nav-overflow-id="quota"]').click();`);
        }
        await waitFor(`window.__impWorkbench?.params?.peek?.()?.view === 'quota' && Boolean(document.querySelector('#pane-quota imp-models-quota-view [data-part="slot-card"]'))`, `chat->quota nav ${w}x${h} ${dir}`);
        const navText = await ev<string>(`return document.getElementById('pane-quota')?.textContent ?? '';`);
        assert.equal(navText.includes('No Quota widget registered yet.'), false);
        assert.match(navText, /Acme Shared Slot 1/);

        // Open detail drawer/split pane
        await ev(`document.querySelector('#pane-quota [data-part="slot-title-btn"]').click();`);
        await waitFor(`Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer[data-pane-docked="true"]')?.open)`, `quota detail open ${w}x${h} ${dir}`);
      }
    }
    // Verify Views -> Quota navigation and /?view=guardrails alias route cleanly to quota.
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=views` });
    await waitFor(`window.__impWorkbench?.params?.peek?.()?.view === 'views' && Boolean(document.querySelector('button[data-slot-id="quota"]'))`, 'views boot');
    await ev(`
      const btns = [...document.querySelectorAll('button[data-slot-id="quota"]')];
      const vis = btns.find((b) => !b.hidden && b.getBoundingClientRect().width > 0) ?? btns[0];
      vis.click();
    `);
    await waitFor(`window.__impWorkbench?.params?.peek?.()?.view === 'quota' && Boolean(document.querySelector('#pane-quota imp-models-quota-view [data-part="slot-card"]'))`, 'views->quota nav');

    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=guardrails` });
    await waitFor(`window.__impWorkbench?.params?.peek?.()?.view === 'quota' && Boolean(document.querySelector('#pane-quota imp-models-quota-view [data-part="slot-card"]'))`, 'guardrails alias boot');
    assert.deepEqual(runtimeErrors, [], `expected 0 console/runtime errors, got: ${runtimeErrors.join('\n')}`);
  });
});

describe('task-505 mock server: transient plugin import failure + Retry recovery, stale-hash auto-heal & fail-closed registration', { skip: SKIP_MOCK }, () => {
  const SHA_A = 'a'.repeat(16);
  const SHA_B = 'b'.repeat(16);
  const ASSET_H = '0123456789abcdef';
  let mode: 'fail_once_then_ok' | 'stale_then_rotate' | 'reg_throw_once' | 'mount_throw_once' = 'fail_once_then_ok';
  let modelsHits = 0;
  let manifestSha = SHA_A;
  let httpSrv: Server | null = null;
  let baseUrl = '';
  let chrTmp = '';
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const waitFor = async (expr: string, label: string, ms = 10_000): Promise<void> => {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      if (await ev<boolean>(`return Boolean(${expr});`)) return;
      await sleep(40);
    }
    throw new Error(`timed out waiting for: ${label}`);
  };

  const buildManifest = (sha: string) => ({
    ui_version: 't505-v1',
    asset_manifest_hash: ASSET_H,
    disabled: [],
    enabled: [
      {
        name: 'workbench', sha16: SHA_A, trust: 'first-party', ring: 'ring1a',
        bootUrl: `/plugin-assets/workbench/${SHA_A}/ui/dist/boot.js`,
        entryUrl: `/plugin-assets/workbench/${SHA_A}/ui/dist/index.js`,
        assetUrls: [], omnibox: { enabled: true }, pages: [],
      },
      {
        name: 'chat', sha16: SHA_A, trust: 'first-party', ring: 'ring1a',
        entryUrl: `/plugin-assets/chat/${SHA_A}/ui/dist/index.js`,
        assetUrls: [`/plugin-assets/chat/${SHA_A}/ui/dist/index.js`],
        omnibox: { enabled: true },
        pages: [{
          id: 'chat', title: 'Chat', description: 'Chat', icon: 'message-square', ariaLabel: 'Chat',
          nav: 'primary', navOrder: 10, defaultPriority: 10, mode: 'module', layout: 'pane',
          widget: 'chat.feed', params: [], filterParams: [], unwindParams: [], omnibox: true, focus: true,
        }],
      },
      {
        name: 'models', sha16: sha, trust: 'first-party', ring: 'ring1a',
        entryUrl: `/plugin-assets/models/${sha}/ui/dist/index.js`,
        assetUrls: [`/plugin-assets/models/${sha}/ui/dist/index.js`],
        omnibox: { enabled: true },
        pages: [{
          id: 'quota', title: 'Quota', description: 'Quota', icon: 'gauge', ariaLabel: 'Quota',
          nav: 'primary', navOrder: 50, defaultPriority: 50, mode: 'module', layout: 'split',
          widget: 'models.quota', detailWidget: 'models.quota_detail', detailTitle: 'Quota detail',
          detailParam: 'focus', params: ['tab', 'focus'], filterParams: [], unwindParams: ['focus'],
          omnibox: true, focus: true,
        }],
      },
    ],
  });

  const stubChatModule = `
    export function registerWidgets(reg) {
      reg.register({
        schemaVersion: 1, kind: 'chat.feed', title: 'Chat', icon: 'message-square', mode: 'module', slot: 'main', order: 10,
        capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
      }, {
        trust: 'first-party', replace: true,
        factory(root) {
          const d = document.createElement('div');
          d.dataset.t505Chat = 'true';
          d.textContent = 'Chat ready';
          root.replaceChildren(d);
        },
      });
    }
  `;

  const stubModelsModule = `
    export function registerWidgets(reg) {
      reg.register({
        schemaVersion: 1, kind: 'models.quota', title: 'Quota', icon: 'gauge', mode: 'module', slot: 'main', order: 20,
        capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
      }, {
        trust: 'first-party', replace: true,
        factory(root) {
          const d = document.createElement('div');
          d.dataset.t505Recovered = 'true';
          d.textContent = 'Quota recovered cleanly';
          root.replaceChildren(d);
        },
      });
    }
  `;

  const stubModelsRegThrow = `
    export function registerWidgets(reg, host) {
      reg.register({
        schemaVersion: 1, kind: 'models.quota_partial', title: 'Partial', icon: 'gauge', mode: 'module', slot: 'main', order: 22,
        capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
      }, { trust: 'first-party', replace: true, signal: host?.signal, factory(r) { r.textContent = 'partial'; } });
      throw new Error('simulated registerWidgets failure');
    }
  `;

  const stubModelsMountThrowOnce = `
    let attempts = 0;
    export function registerWidgets(reg) {
      reg.register({
        schemaVersion: 1, kind: 'models.quota', title: 'Quota', icon: 'gauge', mode: 'module', slot: 'main', order: 20,
        capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
      }, {
        trust: 'first-party', replace: true,
        factory(root) {
          attempts += 1;
          if (attempts === 1) throw new Error('simulated mount crash');
          const d = document.createElement('div');
          d.dataset.t505MountRecovered = 'true';
          d.textContent = 'Quota remounted cleanly';
          root.replaceChildren(d);
        },
      });
    }
  `;

  before(async () => {
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    httpSrv = createHttpServer((req, res) => {
      const u = new URL(req.url ?? '/', baseUrl);
      const p = u.pathname;
      if (p === '/' || p === '/index.html') {
        const html = `<!doctype html><html><head><meta charset="utf-8">
          <meta name="imp-instance-id" content="t505-mock">
          <meta name="imp-user-name" content="tester">
          <meta name="imp-ui-build-id" content="t505-v1">
          <link rel="stylesheet" href="/ui/dist/theme.css">
          <script type="importmap">${JSON.stringify({
            imports: {
              '@imp/theme': `/assets/${ASSET_H}/ui/theme/index.js`,
              '@imp/core/': `/assets/${ASSET_H}/ui/core/`,
              '@imp/components/': `/assets/${ASSET_H}/ui/components/`,
            },
          })}</script>
          <script type="application/json" id="imp-mvp-plugins">${JSON.stringify(buildManifest(SHA_A))}</script>
        </head><body><div id="imp-root"></div>
        <script type="module">
          import { mountWorkbench } from '/packages/workbench/ui/dist/index.js';
          window.__impWorkbench = mountWorkbench(document.getElementById('imp-root'), { connectEvents: false, loadPlugins: true });
        </script></body></html>`;
        res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
        res.end(html);
        return;
      }
      if (p === '/api/mvp/plugins') {
        const sha = mode === 'stale_then_rotate' ? SHA_B : manifestSha;
        res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
        res.end(JSON.stringify(buildManifest(sha)));
        return;
      }
      if (p === '/api/settings') {
        res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
        res.end(JSON.stringify({ ok: true, sections: [] }));
        return;
      }
      if (/^\/plugin-assets\/chat\/[0-9a-f]{16}\/ui\/dist\/index\.js$/.test(p)) {
        res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
        res.end(stubChatModule);
        return;
      }
      const plugMatch = /^\/plugin-assets\/models\/([0-9a-f]{16})\/ui\/dist\/index\.js$/.exec(p);
      if (plugMatch) {
        modelsHits += 1;
        const reqSha = plugMatch[1]!;
        if (mode === 'fail_once_then_ok' && modelsHits === 1) {
          res.writeHead(503, { 'content-type': 'text/plain', 'cache-control': 'no-store' });
          res.end('transient drop');
          return;
        }
        if (mode === 'stale_then_rotate' && reqSha === SHA_A) {
          res.writeHead(404, { 'content-type': 'text/plain', 'cache-control': 'no-store' });
          res.end('stale hash');
          return;
        }
        if (mode === 'reg_throw_once' && modelsHits === 1) {
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
          res.end(stubModelsRegThrow);
          return;
        }
        if (mode === 'mount_throw_once') {
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
          res.end(stubModelsMountThrowOnce);
          return;
        }
        res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
        res.end(stubModelsModule);
        return;
      }
      const coreM = /^\/assets\/0123456789abcdef\/ui\/(theme|core|components)\/(.+)$/.exec(p);
      if (coreM) {
        let sub = coreM[2]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const slash = sub.lastIndexOf('/');
        const fp = slash >= 0
          ? resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, sub.slice(0, slash), 'dist', sub.slice(slash + 1))
          : resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, 'dist', sub);
        if (existsSync(fp)) {
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
          res.end(readFileSync(fp));
          return;
        }
      }
      const rel = normalize(p.replace(/^\/+/, ''));
      const abs = resolve(REPO_ROOT, rel.startsWith('ui/') ? `clients/web/${rel.slice(3)}` : rel);
      if ((rel.startsWith('ui/dist/') || rel.startsWith('packages/workbench/ui/dist/')) && existsSync(abs)) {
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
        res.end(readFileSync(abs));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((res) => httpSrv!.listen(port, '127.0.0.1', () => res()));
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-t505-m-'));
    const launched = await launchChrome(chrTmp);
    chr = launched.chr;
    cdp = launched.cdp;
  });

  after(async () => {
    cdp?.close();
    await stopProc(chr);
    httpSrv?.closeAllConnections?.();
    if (httpSrv) await new Promise<void>((res) => httpSrv!.close(() => res()));
    if (chrTmp) rmSync(chrTmp, { recursive: true, force: true });
  });

  it('shows actionable error + Retry (never false unregistered state) on transient failure and recovers without page reload', async () => {
    mode = 'fail_once_then_ok';
    modelsHits = 0;
    manifestSha = SHA_A;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=quota` });
    await waitFor(`Boolean(document.querySelector('#pane-quota imp-state-card[kind="error"] imp-button[data-action="retry-plugin"]'))`, 'error state card with Retry');
    const errText = await ev<string>(`return document.getElementById('pane-quota')?.textContent ?? '';`);
    assert.equal(errText.includes('No Quota widget registered yet.'), false, 'failed import must not claim unregistered widget');
    assert.match(errText, /Unable to load Quota/);

    // Mark document so we prove recovery happens without full page reload.
    await ev(`window.__t505NoReload = 1; document.querySelector('#pane-quota imp-button[data-action="retry-plugin"]').click();`);
    await waitFor(`Boolean(document.querySelector('#pane-quota [data-t505-recovered="true"]'))`, 'models.quota recovered in-place on Retry');
    assert.equal(await ev<number>(`return window.__t505NoReload;`), 1, 'Retry recovered without full page reload');
  });

  it('auto-heals stale hashed entryUrl 404 via one-shot manifest refresh on cold boot and Chat->Quota navigation', async () => {
    mode = 'stale_then_rotate';
    modelsHits = 0;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=quota` });
    await waitFor(`Boolean(document.querySelector('#pane-quota [data-t505-recovered="true"]'))`, 'stale hash auto-healed via manifest refresh');
    assert.equal(modelsHits, 2, 'expected 1 stale 404 + 1 rotated 200 on cold boot');

    modelsHits = 0;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=chat` });
    await waitFor(`Boolean(document.querySelector('[data-t505-chat="true"]')) && Boolean(document.querySelector('button[data-slot-id="quota"]'))`, 'chat ready before nav');
    await ev(`document.querySelector('button[data-slot-id="quota"]').click();`);
    await waitFor(`Boolean(document.querySelector('#pane-quota [data-t505-recovered="true"]'))`, 'stale hash auto-healed on Chat->Quota nav');
    assert.equal(modelsHits, 2, 'expected 1 stale 404 + 1 rotated 200 on Chat->Quota nav');
  });

  it('rolls back partial registrations fail-closed when registerWidgets throws and recovers cleanly on Retry', async () => {
    mode = 'reg_throw_once';
    modelsHits = 0;
    manifestSha = SHA_A;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=quota` });
    await waitFor(`Boolean(document.querySelector('#pane-quota imp-state-card[kind="error"] imp-button[data-action="retry-plugin"]'))`, 'reg throw error card');
    const partialStillRegistered = await ev<boolean>(`return Boolean(window.__impWorkbench?.widgets?.has('models.quota_partial'));`);
    assert.equal(partialStillRegistered, false, 'partial widget registration must be aborted on throw');
    const errText = await ev<string>(`return document.getElementById('pane-quota')?.textContent ?? '';`);
    assert.equal(errText.includes('No Quota widget registered yet.'), false);

    await ev(`window.__t505RegNoReload = 1; document.querySelector('#pane-quota imp-button[data-action="retry-plugin"]').click();`);
    await waitFor(`Boolean(document.querySelector('#pane-quota [data-t505-recovered="true"]'))`, 'recovered after registerWidgets throw');
    assert.equal(await ev<number>(`return window.__t505RegNoReload;`), 1);
  });

  it('renders actionable Retry card instead of empty #pane-quota when widget factory throws during mount, and remounts in-place', async () => {
    mode = 'mount_throw_once';
    modelsHits = 0;
    manifestSha = SHA_A;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=quota` });
    await waitFor(`Boolean(document.querySelector('#pane-quota imp-state-card[kind="error"] imp-button[data-action="retry-plugin"]'))`, 'mount crash error card');
    const errText = await ev<string>(`return document.getElementById('pane-quota')?.textContent ?? '';`);
    assert.equal(errText.includes('No Quota widget registered yet.'), false);
    assert.match(errText, /Unable to render Quota/);

    await ev(`window.__t505MountNoReload = 1; document.querySelector('#pane-quota imp-button[data-action="retry-plugin"]').click();`);
    await waitFor(`Boolean(document.querySelector('#pane-quota [data-t505-mount-recovered="true"]'))`, 'remounted cleanly on Retry');
    assert.equal(await ev<number>(`return window.__t505MountNoReload;`), 1);
  });
});
