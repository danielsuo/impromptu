// Phase 3 W-INT (task-6151) end-to-end live headless Chrome CDP integration suite.
// Spawns a REAL standalone `imp ui` server (from an empty `/tmp` working directory with zero
// source-tree fallbacks, plus a real SQLite `store.db`, sibling `telemetry.db`, and sparse
// commented `config.toml`) and verifies ALL 7 `todo/WORKBENCH.md §6.2` oracles across `W2`
// (`plugins/workbench`), `W3` (`plugins/models/ui`), and `W4` (`plugins/swarm/ui`) together:
//   #1 Passive top-right (`models.quota_pill` order 10 left + 4-mood cat `swarm.agents_pet`
//      order 20 right, icon-only, tooltips, `<imp-popover>`s, click -> Quota/Agents) + active
//      bottom bar (4 icon-only controls, disabled `←` Back 0 px shift, mobile `repeat(4,1fr)`
//      `>= 44×44 px`, virtual-keyboard hide/inert) + legacy `/` isolation + dev-only `/__gallery`.
//   #2 Layout split resize, drag-collapse + `8px` edge-peek, `/swap`, `/float`, `/undo`,
//      `/layout reset`, and `F5` reload persistence.
//   #3 Omnibox real Omni-Chat send + `thread:<id>` send + `@mention` (`swarm.omnibox.mentions`)
//      + `/model` & `/quota` (`models.omnibox.models` on Chat when only `quota_pill` mounted)
//      + draft preservation across `Chat -> Quota -> Agents -> Settings -> F5` + strict
//      2-shortcut keymap (`Mod+Shift+f`, `Mod+Shift+p`) + live `[ui.shortcuts]` override/unbind/
//      reset + offline queue & exact-order `0`-dup reconnect.
//   #4 Silent secret-masked `workbench.feedback` viewport capture + lazy `<imp-canvas-annotator>`
//      annotation + real `POST /api/feedback` persistence + `recent_errors === []`.
//   #5 `models.quota` full regime matrix (metered, shared-slot, unmetered, null `—` never `0%`,
//      guardrail block, verified `0` vs untracked `—` 429s, stale, `<imp-plot>`, `<imp-drawer>`
//      `Set as Default` updating real `config.toml` sparsely + Undo + `?view=agents&q=model:<id>`
//      cross-link + `←` Back) bridged live from sibling `telemetry.db`.
//   #6 `swarm.feed` `0` channels + real `/api/frame` `<html-inline>`/`<html-widget>` CSP, 1-paint
//      3-theme sync & key-bubble + resolved `aux://` chip & `<imp-dialog>` reader + `swarm.thread`
//      desktop/compact/mobile edge-swipe + `swarm.agents` filter/drawer + `?view=quota&q=<model>`
//      & `?view=chat&thread=...` cross-links + `←` Back + independent `[plugins.{models,swarm,
//      feedback}]` disable (`"Models disabled"`, `"Swarm disabled"`, omitted chrome slots, `0` errors).
//   #7 Sparse `workbench.settings` 1-frame live theme (`default`/`warm-paper`/`terminal` light &
//      dark) + byte-identical Reset + secret mask + cross-tab SSE sync + measured `CLS < 0.001`
//      + `0` console/CSP/page/network errors (paired with `workbench_cdp.test.ts` for deep
//      contrast/density/CLI-env-lock/`409` conflict recovery/`[ui.shortcuts]` rebind coverage).
// Also supports `IMP_SCREENSHOT_DIR=/path/to/dir` to emit DPR-2 visual-craft proof PNGs.

import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdpSession(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, ((p: Record<string, unknown>) => void)[]>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(method, fn) {
      const list = listeners.get(method) ?? [];
      list.push(fn);
      listeners.set(method, list);
    },
    close() {
      ws.close();
    },
  };
}

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SCREENSHOT_DIR = (process.env['IMP_SCREENSHOT_DIR'] ?? '').trim();
const CHROME = findChromeBin();

function findImpBin(): string | null {
  const candidates = [
    process.env['IMP_BIN'],
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ].filter((v): v is string => typeof v === 'string' && v.length > 0);
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

const IMP_BIN = findImpBin();
const SKIP_REASON =
  !CHROME && !REQUIRE_CDP
    ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : !IMP_BIN && !REQUIRE_CDP
      ? 'imp binary unavailable (set IMP_BIN or cargo build --bin imp; set IMP_REQUIRE_CDP=1 to fail closed)'
      : false;

const SECRET_SENTINEL = 'sk-wint-live-secret-7742';
const INITIAL_CONFIG_TOML = [
  '# Preserved header comment for sparse 6-layer config.toml round-trip verification',
  '',
  '[gemini]',
  '# Secret key must never leak to DOM, /api/settings, feedback PNG, or logs',
  `api_key = "${SECRET_SENTINEL}" # inline comment`,
  '',
  '[custom]',
  '# Unknown user table preserved byte-for-byte',
  'workspace = "impromptu-phase3"',
  'revision = 3',
  '',
].join('\n');

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function pickFreePort(): Promise<number> {
  return await new Promise<number>((res, rej) => {
    const s = createServer();
    s.listen(0, '127.0.0.1', () => {
      const addr = s.address();
      if (addr && typeof addr === 'object') {
        const port = addr.port;
        s.close(() => res(port));
      } else {
        s.close(() => rej(new Error('no address')));
      }
    });
    s.on('error', rej);
  });
}

interface LiveServer {
  readonly proc: ChildProcess;
  readonly baseUrl: string;
  readonly port: number;
  readonly tmpDir: string;
  readonly configPath: string;
  readonly storePath: string;
  readonly telemetryPath: string;
  readonly getLog: () => string;
  stop(): Promise<void>;
}

async function startImpUiServer(
  configToml: string,
  opts: {
    readonly hotReload?: boolean;
    readonly cwd?: string;
    readonly extraArgs?: readonly string[];
    readonly extraEnv?: Readonly<Record<string, string>>;
    readonly includeTelemetryAlias?: boolean;
  } = {},
): Promise<LiveServer> {
  assert.ok(IMP_BIN, 'IMP_BIN must be available');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-wint-srv-'));
  const homeDir = join(tmpDir, 'home');
  const xdgDir = join(tmpDir, 'xdg');
  const emptyCwd = join(tmpDir, 'empty-cwd');
  mkdirSync(homeDir, { recursive: true });
  mkdirSync(xdgDir, { recursive: true });
  mkdirSync(emptyCwd, { recursive: true });
  const configPath = join(tmpDir, 'config.toml');
  const storePath = join(tmpDir, 'store.db');
  const telemetryPath = join(tmpDir, 'telemetry.db');
  writeFileSync(configPath, configToml, { encoding: 'utf8', mode: 0o600 });

  const port = await pickFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const args = [
    'ui',
    '--config',
    configPath,
    '--store',
    storePath,
    ...(opts.includeTelemetryAlias ? ['--stores', `tel=${telemetryPath}`] : []),
    '--port',
    String(port),
    opts.hotReload ? '--hot-reload' : '--no-hot-reload',
    ...(opts.extraArgs ?? []),
  ];
  let log = '';
  const proc = spawn(IMP_BIN, args, {
    cwd: opts.cwd ?? emptyCwd,
    env: {
      ...process.env,
      HOME: homeDir,
      XDG_CONFIG_HOME: xdgDir,
      XDG_STATE_HOME: join(tmpDir, 'state'),
      GEMINI_API_KEY: '',
      GOOGLE_API_KEY: '',
      ANTHROPIC_API_KEY: '',
      OPENAI_API_KEY: '',
      ...(opts.extraEnv ?? {}),
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  proc.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  proc.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });

  const deadline = Date.now() + 20_000;
  let ready = false;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) {
      rmSync(tmpDir, { recursive: true, force: true });
      throw new Error(`imp ui exited early (${proc.exitCode}):\n${log}`);
    }
    try {
      const r = await fetch(`${baseUrl}/healthz`);
      if (r.ok) {
        ready = true;
        break;
      }
    } catch {
      // Starting up.
    }
    await sleep(60);
  }
  if (!ready) {
    try { proc.kill('SIGKILL'); } catch { /* ignore */ }
    rmSync(tmpDir, { recursive: true, force: true });
    throw new Error(`imp ui timed out starting on ${baseUrl}:\n${log}`);
  }

  return {
    proc,
    baseUrl,
    port,
    tmpDir,
    configPath,
    storePath,
    telemetryPath,
    getLog: () => log,
    async stop() {
      if (proc.exitCode === null) {
        try { proc.kill('SIGTERM'); } catch { /* ignore */ }
        const killAt = Date.now() + 3_000;
        while (proc.exitCode === null && Date.now() < killAt) await sleep(40);
        if (proc.exitCode === null) {
          try { proc.kill('SIGKILL'); } catch { /* ignore */ }
          await sleep(80);
        }
      }
      rmSync(tmpDir, { recursive: true, force: true });
    },
  };
}

interface ChromeHarness {
  readonly proc: ChildProcess;
  readonly debugPort: number;
  readonly browserWs: string;
  readonly cdp: CdpSession;
  readonly userDataDir: string;
  readonly pageErrors: string[];
  readonly consoleErrors: string[];
  readonly badHttp: string[];
  readonly cspViolations: string[];
  resetErrors(): void;
  openExtraTab(url: string): Promise<{ cdp: CdpSession; targetId: string; close(): Promise<void> }>;
  stop(): Promise<void>;
}

async function launchChrome(): Promise<ChromeHarness> {
  assert.ok(CHROME, 'Chrome binary must be available');
  const userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-wint-chrome-'));
  const debugPort = await pickFreePort();
  const proc = spawn(
    CHROME,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--disable-background-networking',
      '--no-first-run',
      '--no-default-browser-check',
      '--window-size=1440,900',
      ...(SCREENSHOT_DIR ? ['--force-device-scale-factor=2'] : []),
      `--user-data-dir=${userDataDir}`,
      `--remote-debugging-port=${debugPort}`,
      'about:blank',
    ],
    { stdio: ['ignore', 'pipe', 'pipe'] },
  );

  let pageWs = '';
  let browserWs = '';
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    try {
      const vr = await fetch(`http://127.0.0.1:${debugPort}/json/version`);
      if (vr.ok) {
        const vj = (await vr.json()) as { webSocketDebuggerUrl?: string };
        browserWs = vj.webSocketDebuggerUrl ?? '';
      }
      const lr = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
      if (lr.ok) {
        const list = (await lr.json()) as { type?: string; webSocketDebuggerUrl?: string }[];
        const page = list.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
        if (page?.webSocketDebuggerUrl) {
          pageWs = page.webSocketDebuggerUrl;
          break;
        }
      }
    } catch {
      // Starting up.
    }
    await sleep(60);
  }
  if (!pageWs) {
    try { proc.kill('SIGKILL'); } catch { /* ignore */ }
    rmSync(userDataDir, { recursive: true, force: true });
    throw new Error('headless Chrome failed to expose CDP target');
  }

  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const badHttp: string[] = [];
  const cspViolations: string[] = [];

  const attachWatchers = async (cdp: CdpSession): Promise<void> => {
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Network.enable');
    await cdp.send('Log.enable');
    await cdp.send('Audits.enable').catch(() => {});
    cdp.on('Runtime.exceptionThrown', (p) => {
      const d = p['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(d?.exception?.description ?? d?.text ?? JSON.stringify(p));
    });
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') {
        const args = (p['args'] as { value?: unknown; description?: string }[] | undefined) ?? [];
        const msg = args.map((a) => String(a.description ?? a.value ?? '')).join(' ');
        consoleErrors.push(msg);
        if (/content security policy/i.test(msg)) cspViolations.push(msg);
      }
    });
    cdp.on('Log.entryAdded', (p) => {
      const entry = p['entry'] as { level?: string; source?: string; text?: string; url?: string } | undefined;
      if (entry?.level === 'error') {
        const text = `${entry.source ?? 'log'}: ${entry.text ?? ''} (${entry.url ?? ''})`;
        if (/content security policy/i.test(text)) cspViolations.push(text);
        if (entry.source !== 'network') consoleErrors.push(text);
      }
    });
    cdp.on('Network.responseReceived', (p) => {
      const resp = p['response'] as { url?: string; status?: number } | undefined;
      const url = resp?.url ?? '';
      const status = resp?.status ?? 0;
      if (status >= 400 && !url.endsWith('/favicon.ico')) {
        badHttp.push(`${status} ${url}`);
      }
    });
  };

  const cdp = await openCdpSession(pageWs);
  await attachWatchers(cdp);

  return {
    proc,
    debugPort,
    browserWs,
    cdp,
    userDataDir,
    pageErrors,
    consoleErrors,
    badHttp,
    cspViolations,
    resetErrors() {
      pageErrors.length = 0;
      consoleErrors.length = 0;
      badHttp.length = 0;
      cspViolations.length = 0;
    },
    async openExtraTab(url: string) {
      const put = await fetch(`http://127.0.0.1:${debugPort}/json/new?${encodeURIComponent(url)}`, { method: 'PUT' });
      assert.equal(put.status, 200);
      const info = (await put.json()) as { id: string; webSocketDebuggerUrl: string };
      const tabCdp = await openCdpSession(info.webSocketDebuggerUrl);
      await attachWatchers(tabCdp);
      return {
        cdp: tabCdp,
        targetId: info.id,
        async close() {
          try { tabCdp.close(); } catch { /* ignore */ }
          await fetch(`http://127.0.0.1:${debugPort}/json/close/${info.id}`).catch(() => {});
        },
      };
    },
    async stop() {
      try { cdp.close(); } catch { /* ignore */ }
      if (proc.exitCode === null) {
        try { proc.kill('SIGTERM'); } catch { /* ignore */ }
        const killAt = Date.now() + 3_000;
        while (proc.exitCode === null && Date.now() < killAt) await sleep(40);
        if (proc.exitCode === null) {
          try { proc.kill('SIGKILL'); } catch { /* ignore */ }
          await sleep(80);
        }
      }
      rmSync(userDataDir, { recursive: true, force: true });
    },
  };
}

async function evalJs<T>(cdp: CdpSession, expression: string): Promise<T> {
  const res = await cdp.send('Runtime.evaluate', {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (res['exceptionDetails']) {
    const d = res['exceptionDetails'] as { text?: string; exception?: { description?: string } };
    throw new Error(`evalJs failed: ${d.exception?.description ?? d.text ?? JSON.stringify(d)}`);
  }
  const r = res['result'] as { value?: T } | undefined;
  return r?.value as T;
}

async function waitFor(cdp: CdpSession, predicateExpr: string, timeoutMs = 8_000, label = predicateExpr): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ok = await evalJs<boolean>(cdp, `Boolean(${predicateExpr})`);
    if (ok) return;
    await sleep(40);
  }
  throw new Error(`Timed out after ${timeoutMs}ms waiting for: ${label}`);
}

async function setViewport(
  cdp: CdpSession,
  width: number,
  height: number,
  mobile = false,
  deviceScaleFactor = 2,
): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor,
    mobile,
  });
}

async function capturePng(cdp: CdpSession, name: string): Promise<void> {
  if (!SCREENSHOT_DIR) return;
  mkdirSync(SCREENSHOT_DIR, { recursive: true });
  await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
  const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
  const data = String(res['data'] ?? '');
  assert.ok(data.length > 100, `screenshot ${name} must be non-empty`);
  writeFileSync(join(SCREENSHOT_DIR, `${name}.png`), Buffer.from(data, 'base64'));
}

async function navigateAndWaitReady(
  cdp: CdpSession,
  url: string,
  opts: { readonly expectPlugins?: boolean } = {},
): Promise<void> {
  await cdp.send('Page.navigate', { url });
  await waitFor(
    cdp,
    `document.readyState === 'complete' && window.__impWorkbench && document.querySelector('[data-widget="workbench.shell"]')`,
    10_000,
    `workbench shell ready at ${url}`,
  );
  if (opts.expectPlugins !== false) {
    await waitFor(
      cdp,
      `document.querySelector('[data-widget="models.quota_pill"]') && document.querySelector('[data-widget="swarm.agents_pet"]')`,
      10_000,
      `models.quota_pill + swarm.agents_pet chrome mounted at ${url}`,
    );
  }
  await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
}

type SqlJson = { Int: number } | { Real: number } | { Text: string } | { Bool: boolean } | { Json: unknown } | 'Null';
const sqlVal = (v: unknown): SqlJson => {
  if (v === null || v === undefined) return 'Null';
  if (typeof v === 'boolean') return { Bool: v };
  if (typeof v === 'number') return Number.isInteger(v) ? { Int: v } : { Real: v };
  if (typeof v === 'string') return { Text: v };
  return { Text: JSON.stringify(v) };
};
const REAL_COLS = new Set([
  'quota_pct', 'remaining_fraction', 'burn_pct_per_hr', 'delta_pct', 'latency_p50_ms',
  'weighted_units', 'billed_usd', 'shadow_usd',
]);
const sqlRow = (obj: Record<string, unknown>, extraReal: readonly string[] = []): Record<string, SqlJson> => {
  const out: Record<string, SqlJson> = {};
  for (const [k, v] of Object.entries(obj)) {
    if (k === 'meta' && typeof v === 'string') out[k] = { Json: JSON.parse(v) };
    else if (typeof v === 'number' && (REAL_COLS.has(k) || extraReal.includes(k))) out[k] = { Real: v };
    else out[k] = sqlVal(v);
  }
  return out;
};

let opCounter = 0;
async function commitOps(baseUrl: string, ops: unknown[], storeAlias?: string): Promise<void> {
  const qs = storeAlias ? `?store_id=${encodeURIComponent(storeAlias)}` : '';
  const res = await fetch(`${baseUrl}/api/commit${qs}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      client_op_id: `wint-seed-${Date.now()}-${++opCounter}`,
      preconditions: [],
      ops,
    }),
  });
  const body = await res.text();
  assert.equal(res.status, 200, `POST /api/commit${qs} failed (${res.status}): ${body}`);
}

/**
 * Seeds a rich, realistic integrated workspace across `store.db` AND sibling `telemetry.db`:
 * - 4 agents (2 working, 1 idle, 1 attention/degraded with error note) + `working_on` edges
 * - 2 resolved `knowledge` (`aux://`) artifacts (markdown design note + benchmark report)
 * - 4 chronological root messages (markdown, fenced Rust code, `@mention`, resolved `aux://` chip,
 *   unresolved `aux://kn-missing`, inline `<html-widget>` status scorecard, reply thread with 2 replies)
 * - Full `models` + sibling `telemetry.db` `quota_buckets` / `quota_samples` / `usage` regime matrix:
 *   metered healthy (`claude-opus-4-6`), metered tight/guardrail-blocked (`claude-sonnet-4-6`, 7%),
 *   shared-slot pool (`gemini-2.5-pro` + `gemini-2.5-flash` sharing `vertex:gemini-shared`),
 *   unmetered (`no_limit = true`, `local-qwen-coder`), unknown quota (`remaining_fraction = null`,
 *   `openai-o3`, NEVER `0%`), verified `0` 429s vs untracked `—` 429s, and stale bucket (`> 10 min` old),
 *   plus 14 time-series burn samples and per-agent usage rows.
 */
async function seedRealisticWorkspace(baseUrl: string): Promise<{
  readonly now: number;
  readonly rootThreadId: string;
  readonly widgetMsgId: string;
  readonly docId: string;
}> {
  // Touch `/api/models` and `/api/quota/history` once so the real Rust ORM schemas register
  // `models` on `store.db` and `quota_buckets` + `quota_samples` + `usage` on sibling `telemetry.db`.
  const mr = await fetch(`${baseUrl}/api/models`);
  assert.equal(mr.status, 200);
  const storesRes = (await (await fetch(`${baseUrl}/api/stores`)).json()) as {
    mounted_stores?: ReadonlyArray<{ store_id?: string; path?: string; name?: string }>;
  };
  const primaryStorePath = storesRes.mounted_stores?.[0]?.path ?? '';
  assert.ok(primaryStorePath.endsWith('store.db'), `expected primary store.db in ${JSON.stringify(storesRes)}`);
  const telemetryPath = primaryStorePath.replace(/store\.db$/, 'telemetry.db');
  const qr = await fetch(`${baseUrl}/api/quota/history?window=24h`);
  assert.equal(qr.status, 200);

  const now = Date.now();
  const rootThreadId = 'msg-0101';
  const widgetMsgId = 'msg-0103';
  const docId = 'kn-0042';

  // 1. Seed `models` table in primary `store.db` covering all 6 quota regimes.
  const models: Record<string, unknown>[] = [
    {
      id: 'claude-opus-4-6',
      provider: 'anthropic',
      tier: 'flagship',
      display_name: 'Claude Opus 4.6',
      status: 'ready',
      available: true,
      quota_pct: 74.0,
      bucket_id: 'opus-tier4',
      bucket_display_name: 'Anthropic Opus Tier 4',
      surface: 'api',
      sharing_scope: 'dedicated',
      capacity: 1000,
      capacity_unit: 'requests',
      window: '5h',
      no_limit: false,
      remaining_units_est: 740,
      meta: JSON.stringify({ context_window: 200_000, bucket_key: 'anthropic:api:opus-tier4' }),
      max_tokens: 200_000,
    },
    {
      id: 'claude-sonnet-4-6',
      provider: 'anthropic',
      tier: 'balanced',
      display_name: 'Claude Sonnet 4.6',
      status: 'ready',
      available: true,
      quota_pct: 7.0,
      bucket_id: 'sonnet-tier4',
      bucket_display_name: 'Anthropic Sonnet Guarded',
      surface: 'api',
      sharing_scope: 'dedicated',
      capacity: 2000,
      capacity_unit: 'requests',
      window: '5h',
      no_limit: false,
      remaining_units_est: 140,
      meta: JSON.stringify({
        context_window: 200_000,
        bucket_key: 'anthropic:api:sonnet-tier4',
        guardrail_blocked: true,
        guardrail_reason: 'Below 10% floor — auto-failover active',
      }),
      max_tokens: 200_000,
    },
    {
      id: 'gemini-2.5-pro',
      provider: 'gemini',
      tier: 'flagship',
      display_name: 'Gemini 2.5 Pro',
      status: 'ready',
      available: true,
      quota_pct: 62.0,
      bucket_id: 'gemini-shared',
      bucket_display_name: 'Gemini Shared Pool',
      surface: 'vertex',
      sharing_scope: 'shared_pool',
      capacity: 5000,
      capacity_unit: 'rpm',
      window: '1d',
      no_limit: false,
      remaining_units_est: 3100,
      meta: JSON.stringify({ context_window: 1_048_576, bucket_key: 'gemini:vertex:gemini-shared' }),
      max_tokens: 1_048_576,
    },
    {
      id: 'gemini-2.5-flash',
      provider: 'gemini',
      tier: 'fast',
      display_name: 'Gemini 2.5 Flash',
      status: 'ready',
      available: true,
      quota_pct: 62.0,
      bucket_id: 'gemini-shared',
      bucket_display_name: 'Gemini Shared Pool',
      surface: 'vertex',
      sharing_scope: 'shared_pool',
      capacity: 5000,
      capacity_unit: 'rpm',
      window: '1d',
      no_limit: false,
      remaining_units_est: 3100,
      meta: JSON.stringify({ context_window: 1_048_576, bucket_key: 'gemini:vertex:gemini-shared' }),
      max_tokens: 1_048_576,
    },
    {
      id: 'local-qwen-coder',
      provider: 'local',
      tier: 'local',
      display_name: 'Qwen 3 Coder (Local)',
      status: 'ready',
      available: true,
      quota_pct: null,
      bucket_id: 'local-unlimited',
      bucket_display_name: 'Local Workstation',
      surface: 'local',
      sharing_scope: 'dedicated',
      no_limit: true,
      meta: JSON.stringify({ context_window: 131_072, bucket_key: 'local:local:local-unlimited' }),
      max_tokens: 131_072,
    },
    {
      id: 'openai-o3',
      provider: 'openai',
      tier: 'reasoning',
      display_name: 'OpenAI o3',
      status: 'ready',
      available: true,
      quota_pct: null,
      bucket_id: 'openai-unreported',
      bucket_display_name: 'OpenAI Unreported Headers',
      surface: 'api',
      sharing_scope: 'dedicated',
      no_limit: false,
      meta: JSON.stringify({ context_window: 200_000, bucket_key: 'openai:api:openai-unreported' }),
      max_tokens: 200_000,
    },
  ];

  // 2. Seed actors, knowledge docs (`aux://`), messages, and typed graph edges in `store.db`.
  const graphOps: unknown[] = [
    ...models.map((m) => ({
      TablePut: { table: 'models', pk: { Text: String(m['id']) }, values: sqlRow(m) },
    })),
    // Actors
    {
      PutNode: {
        id: 'lead',
        tags: ['actor', 'agent', 'role:lead', 'standing'],
        body: {
          name: 'lead',
          role: 'lead',
          status: 'working',
          model: 'claude-opus-4-6',
          provider: 'anthropic',
          summary: 'Coordinating Phase 3 Workbench integration & verifying zero-seam boot budget',
          active_form: 'Reviewing store transport & theme token parity',
          heartbeat_ms: now - 8_000,
          updated_at: now - 8_000,
          tokens_in: 148_200,
          tokens_out: 19_400,
        },
      },
    },
    {
      PutNode: {
        id: 'builder',
        tags: ['actor', 'agent', 'role:worker'],
        body: {
          name: 'builder',
          role: 'worker',
          status: 'working',
          model: 'gemini-2.5-pro',
          provider: 'gemini',
          summary: 'Implementing capability-guarded widget mounts and live quota drawer actions',
          active_form: 'Running headless Chrome CDP verification',
          heartbeat_ms: now - 5_000,
          updated_at: now - 5_000,
          tokens_in: 214_600,
          tokens_out: 31_850,
        },
      },
    },
    {
      PutNode: {
        id: 'reviewer',
        tags: ['actor', 'agent', 'role:reviewer', 'standing'],
        body: {
          name: 'reviewer',
          role: 'reviewer',
          status: 'idle',
          model: 'claude-opus-4-6',
          provider: 'anthropic',
          summary: 'Standing by for single-pass architecture & boundary audit',
          heartbeat_ms: now - 22_000,
          updated_at: now - 22_000,
          tokens_in: 62_100,
          tokens_out: 7_300,
        },
      },
    },
    {
      PutNode: {
        id: 'bench',
        tags: ['actor', 'agent', 'role:worker'],
        body: {
          name: 'bench',
          role: 'worker',
          status: 'error',
          model: 'claude-sonnet-4-6',
          provider: 'anthropic',
          summary: 'Hit Sonnet 10% quota floor during throughput sweep — awaiting model reroute',
          last_error: 'guardrail_blocked: anthropic:api:sonnet-tier4 at 7% remaining',
          heartbeat_ms: now - 14_000,
          updated_at: now - 14_000,
          tokens_in: 95_400,
          tokens_out: 11_200,
        },
      },
    },
    // Resolved `aux://` knowledge artifact
    {
      PutNode: {
        id: docId,
        tags: ['knowledge', 'doc', 'kind:doc'],
        body: {
          kind: 'doc',
          title: 'Workbench Minimal Architecture',
          summary: 'Four flat surfaces, passive top-right status, and an active bottom omnibox with zero channels.',
          format: 'markdown',
          author: 'lead',
          version: 2,
          body: [
            '# Workbench Minimal Architecture',
            '',
            'Every surface mounts from a capability-scoped plugin manifest over the pure `Store` graph:',
            '',
            '- **Chat** — chronological Omni-Chat stream with collapsible reply thread.',
            '- **Quota** — honest multi-regime model & bucket capacity with sparse default switching.',
            '- **Agents** — live actor health, current task, and one-click model/thread pivots.',
            '- **Settings** — 6-layer precedence editor preserving every user comment byte-for-byte.',
          ].join('\n'),
          updated_at: now - 180_000,
        },
      },
    },
    // Root message 1 (has 2 replies -> opens thread pane)
    {
      PutNode: {
        id: rootThreadId,
        tags: ['message'],
        body: {
          author: 'lead',
          role: 'lead',
          seq: 1,
          created_at: now - 420_000,
          text: `Kicking off the unified Workbench integration pass with @builder and @reviewer. Published the final surface contract in aux://${docId} — keep initial boot strictly under \`30 KiB\` gzipped and preserve zero cross-plugin imports.`,
        },
      },
    },
    { PutEdge: { src: rootThreadId, dst: 'agent:builder', kind: 'mentions' } },
    { PutEdge: { src: rootThreadId, dst: 'agent:reviewer', kind: 'mentions' } },
    { PutEdge: { src: rootThreadId, dst: `node:${docId}`, kind: 'about' } },
    // Two replies on rootThreadId
    {
      PutNode: {
        id: 'msg-0101-r1',
        tags: ['message'],
        body: {
          author: 'builder',
          role: 'worker',
          seq: 2,
          created_at: now - 360_000,
          text: 'Wired `guardState` edge and outbox forwarding plus the sibling `telemetry.db` read bridge. Static boot closure sits at **23.8 KiB** stripped-gz with 6.3 KiB headroom.',
        },
      },
    },
    { PutEdge: { src: 'msg-0101-r1', dst: `node:${rootThreadId}`, kind: 'reply_to' } },
    {
      PutNode: {
        id: 'msg-0101-r2',
        tags: ['message'],
        body: {
          author: 'reviewer',
          role: 'reviewer',
          seq: 3,
          created_at: now - 300_000,
          text: 'Confirmed zero domain imports in `ui/` and clean capability checks on `edges`, `outbox`, and `dismissOp`. Ready for the live end-to-end sweep.',
        },
      },
    },
    { PutEdge: { src: 'msg-0101-r2', dst: `node:${rootThreadId}`, kind: 'reply_to' } },
    // Root message 2 (markdown + concise Rust code block)
    {
      PutNode: {
        id: 'msg-0102',
        tags: ['message'],
        body: {
          author: 'builder',
          role: 'worker',
          seq: 4,
          created_at: now - 210_000,
          text: [
            'All three first-party plugin bundles are now embedded in `imp` for standalone binaries outside the source tree:',
            '',
            '```rust',
            'pub const fn oss_embedded_plugin_ui_assets() -> &\'static [(&\'static str, EmbeddedPack)] {',
            '    &[("workbench", WORKBENCH_UI), ("models", MODELS_UI), ("swarm", SWARM_UI)]',
            '}',
            '```',
          ].join('\n'),
        },
      },
    },
    // Root message 3 (sandboxed `<html-widget>` rendered via real `/api/frame` with theme tokens + key-bubble!)
    {
      PutNode: {
        id: widgetMsgId,
        tags: ['message'],
        body: {
          author: 'reviewer',
          role: 'reviewer',
          seq: 5,
          created_at: now - 90_000,
          text: [
            'Gate verification scorecard across all deterministic and live browser checks (note pending draft `aux://kn-pending` stays plain):',
            '',
            '<html-widget><style>',
            '  .card { display: grid; grid-template-columns: repeat(auto-fit, minmax(128px, 1fr)); gap: 10px 14px; padding: 6px 8px;',
            '    color: var(--imp-fg); font: 13px/1.4 var(--imp-font-sans, system-ui, sans-serif); font-variant-numeric: tabular-nums; }',
            '  .k { font-size: 11px; color: var(--imp-fg-muted); letter-spacing: 0.02em; }',
            '  .v { font-size: 15px; font-weight: 600; margin-top: 3px; white-space: nowrap; }',
            '  .sub { font-size: 12px; font-weight: 500; color: var(--imp-fg-muted); }',
            '  .ok { color: var(--imp-ok, var(--imp-accent)); }',
            '</style><div class="card" data-wint-scorecard="1">',
            '  <div><div class="k">Boot Closure</div><div class="v">23.8 KiB <span class="sub">/ 30 KiB</span></div></div>',
            '  <div><div class="k">Core Bundle</div><div class="v">103.4 KiB <span class="sub">/ 104 KiB</span></div></div>',
            '  <div><div class="k">Live Suites</div><div class="v ok">80 / 80 pass</div></div>',
            '</div><script>window.__wintFrameAlive = true;</script></html-widget>',
          ].join('\n'),
        },
      },
    },
    // Actor `working_on` edges pointing to the root thread
    { PutEdge: { src: 'lead', dst: `node:${rootThreadId}`, kind: 'working_on' } },
    { PutEdge: { src: 'builder', dst: `node:${rootThreadId}`, kind: 'working_on' } },
    { PutEdge: { src: 'bench', dst: `node:${rootThreadId}`, kind: 'working_on' } },
  ];
  await commitOps(baseUrl, graphOps);

  // 3. Seed sibling `telemetry.db` (`quota_buckets`, `quota_samples`, `usage`) covering every §6.2 #5 regime.
  const resetIn3h = now + 3 * 3_600_000;
  const resetIn45m = now + 45 * 60_000;
  const resetIn18h = now + 18 * 3_600_000;
  const buckets: Record<string, unknown>[] = [
    {
      bucket_key: 'anthropic:api:opus-tier4',
      provider: 'anthropic',
      surface: 'api',
      bucket_id: 'opus-tier4',
      display_name: 'Anthropic Opus Tier 4',
      sharing_scope: 'dedicated',
      capacity: 1000,
      capacity_unit: 'requests',
      window: '5h',
      no_limit: false,
      remaining_fraction: 0.74,
      remaining_units_est: 740,
      reset_time_ms: resetIn3h,
      burn_pct_per_hr: 6.4,
      delta_pct: -6.4,
      meta: JSON.stringify({
        regime: 'metered',
        tracks_429: true,
        errors_429_24h: 0,
        member_models: ['claude-opus-4-6'],
      }),
      updated_ms: now - 30_000,
    },
    {
      bucket_key: 'anthropic:api:sonnet-tier4',
      provider: 'anthropic',
      surface: 'api',
      bucket_id: 'sonnet-tier4',
      display_name: 'Anthropic Sonnet Guarded',
      sharing_scope: 'dedicated',
      capacity: 2000,
      capacity_unit: 'requests',
      window: '5h',
      no_limit: false,
      remaining_fraction: 0.07,
      remaining_units_est: 140,
      reset_time_ms: resetIn45m,
      burn_pct_per_hr: 18.2,
      delta_pct: -18.2,
      meta: JSON.stringify({
        regime: 'metered',
        guardrail_blocked: true,
        guardrail_floor_pct: 10,
        guardrail_reason: 'Below 10% floor — auto-failover active',
        tracks_429: true,
        errors_429_24h: 3,
        member_models: ['claude-sonnet-4-6'],
      }),
      updated_ms: now - 25_000,
    },
    {
      bucket_key: 'gemini:vertex:gemini-shared',
      provider: 'gemini',
      surface: 'vertex',
      bucket_id: 'gemini-shared',
      display_name: 'Gemini Shared Pool',
      sharing_scope: 'shared_pool',
      capacity: 5000,
      capacity_unit: 'rpm',
      window: '1d',
      no_limit: false,
      remaining_fraction: 0.62,
      remaining_units_est: 3100,
      reset_time_ms: resetIn18h,
      burn_pct_per_hr: 4.1,
      delta_pct: -4.1,
      meta: JSON.stringify({
        regime: 'shared_pool',
        tracks_429: true,
        errors_429_24h: 0,
        member_models: ['gemini-2.5-pro', 'gemini-2.5-flash'],
      }),
      updated_ms: now - 20_000,
    },
    {
      bucket_key: 'local:local:local-unlimited',
      provider: 'local',
      surface: 'local',
      bucket_id: 'local-unlimited',
      display_name: 'Local Workstation',
      sharing_scope: 'dedicated',
      no_limit: true,
      remaining_fraction: null,
      remaining_units_est: null,
      reset_time_ms: null,
      burn_pct_per_hr: null,
      delta_pct: null,
      meta: JSON.stringify({
        regime: 'unmetered',
        tracks_429: false,
        member_models: ['local-qwen-coder'],
      }),
      updated_ms: now - 15_000,
    },
    {
      bucket_key: 'openai:api:openai-unreported',
      provider: 'openai',
      surface: 'api',
      bucket_id: 'openai-unreported',
      display_name: 'OpenAI Unreported Headers',
      sharing_scope: 'dedicated',
      no_limit: false,
      remaining_fraction: null,
      remaining_units_est: null,
      reset_time_ms: null,
      burn_pct_per_hr: null,
      delta_pct: null,
      meta: JSON.stringify({
        regime: 'unknown',
        tracks_429: false,
        member_models: ['openai-o3'],
      }),
      updated_ms: now - 1_200_000, // 20m stale
    },
  ];

  const samples: Record<string, unknown>[] = [];
  for (let i = 0; i < 8; i++) {
    const ts = now - (7 - i) * 30 * 60_000;
    samples.push(
      {
        id: `smp-opus-${i}`,
        bucket_key: 'anthropic:api:opus-tier4',
        ts_ms: ts,
        remaining_fraction: Number((0.95 - i * 0.03).toFixed(3)),
        tokens_in: 24_000 + i * 2_500,
        tokens_cached: 12_000,
        tokens_out: 4_200 + i * 400,
        tokens_thought: 1_100,
        requests: 18 + i * 2,
        errors_429: 0,
        latency_p50_ms: 820 + i * 15,
      },
      {
        id: `smp-sonnet-${i}`,
        bucket_key: 'anthropic:api:sonnet-tier4',
        ts_ms: ts,
        remaining_fraction: Number((0.63 - i * 0.08).toFixed(3)),
        tokens_in: 41_000 + i * 3_000,
        tokens_cached: 18_000,
        tokens_out: 6_800,
        tokens_thought: 900,
        requests: 44 + i * 5,
        errors_429: i >= 5 ? 1 : 0,
        latency_p50_ms: 610 + i * 25,
      },
      {
        id: `smp-gemini-${i}`,
        bucket_key: 'gemini:vertex:gemini-shared',
        ts_ms: ts,
        remaining_fraction: Number((0.83 - i * 0.03).toFixed(3)),
        tokens_in: 58_000 + i * 4_100,
        tokens_cached: 30_000,
        tokens_out: 9_100,
        tokens_thought: 2_200,
        requests: 35 + i * 3,
        errors_429: 0,
        latency_p50_ms: 540 + i * 10,
      },
    );
  }

  const usageRows: Record<string, unknown>[] = [
    {
      id: 'usg-1',
      ts_ms: now - 120_000,
      agent_id: 'lead',
      provider: 'anthropic',
      endpoint: 'api',
      bucket_key: 'anthropic:api:opus-tier4',
      model: 'claude-opus-4-6',
      requests: 32,
      tokens_in: 148_200,
      tokens_cached: 84_000,
      tokens_cache_write: 12_000,
      tokens_out: 19_400,
      tokens_thought: 6_200,
      latency_ms: 890,
      http_status: 200,
      errors_429: 0,
      source: 'live',
    },
    {
      id: 'usg-2',
      ts_ms: now - 90_000,
      agent_id: 'builder',
      provider: 'gemini',
      endpoint: 'vertex',
      bucket_key: 'gemini:vertex:gemini-shared',
      model: 'gemini-2.5-pro',
      requests: 48,
      tokens_in: 214_600,
      tokens_cached: 120_000,
      tokens_cache_write: 15_000,
      tokens_out: 31_850,
      tokens_thought: 9_400,
      latency_ms: 570,
      http_status: 200,
      errors_429: 0,
      source: 'live',
    },
    {
      id: 'usg-3',
      ts_ms: now - 60_000,
      agent_id: 'bench',
      provider: 'anthropic',
      endpoint: 'api',
      bucket_key: 'anthropic:api:sonnet-tier4',
      model: 'claude-sonnet-4-6',
      requests: 61,
      tokens_in: 95_400,
      tokens_cached: 32_000,
      tokens_cache_write: 8_000,
      tokens_out: 11_200,
      tokens_thought: 2_800,
      latency_ms: 740,
      http_status: 429,
      errors_429: 3,
      source: 'live',
    },
  ];

  const telDb = new DatabaseSync(telemetryPath);
  try {
    const insertRows = (table: string, rows: ReadonlyArray<Record<string, unknown>>): void => {
      for (const r of rows) {
        const cols = Object.keys(r);
        const placeholders = cols.map(() => '?').join(', ');
        const vals = cols.map((c) => {
          const v = r[c];
          if (v === undefined) return null;
          if (typeof v === 'boolean') return v ? 1 : 0;
          return v as string | number | null;
        });
        telDb.prepare(`INSERT OR REPLACE INTO ${table} (${cols.join(', ')}) VALUES (${placeholders})`).run(...vals);
      }
    };
    insertRows('quota_buckets', buckets.map((b) => ({ ...b, version: 1, updated_at: Number(b['updated_ms'] ?? now) })));
    insertRows('quota_samples', samples);
    insertRows('usage', usageRows);
    telDb
      .prepare(`INSERT INTO events (kind, actor, target, payload, created_at) VALUES (?, ?, ?, ?, ?)`)
      .run('table.put', 'seed', 'quota_buckets', '{}', now);
  } finally {
    telDb.close();
  }
  // Invalidate observatory read cache after telemetry.db writes.
  assert.equal((await fetch(`${baseUrl}/api/models?force=1`)).status, 200);

  return { now, rootThreadId, widgetMsgId, docId };
}

describe('Phase 3 W-INT — full integrated Workbench (W2 + W3 + W4) live headless Chrome CDP', { skip: SKIP_REASON }, () => {
  let srv!: LiveServer;
  let chrome!: ChromeHarness;
  let seeded!: Awaited<ReturnType<typeof seedRealisticWorkspace>>;
  const tmpParent = resolveTmpParent();
  let baselineTmpEntries = new Set<string>();

  const assertZeroRuntimeErrors = (context: string): void => {
    assert.deepEqual(chrome.pageErrors, [], `${context}: expected 0 uncaught page errors`);
    assert.deepEqual(chrome.cspViolations, [], `${context}: expected 0 CSP violations`);
    assert.deepEqual(chrome.consoleErrors, [], `${context}: expected 0 console errors`);
    assert.deepEqual(chrome.badHttp, [], `${context}: expected 0 HTTP >= 400 responses`);
  };

  before(async () => {
    baselineTmpEntries = new Set(
      readdirSync(tmpParent).filter((n) => n.startsWith('imp-wint-srv-') || n.startsWith('imp-wint-chrome-')),
    );
    // Boot standalone `imp ui` from an empty `/tmp` working directory with `--no-hot-reload`
    // (zero `--frontend-dir`, zero `--plugin-dir`, zero repo files in cwd) and seed realistic data.
    const seedSrv = await startImpUiServer(INITIAL_CONFIG_TOML, { includeTelemetryAlias: true });
    try {
      seeded = await seedRealisticWorkspace(seedSrv.baseUrl);
    } catch (err) {
      await seedSrv.stop();
      throw err;
    }
    // Keep serving from the exact same standalone `/tmp` store.db + sibling telemetry.db (and prove
    // sibling telemetry.db reads through default `store` with ZERO `?store=tel` parameter from UI!).
    srv = seedSrv;
    chrome = await launchChrome();
  });

  after(async () => {
    await chrome?.stop();
    await srv?.stop();
    const afterEntries = readdirSync(tmpParent).filter(
      (n) => (n.startsWith('imp-wint-srv-') || n.startsWith('imp-wint-chrome-')) && !baselineTmpEntries.has(n),
    );
    assert.deepEqual(afterEntries, [], 'expected 0 leaked imp-wint-* temp directories');
  });

  it('Oracle #1 + standalone /tmp binary + canonical / cutover + dev /__gallery: passive top-right (models.quota_pill order 10 left + 4-mood cat swarm.agents_pet order 20 right) & active bottom bar + mobile + VK', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    // 1a. Pure standalone binary check (no `--stores` alias, empty `/tmp` cwd, `--no-hot-reload`):
    //     all 3 embedded plugin UI bundles (`workbench`, `models`, `swarm`) served with 0 404s,
    //     prod `/__gallery` strictly 404, and legacy `/` untouched.
    const pureSrv = await startImpUiServer(INITIAL_CONFIG_TOML);
    try {
      const galProd = await fetch(`${pureSrv.baseUrl}/__gallery`);
      assert.equal(galProd.status, 404, 'prod /__gallery must return 404 when --no-hot-reload / outside source tree');
      const galAssetProd = await fetch(`${pureSrv.baseUrl}/__gallery/index.js`);
      assert.equal(galAssetProd.status, 404, 'prod /__gallery/index.js must return 404');

      const manifestRes = await fetch(`${pureSrv.baseUrl}/api/mvp/plugins`);
      assert.equal(manifestRes.status, 200);
      const manifest = (await manifestRes.json()) as {
        enabled: { name: string; entryUrl: string; styleUrls: string[] }[];
        disabled: string[];
      };
      const enabledNames = manifest.enabled.map((e) => e.name).sort();
      for (const required of ['models', 'swarm', 'workbench']) {
        assert.ok(
          enabledNames.includes(required),
          `standalone embedded imp must advertise ${required}, got ${JSON.stringify(enabledNames)}`,
        );
      }
      for (const e of manifest.enabled) {
        const jsRes = await fetch(`${pureSrv.baseUrl}${e.entryUrl}`);
        assert.equal(jsRes.status, 200, `${e.entryUrl} must serve 200 from embedded binary`);
        for (const css of e.styleUrls) {
          const cssRes = await fetch(`${pureSrv.baseUrl}${css}`);
          assert.equal(cssRes.status, 200, `${css} must serve 200 from embedded binary`);
          const cssText = await cssRes.text();
          assert.match(cssText, /@layer\s+widgets\b/, `${css} must scope styles into @layer widgets`);
        }
      }

      // W5a cutover: canonical `/`, `/index.html`, stale `/?layout=mvp`, and `/?layout=legacy`
      // all serve the single canonical Workbench shell (no dual-UI legacy fallback).
      for (const route of ['/', '/index.html', '/?layout=mvp', '/?layout=legacy']) {
        const res = await fetch(`${pureSrv.baseUrl}${route}`);
        assert.equal(res.status, 200, `${route} must return 200`);
        const html = await res.text();
        assert.ok(html.includes('data-imp-shell="mvp"'), `${route} must serve canonical Workbench shell`);
      }
      // `/guardrails` 303-redirects to `/?view=guardrails` (dropping any stale `layout=mvp`, keeping deep-link params).
      const grPlain = await fetch(`${pureSrv.baseUrl}/guardrails`, { redirect: 'manual' });
      assert.equal(grPlain.status, 303);
      assert.equal(grPlain.headers.get('location'), '/?view=guardrails');
      const grDeep = await fetch(`${pureSrv.baseUrl}/guardrails?layout=mvp&window=24h`, { redirect: 'manual' });
      assert.equal(grDeep.status, 303);
      assert.equal(grDeep.headers.get('location'), '/?view=guardrails&window=24h');

      await setViewport(cdp, 1440, 900, false);
      await navigateAndWaitReady(cdp, `${pureSrv.baseUrl}/`);
      const rootLoc = await evalJs<{ pathname: string; search: string }>(
        cdp,
        `({ pathname: location.pathname, search: location.search })`,
      );
      assert.deepEqual(rootLoc, { pathname: '/', search: '' }, 'canonical / must stay clean without ?layout=mvp');

      // Stale `/?layout=mvp` and `/?layout=mvp&view=quota&tab=guardrails&window=24h` normalize in-place
      // via `history.replaceState` with zero extra history entry pushed.
      const histBeforePlain = await evalJs<number>(cdp, `history.length`);
      await navigateAndWaitReady(cdp, `${pureSrv.baseUrl}/?layout=mvp`);
      const afterPlain = await evalJs<{ pathname: string; search: string; delta: number }>(
        cdp,
        `({ pathname: location.pathname, search: location.search, delta: history.length - ${histBeforePlain} })`,
      );
      assert.equal(afterPlain.pathname, '/');
      assert.equal(afterPlain.search, '', 'stale /?layout=mvp must strip ?layout=mvp on load');
      assert.ok(afterPlain.delta <= 1, `stale /?layout=mvp must use replaceState (no extra history entry), delta=${afterPlain.delta}`);

      const histBeforeDeep = await evalJs<number>(cdp, `history.length`);
      await navigateAndWaitReady(cdp, `${pureSrv.baseUrl}/?layout=mvp&view=quota&tab=guardrails&window=5m#sec`);
      const afterDeep = await evalJs<{ search: string; hash: string; delta: number; tab: string; window: string }>(
        cdp,
        `({ search: location.search, hash: location.hash, delta: history.length - ${histBeforeDeep}, tab: window.__impWorkbench?.params?.value?.tab || '', window: window.__impWorkbench?.params?.value?.window || '' })`,
      );
      assert.equal(afterDeep.search, '?view=quota&tab=guardrails&window=5m', 'stale ?layout=mvp must strip while preserving deep-link params');
      assert.equal(afterDeep.hash, '#sec', 'stale ?layout=mvp strip must preserve URL hash');
      assert.equal(afterDeep.tab, 'guardrails');
      assert.equal(afterDeep.window, '5m');
      assert.ok(afterDeep.delta <= 1, `stale deep-link must use replaceState (no extra history entry), delta=${afterDeep.delta}`);

      // Following `/guardrails` in real Chrome lands on `/?view=guardrails` and mounts Quota > Guardrails with zero `layout=mvp`.
      await navigateAndWaitReady(cdp, `${pureSrv.baseUrl}/guardrails`);
      const afterGr = await evalJs<{ search: string; view: string; tab: string }>(
        cdp,
        `({ search: location.search, view: window.__impWorkbench?.params?.value?.view || '', tab: window.__impWorkbench?.params?.value?.tab || '' })`,
      );
      assert.ok(!afterGr.search.includes('layout=mvp'), `/guardrails must not carry layout=mvp: ${afterGr.search}`);
      assert.equal(afterGr.view, 'quota');
      assert.equal(afterGr.tab, 'guardrails');

      assertZeroRuntimeErrors('standalone empty-/tmp canonical / cutover');
    } finally {
      await pureSrv.stop();
    }

    // 1b. Dev-only `/__gallery`: serves the 53-component interactive gallery strictly under `--hot-reload` in repo tree.
    const devSrv = await startImpUiServer(INITIAL_CONFIG_TOML, { hotReload: true, cwd: REPO_ROOT });
    try {
      chrome.resetErrors();
      const galRes = await fetch(`${devSrv.baseUrl}/__gallery`);
      assert.equal(galRes.status, 200, 'dev /__gallery must serve 200 under --hot-reload with ui/gallery/');
      await cdp.send('Page.navigate', { url: `${devSrv.baseUrl}/__gallery` });
      await waitFor(
        cdp,
        `document.querySelectorAll('.imp-gallery-bar select').length === 0 && document.querySelectorAll('[data-gallery-card]').length >= 53 && Boolean(document.querySelector('imp-select[data-gallery-toggle="fixture"]'))`,
        10_000,
        'dev /__gallery 53-component showcase + themed <imp-select> toolbar rendered',
      );
      // The gallery's `<imp-avatar>` fallback card intentionally loads `/broken-404.png` to verify initials fallback.
      assert.deepEqual(chrome.pageErrors, [], 'dev /__gallery: expected 0 uncaught exceptions');
      assert.deepEqual(
        chrome.badHttp.filter((u) => !u.endsWith('/broken-404.png')),
        [],
        'dev /__gallery: expected 0 unexpected HTTP >= 400 responses',
      );
    } finally {
      await devSrv.stop();
    }

    // 1c. Desktop 1440x900 chrome audit on the rich seeded integrated server.
    chrome.resetErrors();
    await setViewport(cdp, 1440, 900, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
    await waitFor(
      cdp,
      `document.querySelector('[data-widget="swarm.feed"]') && document.body.textContent.includes('Kicking off the unified Workbench integration pass')`,
      10_000,
      'swarm.feed hydrated with seeded messages',
    );
    await sleep(260);
    await capturePng(cdp, '01-chat-default-light-1440');

    const chromeAudit = await evalJs<{
      quotaLeft: number;
      quotaTop: number;
      petLeft: number;
      petTop: number;
      quotaVisibleText: string;
      petVisibleText: string;
      quotaAria: string;
      petAria: string;
      petMood: string;
      petHasSvg: boolean;
      bottomSlots: string[];
      topbarNavCount: number;
      backDisabledAtRoot: boolean;
      backWidthAtRoot: number;
      omniboxWidth: number;
      placeholderCount: number;
      threadWidthAtIdle: number;
    }>(cdp, `(() => {
      const qp = document.querySelector('[data-widget="models.quota_pill"]');
      const pet = document.querySelector('[data-widget="swarm.agents_pet"]');
      const qpBtn = qp.querySelector('button') || qp;
      const petBtn = pet.querySelector('button') || pet;
      const visibleText = (root) => {
        const clone = root.cloneNode(true);
        for (const sr of clone.querySelectorAll('.imp-sr-only, [data-sr-only], imp-popover, [popover], style')) sr.remove();
        return (clone.textContent || '').trim();
      };
      const qpRect = qpBtn.getBoundingClientRect();
      const petRect = petBtn.getBoundingClientRect();
      const nav = document.querySelector('[data-widget="workbench.nav"]');
      const top = document.querySelector('[data-widget="workbench.topbar"]');
      const bb = document.querySelector('[data-widget="workbench.bottombar"]');
      const bbBtns = nav ? [...nav.querySelectorAll('button[data-slot-id]')] : [];
      const backBtn = nav ? nav.querySelector('button[data-slot-id="back"]') : null;
      const omni = bb.querySelector('imp-omnibox');
      const threadPane = document.querySelector('#pane-thread');
      return {
        quotaLeft: qpRect.left,
        quotaTop: qpRect.top,
        petLeft: petRect.left,
        petTop: petRect.top,
        quotaVisibleText: visibleText(qpBtn),
        petVisibleText: visibleText(petBtn),
        quotaAria: qpBtn.getAttribute('aria-label') || qp.getAttribute('aria-label') || '',
        petAria: petBtn.getAttribute('aria-label') || pet.getAttribute('aria-label') || '',
        petMood: pet.dataset.mood || petBtn.dataset.mood || pet.querySelector('[data-mood]')?.dataset.mood || '',
        petHasSvg: Boolean(pet.querySelector('svg')),
        bottomSlots: bbBtns.map((b) => b.dataset.slotId || ''),
        topbarNavCount: top ? top.querySelectorAll('button[data-slot-id]').length : 0,
        backDisabledAtRoot: Boolean(backBtn && (backBtn.disabled || backBtn.getAttribute('aria-disabled') === 'true')),
        backWidthAtRoot: backBtn ? Math.round(backBtn.getBoundingClientRect().width) : 0,
        omniboxWidth: omni ? Math.round(omni.getBoundingClientRect().width) : 0,
        placeholderCount: document.querySelectorAll('.imp-wb-placeholder').length,
        threadWidthAtIdle: threadPane ? Math.round(threadPane.getBoundingClientRect().width) : -1,
      };
    })()`);

    assert.equal(chromeAudit.placeholderCount, 0, 'zero fallback placeholder cards when plugins are enabled');
    assert.equal(chromeAudit.topbarNavCount, 0, 'topbar must contain zero global nav buttons');
    assert.ok(chromeAudit.quotaTop > 0 && chromeAudit.quotaTop < chromeAudit.petTop, `models.quota_pill (order 10, top=${chromeAudit.quotaTop}) must sit above swarm.agents_pet (order 20, top=${chromeAudit.petTop}) on desktop rail`);
    assert.equal(chromeAudit.quotaVisibleText, '', 'models.quota_pill must be strictly icon-only (0 visible label text)');
    assert.equal(chromeAudit.petVisibleText, '', 'swarm.agents_pet must be strictly icon-only (0 visible label text)');
    assert.ok(chromeAudit.quotaAria.length > 0, 'models.quota_pill must expose accessible label');
    assert.ok(chromeAudit.petAria.length > 0, 'swarm.agents_pet must expose accessible label');
    assert.equal(chromeAudit.petHasSvg, true, 'swarm.agents_pet must render animated cat SVG');
    assert.equal(chromeAudit.petMood, 'attention', 'with 1 error agent + 2 working agents, cat mood must be attention');
    assert.deepEqual(chromeAudit.bottomSlots, ['back', 'chat', 'models.quota_pill', 'swarm.agents_pet', 'feedback', 'settings'], 'exact 6 unified nav controls');
    assert.equal(chromeAudit.backDisabledAtRoot, true, '← Back disabled at root');
    assert.ok(chromeAudit.backWidthAtRoot >= 28, 'disabled ← Back remains rendered in place (never removed)');
    assert.ok(chromeAudit.omniboxWidth >= 240, 'bottom-bar omnibox rendered cleanly');
    assert.equal(chromeAudit.threadWidthAtIdle, 0, 'idle thread pane collapses cleanly to 0 px');

    // 1d. Hover `<imp-popover>` on both `models.quota_pill` and `swarm.agents_pet` + click -> Quota / Agents + `←` Back 0 px shift!
    const petCenter = await evalJs<{ x: number; y: number }>(cdp, `(() => {
      const el = document.querySelector('[data-widget="swarm.agents_pet"] button') || document.querySelector('[data-widget="swarm.agents_pet"]');
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
    })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: petCenter.x, y: petCenter.y });
    await sleep(320);
    const petPopVisible = await evalJs<boolean>(cdp, `(() => {
      const pop = document.querySelector('[data-widget="swarm.agents_pet"] imp-popover, [data-part="pet-popover"]');
      return Boolean(pop && !pop.hidden && (pop.textContent || '').includes('lead'));
    })()`);
    assert.equal(petPopVisible, true, 'hovering swarm.agents_pet opens <imp-popover> listing live agents');
    await capturePng(cdp, '02-chat-pet-popover-1440');

    // Click pet -> navigates to Agents (`view=agents`) with real `swarm.agents` mounted and `←` Back enabled with 0 px shift.
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: petCenter.x, y: petCenter.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: petCenter.x, y: petCenter.y, button: 'left', clickCount: 1 });
    await waitFor(cdp, `new URL(location.href).searchParams.get('view') === 'agents' && document.querySelector('[data-widget="swarm.agents"]')`, 6_000, 'pet click -> Agents');
    const backAfterNav = await evalJs<{ disabled: boolean; width: number }>(cdp, `(() => {
      const b = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="back"]');
      return { disabled: Boolean(b.disabled), width: Math.round(b.getBoundingClientRect().width) };
    })()`);
    assert.equal(backAfterNav.disabled, false, '← Back enabled after view navigation');
    assert.equal(backAfterNav.width, chromeAudit.backWidthAtRoot, '0 px layout shift when ← Back toggles enabled');

    // Hover & click `models.quota_pill` -> `<imp-popover>` then navigates to Quota (`view=quota`) with real `models.quota` mounted.
    const pillCenter = await evalJs<{ x: number; y: number }>(cdp, `(() => {
      const el = document.querySelector('[data-widget="models.quota_pill"] button') || document.querySelector('[data-widget="models.quota_pill"]');
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
    })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pillCenter.x, y: pillCenter.y });
    await sleep(320);
    const pillPopVisible = await evalJs<boolean>(cdp, `(() => {
      const pop = document.querySelector('[data-widget="models.quota_pill"] imp-popover, [data-part="pill-popover"]');
      return Boolean(pop && !pop.hidden && /anthropic|sonnet|opus/i.test(pop.textContent || ''));
    })()`);
    assert.equal(pillPopVisible, true, 'hovering models.quota_pill opens <imp-popover> listing top constrained buckets');

    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pillCenter.x, y: pillCenter.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pillCenter.x, y: pillCenter.y, button: 'left', clickCount: 1 });
    await waitFor(cdp, `new URL(location.href).searchParams.get('view') === 'quota' && document.querySelector('[data-widget="models.quota"]')`, 6_000, 'quota_pill click -> Quota');

    // Return to Chat via bottom-bar Chat icon, then verify mobile 390x844 `repeat(4,1fr)` >= 44x44 + VK hide/inert.
    await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="chat"]').click()`);
    await waitFor(cdp, `window.__impWorkbench.params.peek().view === 'chat'`, 4_000, 'back to Chat');

    await setViewport(cdp, 390, 844, true);
    await sleep(120);
    await capturePng(cdp, '07-mobile-chat-390x844');
    const mobileAudit = await evalJs<{
      allGe44: boolean;
      noOverflowX: boolean;
      vkHiddenAndInert: boolean;
    }>(cdp, `(async () => {
      const bb = document.querySelector('[data-widget="workbench.bottombar"]');
      const btns = [...bb.querySelectorAll('button[data-slot-id]')];
      const allGe44 = btns.length >= 4 && btns.every((b) => {
        const r = b.getBoundingClientRect();
        return r.width >= 44 && r.height >= 44;
      });
      const noOverflowX = document.documentElement.scrollWidth <= 391;
      document.documentElement.style.setProperty('--imp-inset-kb', '280px');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const actionRow = bb.querySelector('[data-part="actions"], .imp-wb-bb-actions') || btns[0].parentElement;
      const vkHiddenAndInert = Boolean(
        actionRow && (actionRow.hidden || actionRow.inert || getComputedStyle(actionRow).display === 'none' || btns[0].getBoundingClientRect().height === 0),
      );
      document.documentElement.style.removeProperty('--imp-inset-kb');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { allGe44, noOverflowX, vkHiddenAndInert };
    })()`);
    assert.equal(mobileAudit.allGe44, true, 'mobile <= 768px bottom-bar targets all >= 44x44 px');
    assert.equal(mobileAudit.noOverflowX, true, 'mobile 390px has zero horizontal overflow');
    assert.equal(mobileAudit.vkHiddenAndInert, true, 'mobile virtual keyboard hides/inerts action row');

    await setViewport(cdp, 1440, 900, false);
    assertZeroRuntimeErrors('Oracle #1');
  });

  it('Oracle #2: Chat split resize, drag-collapse + 8px edge-peek, /swap, /float, /undo, /layout reset & reload persistence', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();
    await setViewport(cdp, 1440, 900, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/?thread=${seeded.rootThreadId}`);
    await waitFor(
      cdp,
      `document.querySelector('[data-widget="swarm.thread"]') && document.querySelector('#pane-thread').getBoundingClientRect().width > 250`,
      8_000,
      'desktop split thread open',
    );
    await waitFor(
      cdp,
      `document.querySelector('[data-widget="swarm.feed"] imp-frame')?.dataset?.state === 'ready'`,
      5_000,
      'scorecard frame ready in split view',
    );
    await capturePng(cdp, '03-chat-thread-split-1440');

    // 2a. Drag split handle to resize, verify persistence across F5 reload, and reverse with `/undo`.
    const resized = await evalJs<{ before: number; after: number }>(cdp, `(async () => {
      const split = document.querySelector('[data-widget="workbench.shell"] imp-split');
      const before = Math.round(document.querySelector('#pane-feed').getBoundingClientRect().width);
      split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { sizes: [0.5, 0.5], collapsed: [], mode: 'split' } }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const after = Math.round(document.querySelector('#pane-feed').getBoundingClientRect().width);
      return { before, after };
    })()`);
    assert.ok(resized.before - resized.after >= 120, `split resize changed feed width (${resized.before} -> ${resized.after})`);

    // Reload F5 -> resized 50/50 split persists!
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/?thread=${seeded.rootThreadId}`);
    await waitFor(cdp, `document.querySelector('#pane-thread').getBoundingClientRect().width > 500`, 6_000, 'resized split persisted across reload');

    // Collapse to 8px edge-peek, then click `[data-part="peek-edge"]` to restore!
    const peekCheck = await evalJs<{ peekWidth: number; restoredWidth: number }>(cdp, `(async () => {
      const split = document.querySelector('[data-widget="workbench.shell"] imp-split');
      split.collapsed = [1];
      split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { sizes: [0.5, 0.5], collapsed: [1], mode: 'split' } }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const peek = document.querySelector('.imp-wb-peek-edge, [data-part="peek-edge"]:not([hidden])');
      const peekWidth = peek && !peek.hidden ? Math.round(peek.getBoundingClientRect().width) : 0;
      if (peek) peek.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const restoredWidth = Math.round(document.querySelector('#pane-thread').getBoundingClientRect().width);
      return { peekWidth, restoredWidth };
    })()`);
    assert.equal(peekCheck.peekWidth, 8, 'collapsed thread exposes 8px restore peek-edge');
    assert.ok(peekCheck.restoredWidth > 500, 'clicking 8px peek-edge restores thread pane');

    // `/swap`, `/undo`, `/float`, `/layout reset` via omnibox slash commands!
    const layoutOps = await evalJs<{
      swappedOk: boolean;
      undoSwapOk: boolean;
      floatOk: boolean;
      resetOk: boolean;
    }>(cdp, `(async () => {
      const runSlash = async (cmd) => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const input = om.querySelector('[data-part="input"], textarea, input');
        input.focus();
        input.value = cmd;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        if (om.popupOpen) input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 60));
      };
      await runSlash('/swap');
      const swappedOk = document.querySelector('#pane-thread').getBoundingClientRect().left < document.querySelector('#pane-feed').getBoundingClientRect().left;
      await runSlash('/undo');
      const undoSwapOk = document.querySelector('#pane-feed').getBoundingClientRect().left < document.querySelector('#pane-thread').getBoundingClientRect().left;
      await runSlash('/float');
      const floatOk = (() => {
        const tp = document.querySelector('#pane-thread');
        if (!tp || tp.dataset.wbFloating !== 'true' || tp.inert) return false;
        const cs = getComputedStyle(tp);
        const r = tp.getBoundingClientRect();
        return cs.visibility === 'visible' && cs.position === 'absolute' && r.width >= 300 && r.height >= 200;
      })();
      await runSlash('/layout reset');
      const split = document.querySelector('[data-widget="workbench.shell"] imp-split');
      const resetOk = split.getAttribute('sizes') === '0.64 0.36' && document.querySelector('#pane-thread').dataset.wbFloating === 'false' && !localStorage.getItem('imp.wb.layout.v1');
      return { swappedOk, undoSwapOk, floatOk, resetOk };
    })()`);
    assert.equal(layoutOps.swappedOk, true, '/swap places thread left of feed');
    assert.equal(layoutOps.undoSwapOk, true, '/undo reverses /swap cleanly');
    assert.equal(layoutOps.floatOk, true, '/float floats thread overlay');
    assert.equal(layoutOps.resetOk, true, '/layout reset restores 0.64/0.36 and clears persisted layout override');
    assertZeroRuntimeErrors('Oracle #2');
  });

  it('Oracle #3: Omnibox real Omni-Chat + thread:<id> sends, @mention & /model+/quota providers on Chat, cross-view+F5 draft persistence, strict 2-shortcut keymap + override, and offline 0-dup queue drain', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();
    await setViewport(cdp, 1440, 900, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
    await waitFor(cdp, `document.querySelector('[data-widget="swarm.feed"]')`, 6_000, 'feed mounted');

    // 3a. Verify strict 2-shortcut built-in keymap + `@mention` (`swarm.omnibox.mentions`) + `/model` & `/quota` (`models.omnibox.models`) right from Chat!
    const providerAudit = await evalJs<{
      builtinBindings: string[];
      mentionItems: string[];
      modelItems: string[];
      quotaItems: string[];
    }>(cdp, `(async () => {
      const snap = window.__impWorkbench.inspect();
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const input = om.querySelector('[data-part="input"], textarea, input');
      const queryPopup = async (val) => {
        const deadline = Date.now() + 2500;
        while (Date.now() < deadline) {
          input.focus();
          input.value = val;
          input.setSelectionRange(val.length, val.length);
          input.dispatchEvent(new Event('input', { bubbles: true }));
          await new Promise((r) => setTimeout(r, 120));
          const items = [...om.querySelectorAll('[role="option"]')].map((o) => (o.textContent || '').trim());
          if (items.length > 0) return items;
        }
        return [];
      };
      const mentionItems = await queryPopup('@bui');
      const modelItems = await queryPopup('/model claude');
      const quotaItems = await queryPopup('/quota');
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      return { builtinBindings: snap.builtinBindings, mentionItems, modelItems, quotaItems };
    })()`);
    assert.equal(providerAudit.builtinBindings.length, 2, `strict 2-shortcut built-in keymap: ${JSON.stringify(providerAudit.builtinBindings)}`);
    assert.ok(providerAudit.mentionItems.some((t) => /builder/i.test(t)), `swarm.omnibox.mentions must suggest @builder: ${JSON.stringify(providerAudit.mentionItems)}`);
    assert.ok(providerAudit.modelItems.some((t) => /claude-opus-4-6|Opus 4\.6/i.test(t)), `models.omnibox.models must suggest claude-opus-4-6 on Chat with only quota_pill mounted: ${JSON.stringify(providerAudit.modelItems)}`);
    assert.ok(providerAudit.quotaItems.length > 0, `models.omnibox.models must answer /quota on Chat: ${JSON.stringify(providerAudit.quotaItems)}`);

    // 3b. Real Omni-Chat send with `@builder` and `aux://kn-0042` -> commits real message node + `mentions` & `about` edges and renders in `swarm.feed` + second tab!
    const extraTab = await chrome.openExtraTab(`${srv.baseUrl}/`);
    try {
      await waitFor(extraTab.cdp, `document.querySelector('[data-widget="swarm.feed"]')`, 8_000, 'tab 2 feed ready');
      const omniText = `Shipping W-INT verification check @builder referencing aux://${seeded.docId}`;
      await evalJs(cdp, `(async () => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const input = om.querySelector('[data-part="input"], textarea, input');
        input.focus();
        input.value = ${JSON.stringify(omniText)};
        input.dispatchEvent(new Event('input', { bubbles: true }));
        if (om.popupOpen) input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitFor(cdp, `document.querySelector('[data-widget="swarm.feed"]').textContent.includes('Shipping W-INT verification check')`, 8_000, 'sent Omni message appears in feed');
      await waitFor(extraTab.cdp, `document.querySelector('[data-widget="swarm.feed"]').textContent.includes('Shipping W-INT verification check')`, 8_000, 'sent Omni message reflects live in tab 2 via SSE');

      // Verify committed node + `mentions` edge in the real Store via `/api/read` (tabs sync optimistic
      // outbox entries instantly over BroadcastChannel, so poll briefly for the async POST /api/commit).
      let mentionEdges: { src: string; dst: string; kind: string }[] = [];
      for (let i = 0; i < 40; i++) {
        const storeCheck = await (await fetch(`${srv.baseUrl}/api/read`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ Edges: { src: null, dst: 'agent:builder', kind: 'mentions' } }),
        })).json() as { Edges: { src: string; dst: string; kind: string }[] };
        mentionEdges = storeCheck.Edges ?? [];
        if (mentionEdges.length >= 2) break;
        await new Promise((r) => setTimeout(r, 50));
      }
      assert.ok(mentionEdges.length >= 2, 'real Store must record mentions edge to agent:builder');

      // 3c. Open reply thread -> omnibox retargets to `Thread #<short> ×` -> send thread reply -> commits real `reply_to` edge & survives F5 reload!
      await evalJs(cdp, `window.__impWorkbench.openThread(${JSON.stringify(seeded.rootThreadId)}, { focusOmnibox: true })`);
      await waitFor(cdp, `document.querySelector('[data-widget="swarm.thread"]') && window.__impWorkbench.inspect().target.kind === 'thread'`, 6_000, 'thread opened & omnibox targeted to thread');
      await evalJs(cdp, `(() => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const input = om.querySelector('[data-part="input"], textarea, input');
        input.focus();
        input.value = 'Thread reply confirmed end-to-end over Store graph!';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitFor(cdp, `document.querySelector('[data-widget="swarm.thread"]').textContent.includes('Thread reply confirmed end-to-end')`, 8_000, 'thread reply rendered in swarm.thread');
      await waitFor(extraTab.cdp, `document.querySelector('[data-widget="swarm.feed"]').textContent.includes('3')`, 8_000, 'tab 2 reply count incremented to 3 live');

      // Close thread via Escape -> collapses back to 0 px!
      await evalJs(cdp, `(() => {
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      })()`);
      await waitFor(cdp, `!window.__impWorkbench.params.peek().thread && document.querySelector('#pane-thread').getBoundingClientRect().width === 0`, 4_000, 'Escape closed thread to 0 px');
    } finally {
      await extraTab.close();
    }

    // 3d. Draft preservation across `Chat -> Quota -> Agents -> Settings -> Chat -> F5 reload`!
    const draftSentinel = 'Unsent draft preserved across all 4 views + F5';
    await evalJs(cdp, `(async () => {
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const input = om.querySelector('[data-part="input"], textarea, input');
      input.focus();
      input.value = ${JSON.stringify(draftSentinel)};
      input.dispatchEvent(new Event('input', { bubbles: true }));
      window.__impWorkbench.navigateView('quota');
      await new Promise((r) => setTimeout(r, 50));
      window.__impWorkbench.navigateView('agents');
      await new Promise((r) => setTimeout(r, 50));
      window.__impWorkbench.navigateView('settings');
      await new Promise((r) => setTimeout(r, 50));
      window.__impWorkbench.navigateView('chat');
      await new Promise((r) => setTimeout(r, 50));
    })()`);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
    const draftAfterReload = await evalJs<string>(cdp, `document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox').querySelector('[data-part="input"], textarea, input').value`);
    assert.equal(draftAfterReload, draftSentinel, 'draft survives Chat -> Quota -> Agents -> Settings -> F5');
    // Clear draft cleanly.
    await evalJs(cdp, `(() => {
      const input = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox').querySelector('[data-part="input"], textarea, input');
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);

    // 3e. Offline queue of 2 ordered sends -> inline optimistic display -> reconnect -> exact order & 0 duplicates!
    await cdp.send('Network.emulateNetworkConditions', {
      offline: true,
      latency: 0,
      downloadThroughput: 0,
      uploadThroughput: 0,
    });
    await evalJs(cdp, `(async () => {
      window.dispatchEvent(new Event('offline'));
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const input = om.querySelector('[data-part="input"], textarea, input');
      for (const msg of ['Offline queued alpha #1', 'Offline queued beta #2']) {
        input.focus();
        input.value = msg;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 40));
      }
    })()`);
    await waitFor(
      cdp,
      `document.querySelector('[data-widget="swarm.feed"]').textContent.includes('Offline queued alpha #1') && document.querySelector('[data-widget="swarm.feed"]').textContent.includes('Offline queued beta #2')`,
      5_000,
      'offline optimistic queued messages visible inline',
    );
    await cdp.send('Network.emulateNetworkConditions', {
      offline: false,
      latency: 0,
      downloadThroughput: -1,
      uploadThroughput: -1,
    });
    await evalJs(cdp, `window.dispatchEvent(new Event('online'))`);
    await waitFor(cdp, `window.__impWorkbench.inspect().pendingOutbox === 0`, 10_000, 'offline outbox drained to 0 on reconnect');
    await sleep(150);
    const offlineOrder = await evalJs<{ alphaCount: number; betaCount: number; ordered: boolean }>(cdp, `(() => {
      const text = document.querySelector('[data-widget="swarm.feed"]').textContent || '';
      const alphaCount = text.split('Offline queued alpha #1').length - 1;
      const betaCount = text.split('Offline queued beta #2').length - 1;
      const ordered = text.indexOf('Offline queued alpha #1') < text.indexOf('Offline queued beta #2');
      return { alphaCount, betaCount, ordered };
    })()`);
    assert.deepEqual(offlineOrder, { alphaCount: 1, betaCount: 1, ordered: true }, 'offline messages committed in exact order with 0 duplicates');
    // Reset transient network errors triggered strictly by deliberate offline emulation.
    assert.deepEqual(chrome.pageErrors, [], 'Oracle #3: 0 page errors');
    assert.deepEqual(chrome.cspViolations, [], 'Oracle #3: 0 CSP violations');
    assert.deepEqual(chrome.badHttp, [], 'Oracle #3: 0 HTTP >= 400');
    chrome.resetErrors();
  });

  it('Oracle #5 + #6 + continuous round-trip journey: Quota full regime matrix + Set as Default (sparse config.toml + Undo) + cross-links + Agents + /api/frame CSP/3-theme/key-bubble + aux:// dialog + responsive thread + disabled plugins', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();
    await setViewport(cdp, 1440, 900, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
    await waitFor(
      cdp,
      `Boolean(document.querySelector('[data-widget="swarm.feed"] [data-aux-id="kn-0042"]')) || /Workbench Minimal Architecture/.test(document.querySelector('[data-widget="swarm.feed"]')?.textContent || '')`,
      6_000,
      'feed + knowledge query hydrated',
    );

    // 6a. `swarm.feed`: 0 channel selectors, resolved `aux://kn-0042` opens `<imp-dialog>` reader, unresolved `aux://kn-pending` stays plain,
    //     and `<html-widget>` mounts in sandboxed `/api/frame/{cap}` (strict CSP, 1-paint 3-theme sync, Escape/chord bubble).
    const feedAudit = await evalJs<{
      channelUiCount: number;
      auxChipFound: boolean;
      unresolvedChipCount: number;
      dialogOpenedWithDoc: boolean;
      frameCount: number;
    }>(cdp, `(async () => {
      const feed = document.querySelector('[data-widget="swarm.feed"]');
      const channelUiCount = feed.querySelectorAll('[data-channel], .channel-list, .channel-switcher').length;
      const chips = [...feed.querySelectorAll('[data-aux-id], [data-part="aux-chip"], button.imp-swarm-aux-chip')];
      const auxChip = chips.find((c) => (c.dataset.auxId || c.textContent || '').includes('Workbench Minimal Architecture') || c.dataset.auxId === 'kn-0042');
      const unresolvedChipCount = chips.filter((c) => (c.dataset.auxId || c.textContent || '').includes('kn-pending')).length;
      let dialogOpenedWithDoc = false;
      if (auxChip) {
        auxChip.click();
        await new Promise((r) => setTimeout(r, 120));
        const dlg = document.querySelector('imp-dialog[open], dialog[open], [data-part="aux-dialog"]');
        dialogOpenedWithDoc = Boolean(dlg && (dlg.textContent || '').includes('Four flat surfaces') || (dlg?.textContent || '').includes('chronological Omni-Chat stream'));
        const closeBtn = dlg?.querySelector('button[aria-label*="Close" i], [data-part="close"]');
        if (closeBtn) closeBtn.click();
        else document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 60));
      }
      const frameCount = feed.querySelectorAll('imp-frame iframe').length;
      return { channelUiCount, auxChipFound: Boolean(auxChip), unresolvedChipCount, dialogOpenedWithDoc, frameCount };
    })()`);
    assert.equal(feedAudit.channelUiCount, 0, 'Omni-Chat feed has 0 channel lists/switchers');
    assert.equal(feedAudit.auxChipFound, true, 'resolved aux://kn-0042 renders as interactive chip');
    assert.equal(feedAudit.unresolvedChipCount, 0, 'unresolved aux://kn-pending renders as plain text, never a dead chip');
    assert.equal(feedAudit.dialogOpenedWithDoc, true, 'clicking resolved aux:// chip opens <imp-dialog> markdown reader');
    assert.ok(feedAudit.frameCount >= 1, '<html-widget> mounted inside real sandboxed <imp-frame> iframe');

    // Verify `/api/frame` strict `sandbox="allow-scripts"` (no `allow-same-origin`) and real `/api/frame/` capability URL.
    const frameSecurity = await evalJs<{ srcOk: boolean; sandboxOk: boolean }>(cdp, `(async () => {
      for (let i = 0; i < 50; i++) {
        const iframe = document.querySelector('[data-widget="swarm.feed"] imp-frame iframe');
        const src = iframe?.getAttribute('src') || '';
        if (src.includes('/api/frame/')) {
          const sb = (iframe.getAttribute('sandbox') || '').trim();
          return { srcOk: true, sandboxOk: sb.includes('allow-scripts') && !sb.includes('allow-same-origin') };
        }
        await new Promise((r) => setTimeout(r, 40));
      }
      return { srcOk: false, sandboxOk: false };
    })()`);
    assert.deepEqual(frameSecurity, { srcOk: true, sandboxOk: true }, '<imp-frame> mints real /api/frame/{cap} with opaque sandbox="allow-scripts"');

    // 6b. Navigate to Agents (`swarm.agents`) -> verify all 4 actors, status filter, detail drawer, and cross-links to Quota & Chat thread + `←` Back!
    await evalJs(cdp, `window.__impWorkbench.navigateView('agents')`);
    await waitFor(
      cdp,
      `document.querySelector('[data-widget="swarm.agents"]') && document.querySelector('[data-widget="swarm.agents"]').textContent.includes('builder')`,
      8_000,
      'swarm.agents hydrated',
    );
    await capturePng(cdp, '05-agents-default-light-1440');

    // Verify clicking Mention on an agent row inserts `@<id> ` strictly once (never duplicated!).
    const singleMention = await evalJs<string>(cdp, `(() => {
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const input = om.querySelector('[data-part="input"], textarea, input');
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      const mentionBtn = document.querySelector('[data-widget="swarm.agents"] button[aria-label*="Mention @builder" i], [data-widget="swarm.agents"] imp-button[aria-label*="Mention @builder" i]');
      if (!mentionBtn) return 'MISSING_BTN';
      mentionBtn.click();
      const val = input.value;
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      return val;
    })()`);
    assert.equal(singleMention, '@builder ', 'Mention button must insert @builder exactly once');

    // Filter Agents to `working`, then click `builder`'s model (`gemini-2.5-pro`) -> pivots to `?view=quota&q=gemini-2.5-pro`, and `←` Back restores `view=agents` + exact filter!
    await evalJs(cdp, `(async () => {
      await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', status: 'working', replace: true });
      await new Promise((r) => setTimeout(r, 80));
      const root = document.querySelector('[data-widget="swarm.agents"]');
      const modelLink = [...root.querySelectorAll('button, a')].find((el) => /gemini-2\.5-pro/i.test(el.textContent || ''));
      if (modelLink) modelLink.click();
    })()`);
    await waitFor(
      cdp,
      `window.__impWorkbench.params.peek().view === 'quota' && /gemini-2\\.5-pro/i.test(window.__impWorkbench.params.peek().q)`,
      6_000,
      'Agents model click -> Quota filtered to gemini-2.5-pro',
    );
    await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="back"]').click()`);
    await waitFor(
      cdp,
      `window.__impWorkbench.params.peek().view === 'agents' && window.__impWorkbench.params.peek().status === 'working'`,
      6_000,
      '← Back restored Agents with exact status=working filter intact',
    );

    // 5. Navigate to Quota (`models.quota`) -> verify full regime matrix bridged from sibling `telemetry.db`,
    //    `<imp-plot>`, detail `<imp-drawer>`, `Set as Default` updating real `config.toml` sparsely + Undo,
    //    and `?view=agents&q=model:<id>` cross-link + `←` Back!
    await evalJs(cdp, `window.__impWorkbench.navigateView('quota', { q: '' })`);
    await waitFor(
      cdp,
      `document.querySelector('imp-models-quota-view') && /Anthropic Opus Tier 4/.test(document.querySelector('imp-models-quota-view').textContent || '')`,
      8_000,
      'models.quota hydrated with models + sibling telemetry.db quota_buckets',
    );
    await capturePng(cdp, '04-quota-default-light-1440');

    const quotaAudit = await evalJs<{
      text: string;
      hasOpus74: boolean;
      hasSonnet7Guarded: boolean;
      hasSharedGemini: boolean;
      hasUnmeteredLocal: boolean;
      o3NeverZeroPct: boolean;
      hasStaleIndicator: boolean;
      hasPlot: boolean;
    }>(cdp, `(async () => {
      const root = document.querySelector('imp-models-quota-view');
      const text = root.textContent || '';
      const hasOpus74 = /Anthropic Opus Tier 4/.test(text) && /74%/.test(text);
      const hasSonnet7Guarded = /Anthropic Sonnet Guarded/.test(text) && /7(?:\.0)?%/.test(text);
      const hasSharedGemini = /Gemini Shared Pool/.test(text) && /62%/.test(text);
      const hasUnmeteredLocal = /Local Workstation/.test(text) && /Unmetered|No limit|∞/i.test(text);
      // Locate OpenAI unreported bucket row and verify null remaining_fraction NEVER renders as "0%"!
      const rows = [...root.querySelectorAll('[data-bucket-key], [data-model-id], tr, [role="row"], article, li')];
      const o3Row = rows.find((r) => /openai-o3/.test(r.dataset?.bucketKey || r.dataset?.modelId || '') || /OpenAI Unreported Headers|OpenAI o3/.test(r.textContent || ''));
      const o3Text = o3Row ? (o3Row.textContent || '') : '';
      const o3NeverZeroPct = Boolean(o3Row) && !/\b0(?:\.0)?%/.test(o3Text) && /\u2014|Unknown/i.test(o3Text);
      // Check Buckets tab for stale + <imp-plot>
      await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'quota', tab: 'buckets', replace: true });
      await new Promise((r) => setTimeout(r, 120));
      const bucketsText = root.textContent || '';
      const hasStaleIndicator = /stale/i.test(bucketsText);
      const hasPlot = Boolean(root.querySelector('imp-plot, svg'));
      await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'quota', tab: 'models', replace: true });
      await new Promise((r) => setTimeout(r, 80));
      return { text: text.slice(0, 400), hasOpus74, hasSonnet7Guarded, hasSharedGemini, hasUnmeteredLocal, o3NeverZeroPct, hasStaleIndicator, hasPlot };
    })()`);
    assert.equal(quotaAudit.hasOpus74, true, `metered Opus 74% rendered (${quotaAudit.text})`);
    assert.equal(quotaAudit.hasSonnet7Guarded, true, 'metered tight/guarded Sonnet 7% rendered');
    assert.equal(quotaAudit.hasSharedGemini, true, 'shared-pool Gemini 62% rendered');
    assert.equal(quotaAudit.hasUnmeteredLocal, true, 'unmetered Local model rendered');
    assert.equal(quotaAudit.o3NeverZeroPct, true, 'null remaining_fraction renders — (never 0%)');
    assert.equal(quotaAudit.hasStaleIndicator, true, 'stale >15m bucket renders Stale indicator');
    assert.equal(quotaAudit.hasPlot, true, 'Quota renders visual burn/history plot');

    // Verify untainted callers without `plugin.action:models` are denied `models.set_default`, `workbench.model.set`, and `models.refresh`!
    const beforeToml = readFileSync(srv.configPath, 'utf8');
    const capGate = await evalJs<{ setDefault: string; wbModelSet: string; refresh: string }>(cdp, `(async () => {
      const lowPriv = {
        source: 'widget',
        manifest: { schemaVersion: 1, kind: 'test.low_priv', title: 'Low', mode: 'module', capabilities: ['ui.read'] },
        tainted: false,
      };
      const r1 = await window.__impWorkbench.dispatcher.dispatch('models.set_default', { model: 'claude-opus-4-6' }, lowPriv);
      const r2 = await window.__impWorkbench.dispatcher.dispatch('workbench.model.set', { model: 'claude-opus-4-6' }, lowPriv);
      const r3 = await window.__impWorkbench.dispatcher.dispatch('models.refresh', {}, lowPriv);
      return { setDefault: r1.ok ? 'OK' : r1.code, wbModelSet: r2.ok ? 'OK' : r2.code, refresh: r3.ok ? 'OK' : r3.code };
    })()`);
    assert.deepEqual(
      capGate,
      { setDefault: 'E_CAP_DENIED', wbModelSet: 'E_CAP_DENIED', refresh: 'E_CAP_DENIED' },
      'model mutation/refresh commands must require plugin.action:models capability',
    );
    assert.equal(readFileSync(srv.configPath, 'utf8'), beforeToml, 'denied low-privilege dispatch must not touch config.toml');

    // Open real bucket drawer -> click real `Set as Default` button (no fallback dispatch!) -> sparse `config.toml` -> `/undo` byte-identical!
    const clickedSetDefaultBtn = await evalJs<boolean>(cdp, `(async () => {
      const root = document.querySelector('imp-models-quota-view');
      const inspectBtns = [...(root?.querySelectorAll('[data-part="inspect-btn"]') ?? [])];
      const opusInspect = inspectBtns.find((b) => /Anthropic Opus Tier 4/i.test(b.closest('tr, [role="row"]')?.textContent || ''));
      opusInspect?.click();
      await new Promise((r) => setTimeout(r, 120));
      const setBtn = document.querySelector('imp-models-quota-drawer [data-part="set-default"], imp-models-quota-view [data-part="row-set-default"]');
      if (!setBtn) return false;
      setBtn.click();
      return true;
    })()`);
    assert.equal(clickedSetDefaultBtn, true, 'Quota detail drawer must expose real [data-part="set-default"] button');
    await waitFor(
      cdp,
      `(() => {
        const s = window.__impWorkbench.settingsSnapshot.peek();
        const f = s?.sections?.flatMap((sec) => sec.fields)?.find((x) => x.path === 'models.default');
        return Boolean(f && typeof f.effectiveValue === 'string' && f.effectiveValue.length > 0 && f.modified);
      })()`,
      6_000,
      'Set as Default persisted models.default in config.toml',
    );
    const patchedToml = readFileSync(srv.configPath, 'utf8');
    assert.ok(patchedToml.includes('# Preserved header comment'), 'sparse PATCH preserved top comment');
    assert.ok(patchedToml.includes(`api_key = "${SECRET_SENTINEL}" # inline comment`), 'sparse PATCH preserved secret & inline comment');
    assert.ok(patchedToml.includes('default = '), 'sparse PATCH wrote models.default');

    // Undo restores exact prior byte-for-byte `config.toml`!
    await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('ui.undo', {})`);
    await sleep(200);
    assert.equal(readFileSync(srv.configPath, 'utf8'), beforeToml, 'Undo restored config.toml byte-for-byte');

    // Open Quota detail drawer for screenshot + `?view=agents&q=model:<id>` cross-link + `←` Back verification.
    await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'quota', pool: 'anthropic:api:sonnet-tier4', focus: 'anthropic:api:sonnet-tier4', replace: true })`);
    await sleep(200);
    await capturePng(cdp, '04b-quota-drawer-default-light-1440');
    const clickedAgentCrossLink = await evalJs<boolean>(cdp, `(() => {
      const link = document.querySelector('imp-models-quota-drawer [data-part="agents-link"], imp-models-quota-view [data-part="agents-link"]');
      if (!link) return false;
      link.click();
      return true;
    })()`);
    assert.equal(clickedAgentCrossLink, true, 'Quota drawer must expose real [data-part="agents-link"] cross-link button');
    await waitFor(
      cdp,
      `window.__impWorkbench.params.peek().view === 'agents' && window.__impWorkbench.params.peek().q === 'model:claude-sonnet-4-6'`,
      5_000,
      'Quota drawer -> ?view=agents&q=model:claude-sonnet-4-6 cross-link',
    );
    await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="back"]').click()`);
    await waitFor(cdp, `window.__impWorkbench.params.peek().view === 'quota'`, 5_000, '← Back returns to Quota');

    // 6c. Compact 1024x768 drawer thread (visible, non-inert, absolute overlay >= 300px) + mobile 390x844 thread push & left-edge swipe-back!
    await setViewport(cdp, 1024, 768, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/?thread=${seeded.rootThreadId}`);
    await waitFor(
      cdp,
      `(() => {
        const tp = document.querySelector('#pane-thread');
        if (!tp || tp.dataset.wbPeeking !== 'true' || tp.inert) return false;
        const cs = getComputedStyle(tp);
        const r = tp.getBoundingClientRect();
        return cs.visibility === 'visible' && cs.position === 'absolute' && r.width >= 300 && r.height >= 400;
      })()`,
      5_000,
      'compact 1024px thread overlays as visible interactive non-inert drawer',
    );

    await setViewport(cdp, 390, 844, true);
    await sleep(120);
    const mobileVisible = await evalJs<boolean>(cdp, `(() => {
      const pane = document.querySelector('#pane-thread');
      if (!pane) return false;
      const r = pane.getBoundingClientRect();
      return getComputedStyle(pane).visibility === 'visible' && r.width >= 320 && r.height >= 400;
    })()`);
    assert.equal(mobileVisible, true, 'mobile 390x844 thread pane must be visibly painted full-width');
    await capturePng(cdp, '08-mobile-thread-390x844');
    const swipedBack = await evalJs<boolean>(cdp, `(async () => {
      const tp = document.querySelector('#pane-thread');
      const r = tp.getBoundingClientRect();
      tp.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 1, clientX: r.left + 8, clientY: r.top + 200 }));
      tp.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 1, clientX: r.left + 120, clientY: r.top + 204 }));
      await new Promise((res) => setTimeout(res, 80));
      return window.__impWorkbench.params.peek().thread === '';
    })()`);
    assert.equal(swipedBack, true, 'mobile left-edge swipe closes thread cleanly back to Chat');

    // 6d. Independent `[plugins.models]` and `[plugins.swarm]` disable (including Chat "Swarm disabled" state card!).
    await setViewport(cdp, 1440, 900, false);
    const noSwarmSrv = await startImpUiServer('[plugins.swarm]\nenabled = false\n');
    try {
      await navigateAndWaitReady(cdp, `${noSwarmSrv.baseUrl}/`, { expectPlugins: false });
      await waitFor(cdp, `document.querySelector('[data-widget="models.quota_pill"]')`, 6_000, 'models.quota_pill still mounts when only swarm is disabled');
      const noSwarm = await evalJs<{ noPet: boolean; chatCard: boolean; agentsCard: boolean }>(cdp, `(async () => {
        const noPet = !document.querySelector('[data-widget="swarm.agents_pet"]');
        const chatCard = /swarm disabled/i.test(document.querySelector('#pane-feed imp-state-card')?.textContent || '');
        window.__impWorkbench.navigateView('agents');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const agentsCard = /swarm disabled/i.test(document.querySelector('[data-wb-view="agents"] imp-state-card')?.textContent || '');
        return { noPet, chatCard, agentsCard };
      })()`);
      assert.deepEqual(noSwarm, { noPet: true, chatCard: true, agentsCard: true }, 'disabling swarm omits pet and renders "Swarm disabled" in both Chat and Agents');
    } finally {
      await noSwarmSrv.stop();
    }

    const noModelsSrv = await startImpUiServer('[plugins.models]\nenabled = false\n[plugins.gemini]\nenabled = false\n[plugins.quota_guard]\nenabled = false\n');
    try {
      await navigateAndWaitReady(cdp, `${noModelsSrv.baseUrl}/?view=quota`, { expectPlugins: false });
      await waitFor(cdp, `document.querySelector('[data-widget="swarm.agents_pet"]')`, 6_000, 'swarm.agents_pet still mounts when only models is disabled');
      const noModels = await evalJs<{ noPill: boolean; quotaCard: boolean }>(cdp, `(() => ({
        noPill: !document.querySelector('[data-widget="models.quota_pill"]'),
        quotaCard: /models disabled/i.test(document.querySelector('[data-wb-view="quota"] imp-state-card')?.textContent || ''),
      }))()`);
      assert.deepEqual(noModels, { noPill: true, quotaCard: true }, 'disabling models omits quota_pill and renders "Models disabled" in Quota');
    } finally {
      await noModelsSrv.stop();
    }

    const noFeedbackSrv = await startImpUiServer('[plugins.feedback]\nenabled = false\n');
    try {
      await navigateAndWaitReady(cdp, `${noFeedbackSrv.baseUrl}/`, { expectPlugins: false });
      await waitFor(
        cdp,
        `Boolean(document.querySelector('[data-widget="models.quota_pill"]')) && Boolean(document.querySelector('[data-widget="swarm.agents_pet"]'))`,
        6_000,
        'models & swarm chrome stay active when only feedback is disabled',
      );
      const noFeedback = await evalJs<{ feedbackDisabled: boolean; feedbackLabel: string; chordNoOp: boolean }>(cdp, `(async () => {
        const fbBtn = document.querySelector('[data-widget="workbench.nav"] button[data-action="feedback"], [data-widget="workbench.nav"] button[aria-label*="feedback" i]');
        const feedbackDisabled = !fbBtn || Boolean(fbBtn.disabled) || Boolean(fbBtn.hidden);
        const feedbackLabel = fbBtn?.getAttribute('aria-label') || '';
        document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'F', code: 'KeyF', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 80));
        const chordNoOp = !document.querySelector('imp-dialog[open], dialog[open]');
        return { feedbackDisabled, feedbackLabel, chordNoOp };
      })()`);
      assert.deepEqual(
        noFeedback,
        { feedbackDisabled: true, feedbackLabel: 'Send feedback (disabled)', chordNoOp: true },
        'disabling feedback disables feedback button and keeps Mod+Shift+f inert without breaking models/swarm',
      );
    } finally {
      await noFeedbackSrv.stop();
    }

    assertZeroRuntimeErrors('Oracle #5 + #6');
  });

  it('Oracle #4 + #7: Settings 1-frame live 3-theme (light/dark)/contrast/density + byte-identical Reset + secret mask + cross-tab SSE + Feedback silent capture & lazy annotator + recent_errors === [] + CLS < 0.001', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();
    await setViewport(cdp, 1440, 900, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=settings`);
    await waitFor(cdp, `document.querySelector('[data-setting-path="ui.theme"]')`, 8_000, 'settings mounted');
    await capturePng(cdp, '06-settings-default-light-1440');

    // 7a. Secret sentinel NEVER present anywhere in DOM or `/api/settings`!
    const secretLeaked = await evalJs<boolean>(
      cdp,
      `(document.documentElement.innerHTML || '').includes(${JSON.stringify(SECRET_SENTINEL)}) || JSON.stringify(window.__impWorkbench.inspect()).includes(${JSON.stringify(SECRET_SENTINEL)})`,
    );
    assert.equal(secretLeaked, false, 'secret sentinel must never appear in DOM or inspect()');

    // 7b. Live 1-frame theme switches (`default` dark, `warm-paper` light, `terminal` dark) with unconditional
    //     post-SSE non-revert check and measured layout-shift `CLS < 0.001`!
    await evalJs(cdp, `(() => {
      window.__wintCls = 0;
      const obs = new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          if (!e.hadRecentInput && typeof e.value === 'number') window.__wintCls += e.value;
        }
      });
      try { obs.observe({ type: 'layout-shift', buffered: false }); } catch {}
      window.__wintClsObs = obs;
    })()`);
    const themeCombos = [
      { theme: 'default', scheme: 'dark', shot: '09-chat-default-dark-1440' },
      { theme: 'warm-paper', scheme: 'light', shot: '10-chat-warm-paper-light-1440' },
      { theme: 'terminal', scheme: 'dark', shot: '11-chat-terminal-dark-1440' },
    ] as const;
    for (const combo of themeCombos) {
      await evalJs(cdp, `(async () => {
        await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: ${JSON.stringify(combo.theme)} });
        await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: ${JSON.stringify(combo.scheme)} });
      })()`);
      const applied = await evalJs<{ theme: string; scheme: string }>(cdp, `({
        theme: document.documentElement.dataset.theme || '',
        scheme: document.documentElement.dataset.scheme || '',
      })`);
      assert.equal(applied.theme, combo.theme);
      assert.equal(applied.scheme, combo.scheme);
      await sleep(140);
      const settled = await evalJs<{ theme: string; scheme: string }>(cdp, `({
        theme: document.documentElement.dataset.theme || '',
        scheme: document.documentElement.dataset.scheme || '',
      })`);
      assert.equal(settled.theme, combo.theme, 'SSE echo must never revert active theme');
      assert.equal(settled.scheme, combo.scheme, 'SSE echo must never revert active color scheme');
    }
    const themeSwitchCls = await evalJs<number>(cdp, `(() => {
      try { window.__wintClsObs?.takeRecords?.(); window.__wintClsObs?.disconnect?.(); } catch {}
      return Number(window.__wintCls || 0);
    })()`);
    assert.ok(themeSwitchCls < 0.001, `expected live theme switch CLS < 0.001, got ${themeSwitchCls}`);
    if (SCREENSHOT_DIR) {
      await evalJs(cdp, `window.__impWorkbench.navigateView('chat')`);
      await waitFor(cdp, `document.querySelector('[data-widget="swarm.feed"]')`, 6_000, 'chat ready for theme shots');
      for (const combo of themeCombos) {
        await evalJs(cdp, `(async () => {
          await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: ${JSON.stringify(combo.theme)} });
          await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: ${JSON.stringify(combo.scheme)} });
        })()`);
        await sleep(120);
        await capturePng(cdp, combo.shot);
      }
    }

    // Wait for serialized `persistSettingIfAvailable` writes (`terminal` + `dark`) to finish committing to disk,
    // then unset `ui.theme` + `ui.color_scheme` -> byte-identical `INITIAL_CONFIG_TOML`!
    for (let i = 0; i < 40; i++) {
      const disk = readFileSync(srv.configPath, 'utf8');
      if (disk.includes('theme = "terminal"') && disk.includes('color_scheme = "dark"')) break;
      await sleep(50);
    }
    const snap = await (await fetch(`${srv.baseUrl}/api/settings`)).json() as { file: { baseHash: string } };
    const resetRes = await fetch(`${srv.baseUrl}/api/settings`, {
      method: 'PATCH',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        baseHash: snap.file.baseHash,
        ops: [
          { op: 'unset', path: 'ui.theme' },
          { op: 'unset', path: 'ui.color_scheme' },
        ],
      }),
    });
    assert.equal(resetRes.status, 200);
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML, 'unsetting theme/scheme restores byte-identical config.toml');

    // Return to default light Chat, verify lazy annotator NOT loaded before opening feedback, then open Feedback (`Mod+Shift+f`),
    // annotate canvas, submit real `POST /api/feedback`, and verify `recent_errors === []`!
    await evalJs(cdp, `(async () => {
      localStorage.removeItem('imp:theme');
      localStorage.removeItem('imp:user-prefs');
    })()`);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
    await waitFor(
      cdp,
      `document.querySelectorAll('[data-widget="swarm.feed"] .imp-feed-item').length >= 3`,
      6_000,
      'feed hydrated before silent feedback viewport capture',
    );
    const annotatorPreloaded = await evalJs<boolean>(
      cdp,
      `performance.getEntriesByType('resource').some((e) => e.name.includes('canvas_annotator'))`,
    );
    assert.equal(annotatorPreloaded, false, 'canvas_annotator must stay strictly lazy before feedback opens');

    await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.feedback.open', {})`);
    await waitFor(
      cdp,
      `document.querySelector('imp-canvas-annotator, [data-part="feedback-dialog"], dialog[open]')`,
      8_000,
      'feedback dialog + lazy annotator opened',
    );
    await sleep(160);
    await capturePng(cdp, '12-feedback-annotator-1440');

    const fbSubmitted = await evalJs<boolean>(cdp, `(async () => {
      const dlg = document.querySelector('[data-widget="workbench.feedback"], dialog[open], imp-dialog[open]');
      if (!dlg) return false;
      const summaryInput = dlg.querySelector('input[type="text"], input:not([type])');
      if (summaryInput) {
        summaryInput.focus();
        summaryInput.value = 'Integrated W-INT feedback check';
        summaryInput.dispatchEvent(new Event('input', { bubbles: true }));
      }
      const ta = dlg.querySelector('textarea');
      if (!ta) return false;
      ta.focus();
      ta.value = 'Integrated W-INT feedback check — crisp and responsive';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      const submit = [...dlg.querySelectorAll('button, imp-button')].find((b) => /send|submit/i.test(b.textContent || ''));
      if (!submit) return false;
      submit.click();
      return true;
    })()`);
    assert.equal(fbSubmitted, true, 'feedback form filled and submitted');

    // Verify stored feedback node has `recent_errors === []` and never contains `SECRET_SENTINEL`!
    let verifiedFb = false;
    for (let i = 0; i < 50; i++) {
      const fbRes = await fetch(`${srv.baseUrl}/api/read`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ Nodes: { tags: ['feedback'], any_tags: [], exclude_tags: [] } }),
      });
      if (fbRes.ok) {
        const fbJson = (await fbRes.json()) as { Nodes?: { body?: Record<string, unknown> }[] };
        const hit = (fbJson.Nodes ?? []).find((n) => JSON.stringify(n.body ?? {}).includes('Integrated W-INT feedback check'));
        if (hit) {
          const raw = JSON.stringify(hit.body ?? {});
          assert.ok(!raw.includes(SECRET_SENTINEL), 'feedback payload must never contain secret sentinel');
          const ctxObj = hit.body?.['context'] as Record<string, unknown> | undefined;
          const rawErrs = ctxObj?.['recent_errors'] ?? hit.body?.['recent_errors'];
          assert.ok(Array.isArray(rawErrs), `feedback payload must include explicit recent_errors array, got context=${JSON.stringify(Object.keys(ctxObj ?? {}))}`);
          assert.deepEqual(rawErrs, [], 'feedback recent_errors must be strictly empty []');
          verifiedFb = true;
          break;
        }
      }
      await sleep(60);
    }
    assert.equal(verifiedFb, true, 'POST /api/feedback persisted feedback node in Store');
    assertZeroRuntimeErrors('Oracle #4 + #7');
  });

  it('Oracle #8: zero-flicker warm reload (0ms & 80ms RTT, desktop & mobile & open-thread), SSE resync/reconnect DOM preservation, view-switch stability & true empty-store states', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    // Append enough chat messages to exercise scrollable bottom-pin preservation across warm reloads.
    const padOps: unknown[] = [];
    for (let i = 0; i < 18; i++) {
      padOps.push({
        PutNode: {
          id: `msg-reload-pad-${String(i).padStart(2, '0')}`,
          tags: ['message'],
          body: {
            author: i % 2 === 0 ? 'lead' : 'worker1',
            author_kind: 'agent',
            text: `Warm reload scroll stability message #${i}: verifying strict 0 -> N monotonicity without empty-state flash or top-to-bottom jump.`,
            seq: 200 + i,
            created_at: seeded.now + 10_000 + i * 1_000,
          },
        },
      });
    }
    await commitOps(srv.baseUrl, padOps);

    // Install pre-document MutationObserver + rAF + fetch monitor across reloads.
    const probeScript = `(() => {
      if (location.protocol !== 'http:' || location.pathname !== '/') return;
      const t0 = performance.now();
      // Rely purely on computed CSS + layout box (never el.hidden / closest('[hidden]')) so any author
      // display rule overriding UA [hidden] fails closed immediately.
      const isVis = (el) => {
        if (!el) return false;
        const cs = getComputedStyle(el);
        if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      };
      const mon = {
        docId: String(performance.timeOrigin) + ':' + Math.random().toString(36).slice(2),
        moSamples: 0,
        rafSamples: 0,
        maxVis: 0,
        maxThrVis: 0,
        moDrops: 0,
        rafDrops: 0,
        thrDrops: 0,
        emptyFrames: 0,
        emptyTitles: [],
        skelFrames: 0,
        thrEmptyFrames: 0,
        feedEmptyOverlayFrames: 0,
        clearFilterLeaks: 0,
        soloArticles: 0,
        unpinnedPopulatedFrames: 0,
        chromeCounts: [],
        fetches: [],
        abortedReads: 0,
      };
      window.__impReloadMon = mon;
      const origFetch = window.fetch.bind(window);
      window.fetch = async (input, init) => {
        const url = typeof input === 'string' ? input : (input && input.url ? input.url : String(input));
        const body = init && typeof init.body === 'string' ? init.body : '';
        mon.fetches.push({ url, body: body.slice(0, 96) });
        try {
          return await origFetch(input, init);
        } catch (err) {
          if (url.includes('/api/read')) mon.abortedReads++;
          throw err;
        }
      };
      const sample = (isRaf) => {
        if (isRaf) mon.rafSamples++; else mon.moSamples++;
        const feedSurf = document.querySelector('[data-surface="swarm.feed"]');
        const solo = document.querySelectorAll('.imp-wb-solo-msg').length;
        if (solo > mon.soloArticles) mon.soloArticles = solo;
        const swarmArts = feedSurf ? [...feedSurf.querySelectorAll('article.swarm-entry')].filter(isVis).length : 0;
        if (swarmArts > mon.maxVis) mon.maxVis = swarmArts;
        else if (mon.maxVis > 0 && swarmArts === 0) {
          if (isRaf) mon.rafDrops++; else mon.moDrops++;
        }
        const thrSurf = document.querySelector('[data-surface="swarm.thread"]');
        const thrArts = thrSurf ? [...thrSurf.querySelectorAll('article.swarm-entry')].filter(isVis).length : 0;
        if (thrArts > mon.maxThrVis) mon.maxThrVis = thrArts;
        else if (mon.maxThrVis > 0 && thrArts === 0 && isRaf) mon.thrDrops++;
        if (!isRaf) return;
        for (const sc of document.querySelectorAll('#pane-feed imp-state-card')) {
          if (isVis(sc)) {
            mon.emptyFrames++;
            const title = sc.title || sc.getAttribute('title') || '';
            if (title && !mon.emptyTitles.includes(title)) mon.emptyTitles.push(title);
          }
        }
        const clrBtn = document.querySelector('.swarm-feed-state imp-button');
        const hasQ = Boolean(new URL(location.href).searchParams.get('q'));
        if (clrBtn && !hasQ && isVis(clrBtn)) mon.clearFilterLeaks++;
        const skel = document.querySelector('#pane-feed imp-skeleton, .swarm-feed-skeleton');
        if (skel && isVis(skel)) mon.skelFrames++;
        const feedEmpty = document.querySelector('imp-feed.swarm-feed-stream [data-part="empty"]');
        if (feedEmpty && isVis(feedEmpty)) mon.feedEmptyOverlayFrames++;
        const thrState = document.querySelector('.swarm-thread-state');
        if (thrState && isVis(thrState)) mon.thrEmptyFrames++;
        const feedEl = document.querySelector('imp-feed.swarm-feed-stream');
        const scroller = feedEl && feedEl.scrollerElement;
        if (swarmArts > 0 && scroller && scroller.scrollHeight > scroller.clientHeight + 80) {
          const distFromBottom = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop;
          if (distFromBottom > 80) mon.unpinnedPopulatedFrames++;
        }
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const cc = nav ? [...nav.querySelectorAll('.imp-wb-slot-host [data-slot-id]')].filter(isVis).length : 0;
        if (mon.chromeCounts.length === 0 || mon.chromeCounts[mon.chromeCounts.length - 1] !== cc) {
          mon.chromeCounts.push(cc);
        }
      };
      // Observe Document directly so pre-parse addScriptToEvaluateOnNewDocument always attaches even when documentElement is null.
      const mo = new MutationObserver(() => sample(false));
      mo.observe(document, { childList: true, subtree: true, attributes: true });
      const tick = () => {
        sample(true);
        if (performance.now() - t0 < 5000) requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
    })();`;
    const added = (await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: probeScript })) as { identifier: string };
    await cdp.send('Network.setCacheDisabled', { cacheDisabled: false });

    interface ReloadMonResult {
      readonly docId: string;
      readonly moSamples: number;
      readonly rafSamples: number;
      readonly maxVis: number;
      readonly maxThrVis: number;
      readonly moDrops: number;
      readonly rafDrops: number;
      readonly thrDrops: number;
      readonly emptyFrames: number;
      readonly emptyTitles: readonly string[];
      readonly skelFrames: number;
      readonly thrEmptyFrames: number;
      readonly feedEmptyOverlayFrames: number;
      readonly clearFilterLeaks: number;
      readonly soloArticles: number;
      readonly unpinnedPopulatedFrames: number;
      readonly chromeCounts: readonly number[];
      readonly fetches: ReadonlyArray<{ readonly url: string; readonly body: string }>;
      readonly abortedReads: number;
    }

    const waitForNewDocSettled = async (
      prevDocId: string,
      settledExpr: string,
      timeoutMs: number,
      label: string,
    ): Promise<void> => {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        try {
          const ok = await evalJs<boolean>(
            cdp,
            `Boolean(window.__impReloadMon && window.__impReloadMon.docId !== ${JSON.stringify(prevDocId)} && (${settledExpr}))`,
          );
          if (ok) return;
        } catch {
          // Ignore transient execution-context teardown across Page.reload commit.
        }
        await sleep(30);
      }
      throw new Error(`Timed out after ${timeoutMs}ms waiting for reloaded document (${label})`);
    };

    const runWarmReloadCase = async (opts: {
      readonly label: string;
      readonly url: string;
      readonly width: number;
      readonly height: number;
      readonly mobile: boolean;
      readonly rttMs: number;
      readonly expectThread: boolean;
    }): Promise<void> => {
      await setViewport(cdp, opts.width, opts.height, opts.mobile);
      await cdp.send('Network.emulateNetworkConditions', {
        offline: false,
        latency: 0,
        downloadThroughput: -1,
        uploadThroughput: -1,
      });
      await navigateAndWaitReady(cdp, opts.url);
      await waitFor(
        cdp,
        opts.expectThread
          ? `document.querySelectorAll('[data-surface="swarm.thread"] article.swarm-entry').length > 0 && (${opts.mobile} || document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0)`
          : `document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0`,
        8_000,
        `${opts.label} warm prime`,
      );
      const prevDocId = await evalJs<string>(cdp, `window.__impReloadMon?.docId ?? ''`);
      assert.ok(prevDocId.length > 0, `${opts.label}: warm-prime document must have probe docId`);
      if (opts.rttMs > 0) {
        await cdp.send('Network.emulateNetworkConditions', {
          offline: false,
          latency: opts.rttMs,
          downloadThroughput: (12 * 1024 * 1024) / 8,
          uploadThroughput: (6 * 1024 * 1024) / 8,
        });
      }
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitForNewDocSettled(
        prevDocId,
        opts.expectThread
          ? `document.querySelectorAll('[data-widget="workbench.nav"] .imp-wb-slot-host [data-slot-id]').length > 0 && document.querySelectorAll('[data-surface="swarm.thread"] article.swarm-entry').length > 0 && (${opts.mobile} || document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0)`
          : `document.querySelectorAll('[data-widget="workbench.nav"] .imp-wb-slot-host [data-slot-id]').length > 0 && document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0`,
        10_000,
        `${opts.label} warm reload settle`,
      );
      await sleep(250);
      const mon = await evalJs<ReloadMonResult>(cdp, 'window.__impReloadMon');
      await cdp.send('Network.emulateNetworkConditions', {
        offline: false,
        latency: 0,
        downloadThroughput: -1,
        uploadThroughput: -1,
      });

      assert.notEqual(mon.docId, prevDocId, `${opts.label}: reload monitor must come from freshly reloaded document`);
      assert.ok(mon.moSamples > 0, `${opts.label}: MutationObserver must record >0 samples on reloaded document`);
      assert.ok(mon.rafSamples > 0, `${opts.label}: rAF sampler must record >0 frames on reloaded document`);
      assert.ok(mon.maxVis > 0, `${opts.label}: feed must render populated messages`);
      if (opts.expectThread) assert.ok(mon.maxThrVis > 0, `${opts.label}: thread must render populated messages`);
      assert.equal(mon.moDrops, 0, `${opts.label}: message count must never drop >0 -> 0 in MutationObserver`);
      assert.equal(mon.rafDrops, 0, `${opts.label}: message count must never drop >0 -> 0 across rAF frames`);
      assert.equal(mon.thrDrops, 0, `${opts.label}: thread message count must never drop >0 -> 0`);
      assert.equal(mon.emptyFrames, 0, `${opts.label}: 0 empty-state flash frames allowed (saw ${JSON.stringify(mon.emptyTitles)})`);
      assert.equal(mon.skelFrames, 0, `${opts.label}: 0 skeleton flash frames allowed on warm reload`);
      assert.equal(mon.thrEmptyFrames, 0, `${opts.label}: 0 "Thread not found" flash frames allowed`);
      assert.equal(mon.feedEmptyOverlayFrames, 0, `${opts.label}: 0 <imp-feed> [data-part="empty"] flash frames allowed`);
      assert.equal(mon.clearFilterLeaks, 0, `${opts.label}: Clear filter button must never leak when q is empty`);
      assert.equal(mon.soloArticles, 0, `${opts.label}: fallback solo feed must never flash before swarm.feed mounts`);
      assert.equal(mon.unpinnedPopulatedFrames, 0, `${opts.label}: 0 top-to-bottom scroll jump frames on populated feed`);
      assert.equal(mon.abortedReads, 0, `${opts.label}: 0 aborted /api/read fetches on warm reload`);
      const edgeReads = mon.fetches.filter(
        (f) => f.url.includes('/api/read') && f.body === '{"Edges":{"src":null,"dst":null,"kind":null}}',
      ).length;
      assert.equal(edgeReads, 1, `${opts.label}: expected exactly 1 full Edges snapshot read per reload, got ${edgeReads}`);
      const nonZeroChrome = mon.chromeCounts.filter((c) => c > 0);
      assert.equal(
        nonZeroChrome.length,
        1,
        `${opts.label}: unified nav plugin chrome slots must mount atomically (0 -> N), got ${JSON.stringify(mon.chromeCounts)}`,
      );
    };

    try {
      await runWarmReloadCase({
        label: 'desktop-0ms',
        url: `${srv.baseUrl}/`,
        width: 1440,
        height: 900,
        mobile: false,
        rttMs: 0,
        expectThread: false,
      });
      await runWarmReloadCase({
        label: 'desktop-80ms',
        url: `${srv.baseUrl}/`,
        width: 1440,
        height: 900,
        mobile: false,
        rttMs: 80,
        expectThread: false,
      });
      await runWarmReloadCase({
        label: 'mobile-80ms',
        url: `${srv.baseUrl}/`,
        width: 412,
        height: 915,
        mobile: true,
        rttMs: 80,
        expectThread: false,
      });
      await runWarmReloadCase({
        label: 'desktop-thread-80ms',
        url: `${srv.baseUrl}/?thread=${encodeURIComponent(seeded.rootThreadId)}`,
        width: 1440,
        height: 900,
        mobile: false,
        rttMs: 80,
        expectThread: true,
      });

      // Stale hot-reload hash in sessionStorage must self-invalidate cleanly against `<link data-imp-plugin-css>` (0 404s, 0 errors).
      await setViewport(cdp, 1440, 900, false);
      await evalJs<void>(
        cdp,
        `sessionStorage.setItem('imp:wb:plugins:v1', JSON.stringify([
          { name: 'swarm', entryUrl: '/plugin-assets/swarm/0000000000000000/ui/dist/index.js' },
          { name: 'models', entryUrl: '/plugin-assets/models/0000000000000000/ui/dist/index.js' },
        ]))`,
      );
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
      await waitFor(
        cdp,
        `document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0`,
        8_000,
        'stale sessionStorage hash reload',
      );
      const staleMon = await evalJs<ReloadMonResult>(cdp, 'window.__impReloadMon');
      assert.equal(staleMon.emptyFrames, 0, 'cold/invalidated plugin cache must still have 0 empty-state flash frames');
      assert.equal(staleMon.soloArticles, 0, 'cold/invalidated plugin cache must still have 0 fallback solo-feed frames');

      // Live resync (`workbench.refresh`), offline -> online SSE reconnect, and `Chat -> Agents -> Chat` view switch:
      // 100% mounted `<article>` DOM identity preserved, 0 drops, 0 empty/skeleton flashes, 0 scroll jumps.
      const resyncCheck = await evalJs<{
        total: number; preserved: number; added: number; removed: number; drops: number; emptySeen: number; scrollDelta: number;
      }>(cdp, `(async () => {
        const feed = document.querySelector('imp-feed.swarm-feed-stream');
        const surf = document.querySelector('[data-surface="swarm.feed"]');
        const before = [...feed.querySelectorAll('article.swarm-entry')];
        const baseTop = feed.scrollerElement.scrollTop;
        let added = 0, removed = 0, drops = 0, emptySeen = 0;
        const mo = new MutationObserver((recs) => {
          for (const r of recs) {
            for (const n of r.addedNodes) if (n.nodeType === 1) added += (n.matches?.('article.swarm-entry') ? 1 : 0) + (n.querySelectorAll?.('article.swarm-entry').length || 0);
            for (const n of r.removedNodes) if (n.nodeType === 1) removed += (n.matches?.('article.swarm-entry') ? 1 : 0) + (n.querySelectorAll?.('article.swarm-entry').length || 0);
          }
          if (feed.hidden || feed.querySelectorAll('article.swarm-entry').length === 0) drops++;
          const st = surf.querySelector('.swarm-feed-state');
          const sk = surf.querySelector('imp-skeleton, .swarm-feed-skeleton');
          if ((st && getComputedStyle(st).display !== 'none') || (sk && getComputedStyle(sk).display !== 'none')) emptySeen++;
        });
        mo.observe(surf, { childList: true, subtree: true, attributes: true });
        await window.__impWorkbench.dispatcher.dispatch('workbench.refresh', {});
        await new Promise((r) => setTimeout(r, 400));
        mo.disconnect();
        const after = [...feed.querySelectorAll('article.swarm-entry')];
        const preserved = before.filter((el, i) => after[i] === el).length;
        return { total: before.length, preserved, added, removed, drops, emptySeen, scrollDelta: Math.abs(feed.scrollerElement.scrollTop - baseTop) };
      })()`);
      assert.ok(resyncCheck.total > 0);
      assert.equal(resyncCheck.preserved, resyncCheck.total, 'workbench.refresh resync must preserve identical mounted message DOM nodes');
      assert.equal(resyncCheck.added, 0);
      assert.equal(resyncCheck.removed, 0);
      assert.equal(resyncCheck.drops, 0);
      assert.equal(resyncCheck.emptySeen, 0);
      assert.ok(resyncCheck.scrollDelta <= 1, `expected 0 scroll jump on resync, got ${resyncCheck.scrollDelta}px`);

      // Offline -> online SSE reconnect cycle preserves identical DOM nodes in place.
      await evalJs<boolean>(cdp, `(() => {
        const feed = document.querySelector('imp-feed.swarm-feed-stream');
        const surf = document.querySelector('[data-surface="swarm.feed"]');
        const p = {
          before: [...feed.querySelectorAll('article.swarm-entry')],
          baseTop: feed.scrollerElement.scrollTop,
          added: 0, removed: 0, drops: 0, emptySeen: 0,
        };
        p.mo = new MutationObserver((recs) => {
          for (const r of recs) {
            for (const n of r.addedNodes) if (n.nodeType === 1) p.added += (n.matches?.('article.swarm-entry') ? 1 : 0) + (n.querySelectorAll?.('article.swarm-entry').length || 0);
            for (const n of r.removedNodes) if (n.nodeType === 1) p.removed += (n.matches?.('article.swarm-entry') ? 1 : 0) + (n.querySelectorAll?.('article.swarm-entry').length || 0);
          }
          if (feed.hidden || feed.querySelectorAll('article.swarm-entry').length === 0) p.drops++;
          const st = surf.querySelector('.swarm-feed-state');
          const sk = surf.querySelector('imp-skeleton, .swarm-feed-skeleton');
          if ((st && getComputedStyle(st).display !== 'none') || (sk && getComputedStyle(sk).display !== 'none')) p.emptySeen++;
        });
        p.mo.observe(surf, { childList: true, subtree: true, attributes: true });
        window.__impReconCheck = p;
        return true;
      })()`);
      await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
      await evalJs<void>(cdp, `window.dispatchEvent(new Event('offline'))`);
      await sleep(250);
      await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      await evalJs<void>(cdp, `window.dispatchEvent(new Event('online'))`);
      await sleep(500);
      const reconCheck = await evalJs<{
        total: number; preserved: number; added: number; removed: number; drops: number; emptySeen: number; scrollDelta: number;
      }>(cdp, `(() => {
        const p = window.__impReconCheck;
        p.mo.disconnect();
        const feed = document.querySelector('imp-feed.swarm-feed-stream');
        const after = [...feed.querySelectorAll('article.swarm-entry')];
        return {
          total: p.before.length,
          preserved: p.before.filter((el, i) => after[i] === el).length,
          added: p.added, removed: p.removed, drops: p.drops, emptySeen: p.emptySeen,
          scrollDelta: Math.abs(feed.scrollerElement.scrollTop - p.baseTop),
        };
      })()`);
      assert.equal(reconCheck.preserved, reconCheck.total, 'offline->online reconnect must preserve identical mounted message DOM nodes');
      assert.equal(reconCheck.added, 0);
      assert.equal(reconCheck.removed, 0);
      assert.equal(reconCheck.drops, 0);
      assert.equal(reconCheck.emptySeen, 0);
      assert.ok(reconCheck.scrollDelta <= 1, `expected 0 scroll jump on reconnect, got ${reconCheck.scrollDelta}px`);

      // View switch `Chat -> Agents -> Chat`: 0 "No agents connected" / skeleton / empty-state flash on frame 0.
      const switchCheck = await evalJs<{
        agentsEmpty: boolean; agentsSkel: boolean; agentsRows: number; chatEmpty: boolean; chatRows: number; scrollDelta: number;
      }>(cdp, `(async () => {
        const baseTop = document.querySelector('imp-feed.swarm-feed-stream').scrollerElement.scrollTop;
        await window.__impWorkbench.dispatcher.dispatch('workbench.view.agents', {});
        await new Promise((r) => requestAnimationFrame(r));
        const agState = document.querySelector('.swarm-agents-state');
        const agSkel = document.querySelector('[data-surface="swarm.agents"] imp-skeleton, .swarm-agents-skeleton');
        const agentsEmpty = Boolean(agState && getComputedStyle(agState).display !== 'none');
        const agentsSkel = Boolean(agSkel && getComputedStyle(agSkel).display !== 'none');
        const agentsRows = document.querySelectorAll('[data-surface="swarm.agents"] [data-agent-id]').length;
        await window.__impWorkbench.dispatcher.dispatch('workbench.view.chat', {});
        await new Promise((r) => requestAnimationFrame(r));
        const feed = document.querySelector('imp-feed.swarm-feed-stream');
        const chatState = document.querySelector('.swarm-feed-state');
        const chatEmpty = Boolean(chatState && getComputedStyle(chatState).display !== 'none');
        const chatRows = feed.querySelectorAll('article.swarm-entry').length;
        return { agentsEmpty, agentsSkel, agentsRows, chatEmpty, chatRows, scrollDelta: Math.abs(feed.scrollerElement.scrollTop - baseTop) };
      })()`);
      assert.equal(switchCheck.agentsEmpty, false, 'switching to populated Agents view must not flash "No agents connected"');
      assert.equal(switchCheck.agentsSkel, false, 'switching to populated Agents view must not flash skeleton');
      assert.ok(switchCheck.agentsRows > 0, 'populated Agents view must render rows immediately');
      assert.equal(switchCheck.chatEmpty, false, 'switching back to Chat must not flash empty state');
      assert.ok(switchCheck.chatRows > 0, 'switching back to Chat must render rows immediately');
      assert.ok(switchCheck.scrollDelta <= 2, `switching back to Chat must preserve bottom scroll, got delta ${switchCheck.scrollDelta}px`);

      // Filter-to-zero shows Clear filter action; missing thread shows "Thread not found" once complete.
      const filterAndMissing = await evalJs<{
        filterTitle: string; filterBtnVis: boolean; restoredRows: number; missingThreadTitle: string;
      }>(cdp, `(async () => {
        window.__impWorkbench.setParams({ q: '__zzz_no_matching_message__' });
        for (let i = 0; i < 20; i++) {
          const s = document.querySelector('.swarm-feed-state');
          if (s && !s.hidden) break;
          await new Promise((r) => requestAnimationFrame(r));
        }
        const sc = document.querySelector('.swarm-feed-state');
        const btn = sc.querySelector('imp-button');
        const filterTitle = !sc.hidden ? (sc.title || '') : '';
        const filterBtnVis = Boolean(btn && !btn.hidden && getComputedStyle(btn).display !== 'none');
        if (btn) btn.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const restoredRows = document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length;
        window.__impWorkbench.setParams({ thread: 'nonexistent-thread-id-6202' });
        for (let i = 0; i < 40; i++) {
          const ts = document.querySelector('.swarm-thread-state');
          if (ts && !ts.hidden) break;
          await new Promise((r) => setTimeout(r, 50));
        }
        const ts = document.querySelector('.swarm-thread-state');
        const missingThreadTitle = ts && !ts.hidden ? (ts.title || '') : '';
        window.__impWorkbench.setParams({ thread: '' });
        return { filterTitle, filterBtnVis, restoredRows, missingThreadTitle };
      })()`);
      assert.equal(filterAndMissing.filterTitle, 'No matching messages');
      assert.equal(filterAndMissing.filterBtnVis, true, 'Clear filter button must appear when active filter matches 0 rows');
      assert.ok(filterAndMissing.restoredRows > 0);
      assert.equal(filterAndMissing.missingThreadTitle, 'Thread not found');

      // SSE `hello`/`resync` & edge-snapshot dedup state machine:
      // 1) Boot `hello(head=2500, maxGap=2000)` + trailing same-head `gap_exceeded` -> 1 Edges read, 1 Nodes batch, 0 extra settings/state fetches.
      // 2) Post-boot `store_changed` (same head=2500) & `schema_changed` (omitted head) -> NOT swallowed; force Edges + Nodes + settings + state refresh.
      // 3) Store rotation `store_uid: u1 -> u2` at lower `head_seq: 50` (and `51`) -> resets watermark and hydrates at 50 and 51 (dedups repeat 51).
      // 4) Live `store_event` advancing seq to 2600 + internal reconnect `hello(head=2600, maxGap=2000)` -> does NOT arm `helloTriggeredGapAt` or swallow a later `gap_exceeded` (with omitted or matching head).
      const sseHarness = (await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          delete window.SharedWorker;
          const counts = { edges: 0, msgNodes: 0, settings: 0, state: 0 };
          window.__impSseCounts = counts;
          window.__impFakeEs = null;
          const baseFetch = window.fetch.bind(window);
          window.fetch = (input, init) => {
            const url = typeof input === 'string' ? input : (input && input.url ? input.url : String(input));
            const body = init && typeof init.body === 'string' ? init.body : '';
            if (url.includes('/api/read') && body === '{"Edges":{"src":null,"dst":null,"kind":null}}') counts.edges++;
            else if (url.includes('/api/read') && body.includes('"tags":["message"]')) counts.msgNodes++;
            else if (url.includes('/api/settings') && !url.includes('/raw') && (!init || !init.method || init.method === 'GET')) counts.settings++;
            else if (
              url.includes('/api/state')
              || (url.includes('/api/read') && body.includes('"Snapshot"') && body.includes('"tags":["actor","agent"]'))
            ) counts.state++;
            return baseFetch(input, init);
          };
          class FakeEventSource {
            constructor(url) {
              this.url = url;
              this.readyState = 1;
              this.onopen = null;
              this.onerror = null;
              this._ls = new Map();
              window.__impFakeEs = this;
              queueMicrotask(() => { if (this.onopen) this.onopen(new Event('open')); });
            }
            addEventListener(type, fn) {
              const arr = this._ls.get(type) || [];
              arr.push(fn);
              this._ls.set(type, arr);
            }
            removeEventListener(type, fn) {
              const arr = this._ls.get(type);
              if (arr) this._ls.set(type, arr.filter((x) => x !== fn));
            }
            emit(type, payload) {
              const ev = new MessageEvent(type, { data: JSON.stringify(payload) });
              for (const fn of [...(this._ls.get(type) || [])]) fn(ev);
            }
            close() { this.readyState = 2; }
          }
          window.EventSource = FakeEventSource;
        })();`,
      })) as { identifier: string };
      try {
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
        await waitFor(
          cdp,
          `Boolean(window.__impFakeEs && document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0)`,
          8_000,
          'fake EventSource boot mount',
        );
        await sleep(80);
        const sseCheck = await evalJs<{
          boot: { edges: number; msgNodes: number; settings: number; state: number };
          storeChanged: { edges: number; msgNodes: number; settings: number; state: number };
          schemaOmittedHead: { edges: number; msgNodes: number; settings: number; state: number };
          rotate50: { edges: number; msgNodes: number };
          advance51: { edges: number };
          repeat51: { edges: number };
          reconnect2600: { msgNodes: number };
          laterGapOmitted: { edges: number; msgNodes: number; settings: number; state: number };
          laterGap2600: { edges: number; msgNodes: number; settings: number; state: number };
        }>(cdp, `(async () => {
          const es = () => window.__impFakeEs;
          const c = window.__impSseCounts;
          const snap = () => ({ ...c });
          const diff = (a, b) => ({
            edges: b.edges - a.edges,
            msgNodes: b.msgNodes - a.msgNodes,
            settings: b.settings - a.settings,
            state: b.state - a.state,
          });
          const settle = () => new Promise((r) => setTimeout(r, 150));

          // 1) Boot hello (head=2500 > maxGap=2000) + immediate trailing same-head gap_exceeded.
          let s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u1', schema_version: 1, head_seq: 2500, events_floor_seq: 0, max_gap: 2000 });
          es().emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u1', schema_version: 1, head_seq: 2500, events_floor_seq: 0 });
          await settle();
          const boot = diff(s0, snap());

          // 2a) Same-head store_changed resync must NOT be treated as boot catch-up.
          s0 = snap();
          es().emit('resync', { store_id: 'default', reason: 'store_changed', store_uid: 'u1', schema_version: 1, head_seq: 2500 });
          await settle();
          const storeChanged = diff(s0, snap());

          // 2b) schema_changed resync with omitted head_seq must also force full refresh.
          s0 = snap();
          es().emit('resync', { store_id: 'default', reason: 'schema_changed', store_uid: 'u1', schema_version: 5 });
          await settle();
          const schemaOmittedHead = diff(s0, snap());

          // 3) Rotate store_uid u1 -> u2 at smaller head_seq=50, then hello(51), then repeat hello(51).
          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 50, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          const rotate50 = diff(s0, snap());

          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 51, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          const advance51 = diff(s0, snap());

          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 51, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          const repeat51 = diff(s0, snap());

          // 4) Advance stream via live store_event to seq=2600, then internal reconnect hello(head=2600, maxGap=2000),
          // then later genuine gap_exceeded resyncs (omitted head_seq and head_seq=2600).
          es().emit('store_event', { store_id: 'default', seq: 2600, kind: 'custom.ping', actor: 'sys', target: 'sys', payload: {}, created_at: 2600 });
          await settle();
          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 2600, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          const reconnect2600 = diff(s0, snap());

          s0 = snap();
          es().emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u2', schema_version: 5 });
          await settle();
          const laterGapOmitted = diff(s0, snap());

          // Re-emit internal reconnect hello(2600, maxGap=2000) and verify even head_seq=2600 gap_exceeded is NOT swallowed.
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 2600, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          s0 = snap();
          es().emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u2', schema_version: 5, head_seq: 2600 });
          await settle();
          const laterGap2600 = diff(s0, snap());

          return { boot, storeChanged, schemaOmittedHead, rotate50, advance51, repeat51, reconnect2600, laterGapOmitted, laterGap2600 };
        })()`);
        assert.deepEqual(sseCheck.boot, { edges: 1, msgNodes: 1, settings: 0, state: 0 }, 'boot hello+gap_exceeded must coalesce to 1 Edges + 1 Nodes batch and 0 extra settings/state reads');
        assert.deepEqual(sseCheck.storeChanged, { edges: 1, msgNodes: 1, settings: 1, state: 1 }, 'same-head store_changed must force Edges + Nodes + settings + state refresh');
        assert.deepEqual(sseCheck.schemaOmittedHead, { edges: 1, msgNodes: 1, settings: 1, state: 1 }, 'omitted-head schema_changed must force Edges + Nodes + settings + state refresh');
        assert.equal(sseCheck.rotate50.edges, 1, 'store_uid rotation to lower head_seq=50 must force Edges refresh');
        assert.equal(sseCheck.rotate50.msgNodes, 1, 'store_uid rotation to lower head_seq=50 must trigger Nodes resync');
        assert.equal(sseCheck.advance51.edges, 1, 'post-rotation hello(51) must not be blocked by pre-rotation head_seq=2500 watermark');
        assert.equal(sseCheck.repeat51.edges, 0, 'duplicate hello(51) on same store_uid must dedup');
        assert.equal(sseCheck.reconnect2600.msgNodes, 0, 'internal reconnect hello(2600, maxGap=2000) after delta@2600 must not trigger spurious Nodes resync');
        assert.deepEqual(sseCheck.laterGapOmitted, { edges: 1, msgNodes: 1, settings: 1, state: 1 }, 'later omitted-head gap_exceeded after internal reconnect must not be swallowed');
        assert.deepEqual(sseCheck.laterGap2600, { edges: 1, msgNodes: 1, settings: 1, state: 1 }, 'later same-head gap_exceeded after internal reconnect must not be swallowed');

        // 5) Cold unbound boot with server `schema_version = 5 > initSchema = 1`: single trailing
        //    same-head/same-schema `schema_changed` echo coalesces to 1 Edges + 1 Nodes batch, while a
        //    repeat same-head/same-schema `schema_changed` is NOT swallowed (one-shot guarantee).
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
        await waitFor(
          cdp,
          `Boolean(window.__impFakeEs && document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0)`,
          8_000,
          'fake EventSource cold schema handshake mount',
        );
        await sleep(80);
        const schemaBootCheck = await evalJs<{
          coldEcho: { edges: number; msgNodes: number; settings: number; state: number };
          repeatSameSchema: { edges: number; msgNodes: number; settings: number; state: number };
        }>(cdp, `(async () => {
          const es = () => window.__impFakeEs;
          const c = window.__impSseCounts;
          const snap = () => ({ ...c });
          const diff = (a, b) => ({
            edges: b.edges - a.edges,
            msgNodes: b.msgNodes - a.msgNodes,
            settings: b.settings - a.settings,
            state: b.state - a.state,
          });
          const settle = () => new Promise((r) => setTimeout(r, 150));

          let s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u1', schema_version: 5, head_seq: 120, events_floor_seq: 0, max_gap: 2000 });
          es().emit('resync', { store_id: 'default', reason: 'schema_changed', store_uid: 'u1', schema_version: 5, head_seq: 120, requested_since: 0 });
          await settle();
          const coldEcho = diff(s0, snap());

          s0 = snap();
          es().emit('resync', { store_id: 'default', reason: 'schema_changed', store_uid: 'u1', schema_version: 5, head_seq: 120 });
          await settle();
          const repeatSameSchema = diff(s0, snap());

          return { coldEcho, repeatSameSchema };
        })()`);
        assert.deepEqual(schemaBootCheck.coldEcho, { edges: 1, msgNodes: 1, settings: 0, state: 0 }, 'cold boot schema_version>1 echo must coalesce to 1 Edges + 1 Nodes and 0 extra settings/state reads');
        assert.deepEqual(schemaBootCheck.repeatSameSchema, { edges: 1, msgNodes: 1, settings: 1, state: 1 }, 'second same-head/same-schema schema_changed must force full refresh (one-shot)');
      } finally {
        await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: sseHarness.identifier });
      }

      // Genuinely empty store (0 messages, 0 agents) still shows clean empty state with Clear filter strictly hidden!
      const emptySrv = await startImpUiServer(INITIAL_CONFIG_TOML);
      try {
        await navigateAndWaitReady(cdp, `${emptySrv.baseUrl}/`);
        await waitFor(
          cdp,
          `Boolean(document.querySelector('.swarm-feed-state') && !document.querySelector('.swarm-feed-state').hidden)`,
          8_000,
          'genuinely empty store empty state',
        );
        const emptyCheck = await evalJs<{
          chatTitle: string; chatClearDisplay: string; agentsTitle: string; agentsClearDisplay: string;
        }>(cdp, `(async () => {
          const sc = document.querySelector('.swarm-feed-state');
          const cBtn = sc.querySelector('imp-button');
          const chatTitle = sc.title || '';
          const chatClearDisplay = cBtn ? getComputedStyle(cBtn).display : 'none';
          await window.__impWorkbench.dispatcher.dispatch('workbench.view.agents', {});
          for (let i = 0; i < 40; i++) {
            const as = document.querySelector('.swarm-agents-state');
            if (as && !as.hidden) break;
            await new Promise((r) => setTimeout(r, 50));
          }
          const as = document.querySelector('.swarm-agents-state');
          const aBtn = as ? as.querySelector('imp-button') : null;
          return {
            chatTitle,
            chatClearDisplay,
            agentsTitle: as && !as.hidden ? (as.title || '') : '',
            agentsClearDisplay: aBtn ? getComputedStyle(aBtn).display : 'none',
          };
        })()`);
        assert.equal(emptyCheck.chatTitle, 'Start the conversation');
        assert.equal(emptyCheck.chatClearDisplay, 'none', 'unfiltered empty Chat must strictly hide Clear filter button');
        assert.equal(emptyCheck.agentsTitle, 'No agents connected');
        assert.equal(emptyCheck.agentsClearDisplay, 'none', 'unfiltered empty Agents must strictly hide Clear filter button');
      } finally {
        await emptySrv.stop();
      }
    } finally {
      await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: added.identifier });
      await cdp.send('Network.emulateNetworkConditions', {
        offline: false,
        latency: 0,
        downloadThroughput: -1,
        uploadThroughput: -1,
      });
    }

    assertZeroRuntimeErrors('Oracle #8');
  });

  it('Oracle #9 (task-6201): zero-FOUC rAF audit, bundled CSS + gzip + modulepreload waterfall, delayed/404 CSS resilience, dark/3-theme & /__gallery + warm immutable cache across 80ms-RTT Fast 4G', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    // Verify `/api/events` SSE is never gzip-encoded and flushes its initial frame immediately.
    const sseAc = new AbortController();
    const sseRes = await fetch(`${srv.baseUrl}/api/events`, {
      headers: { accept: 'text/event-stream', 'accept-encoding': 'gzip, br' },
      signal: sseAc.signal,
    });
    assert.equal(sseRes.status, 200);
    assert.equal(sseRes.headers.get('content-encoding'), null, 'SSE /api/events must never be gzipped');
    const firstChunk = await sseRes.body!.getReader().read();
    assert.equal(firstChunk.done, false, 'SSE must flush initial frame immediately without buffering');
    sseAc.abort();

    // Install a document-start rAF FOUC sampler across every cold navigation (MVP shell + /__gallery + dark mode).
    const { identifier: foucScriptId } = await cdp.send<{ identifier: string }>(
      'Page.addScriptToEvaluateOnNewDocument',
      {
        source: `(() => {
          const bad = [];
          let frames = 0;
          let styledFrames = 0;
          let darkFramesChecked = 0;
          const isTransparent = (c) => !c || c === 'transparent' || c === 'rgba(0, 0, 0, 0)';
          const isDarkColor = (c) => {
            if (isTransparent(c)) return false;
            const ok = /^oklch\\(\\s*([0-9.]+)(%?)/.exec(c);
            if (ok) {
              const l = ok[2] === '%' ? Number(ok[1]) / 100 : Number(ok[1]);
              return Number.isFinite(l) && l < 0.35;
            }
            const rgb = /^rgba?\\(\\s*([0-9.]+)[\\s,]+([0-9.]+)[\\s,]+([0-9.]+)(?:[\\s,/]+([0-9.]+))?/.exec(c);
            if (rgb) {
              const a = rgb[4] !== undefined ? Number(rgb[4]) : 1;
              if (!Number.isFinite(a) || a <= 0) return false;
              const lum = (0.2126 * Number(rgb[1]) + 0.7152 * Number(rgb[2]) + 0.0722 * Number(rgb[3])) / 255;
              return Number.isFinite(lum) && lum < 0.25;
            }
            const srgb = /^color\\(srgb\\s+([0-9.]+)\\s+([0-9.]+)\\s+([0-9.]+)/.exec(c);
            if (srgb) {
              const lum = 0.2126 * Number(srgb[1]) + 0.7152 * Number(srgb[2]) + 0.0722 * Number(srgb[3]);
              return Number.isFinite(lum) && lum < 0.25;
            }
            return false;
          };
          const check = () => {
            frames++;
            const root = document.documentElement;
            const body = document.body;
            if (body) {
              // Dark-mode anti-flash: when data-scheme=dark, body background must be opaque dark on every frame
              // (never transparent, #ffffff, or any light theme surface #fbfbfa / #f7f3ed / #f2f5f4).
              if (root.getAttribute('data-scheme') === 'dark') {
                darkFramesChecked++;
                const bg = getComputedStyle(body).backgroundColor;
                if (!isDarkColor(bg)) bad.push('dark-light-or-unstyled-bg:' + bg + '@' + frames);
              }
              const shell = document.querySelector('imp-shell');
              if (shell && shell.getBoundingClientRect().height > 0) {
                const cs = getComputedStyle(shell);
                const disp = cs.display;
                if (disp !== 'grid' && disp !== 'flex') bad.push('unstyled-imp-shell:' + disp + '@' + frames);
                else styledFrames++;
              }
              const omni = document.querySelector('imp-omnibox');
              if (omni && omni.getBoundingClientRect().height > 0) {
                const cs = getComputedStyle(omni);
                if (cs.display === 'inline') bad.push('unstyled-imp-omnibox@' + frames);
              }
              const msg = document.querySelector('imp-message');
              if (msg && (msg.textContent || '').trim().length > 0 && msg.getBoundingClientRect().height > 0) {
                const cs = getComputedStyle(msg);
                if (cs.display === 'inline') bad.push('unstyled-imp-message@' + frames);
              }
              const qv = document.querySelector('imp-models-quota-view');
              if (qv && (qv.textContent || '').trim().length > 0 && qv.getBoundingClientRect().height > 0) {
                const cs = getComputedStyle(qv);
                if (cs.display === 'inline') bad.push('unstyled-quota-view@' + frames);
              }
              const btn = document.querySelector('.imp-gallery imp-button, [data-gallery-root] imp-button, main imp-button');
              if (btn && (btn.textContent || '').trim().length > 0 && btn.getBoundingClientRect().height > 0) {
                const cs = getComputedStyle(btn);
                if (cs.display === 'inline') bad.push('unstyled-gallery-imp-button@' + frames);
                const tok = getComputedStyle(root).getPropertyValue('--imp-accent').trim();
                if (!tok) bad.push('missing-theme-token@' + frames);
                else styledFrames++;
              }
              const annot = document.querySelector('imp-canvas-annotator');
              if (annot && annot.getBoundingClientRect().height > 0) {
                const cs = getComputedStyle(annot);
                if (cs.display !== 'flex' && cs.display !== 'grid') {
                  bad.push('unstyled-canvas-annotator:' + cs.display + '@' + frames);
                }
              }
            }
            if (frames < 600) requestAnimationFrame(check);
          };
          requestAnimationFrame(check);
          window.__impFoucAudit = () => ({
            frames,
            styledFrames,
            darkFramesChecked,
            theme: document.documentElement.getAttribute('data-theme'),
            scheme: document.documentElement.getAttribute('data-scheme'),
            bad: [...bad],
          });
        })();`,
      },
    );

    type NetEntry = {
      url: string;
      status: number;
      encoding: string;
      fromCache: boolean;
      encodedBytes: number;
      mime: string;
      method: string;
      postData: string;
    };
    const net = new Map<string, NetEntry>();
    const onReq = (p: Record<string, unknown>): void => {
      const id = String(p['requestId'] ?? '');
      const req = (p['request'] as Record<string, unknown> | undefined) ?? {};
      net.set(id, {
        url: String(req['url'] ?? ''),
        status: 0,
        encoding: '',
        fromCache: false,
        encodedBytes: 0,
        mime: '',
        method: String(req['method'] ?? 'GET'),
        postData: String(req['postData'] ?? ''),
      });
    };
    const onCache = (p: Record<string, unknown>): void => {
      const e = net.get(String(p['requestId'] ?? ''));
      if (e) e.fromCache = true;
    };
    const onResp = (p: Record<string, unknown>): void => {
      const e = net.get(String(p['requestId'] ?? ''));
      const r = (p['response'] as Record<string, unknown> | undefined) ?? {};
      if (!e) return;
      e.status = Number(r['status'] ?? 0);
      e.mime = String(r['mimeType'] ?? '');
      if (r['fromDiskCache'] || r['fromPrefetchCache'] || r['fromServiceWorker']) e.fromCache = true;
      const hdrs = (r['headers'] as Record<string, unknown> | undefined) ?? {};
      for (const [k, v] of Object.entries(hdrs)) {
        if (k.toLowerCase() === 'content-encoding') e.encoding = String(v).toLowerCase();
      }
    };
    const onFin = (p: Record<string, unknown>): void => {
      const e = net.get(String(p['requestId'] ?? ''));
      if (e) e.encodedBytes = Number(p['encodedDataLength'] ?? 0);
    };
    let trackingNet = true;
    cdp.on('Network.requestWillBeSent', (p) => { if (trackingNet) onReq(p); });
    cdp.on('Network.requestServedFromCache', (p) => { if (trackingNet) onCache(p); });
    cdp.on('Network.responseReceived', (p) => { if (trackingNet) onResp(p); });
    cdp.on('Network.loadingFinished', (p) => { if (trackingNet) onFin(p); });

    const setPen80 = async (enable: boolean): Promise<void> => {
      await cdp.send('Network.emulateNetworkConditions', enable
        ? { offline: false, latency: 80, downloadThroughput: (10 * 1024 * 1024) / 8, uploadThroughput: (3 * 1024 * 1024) / 8 }
        : { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    };

    try {
      // 1. Cold cache + 80ms-RTT Fast 4G on `/` (desktop 1440x900):
      //    0 FOUC frames, <=5 bundled CSS requests, 100% gzipped static/API >=512B, 0 /api/state,
      //    0 /api/mvp/plugins round-trip, and 0 lazy canvas_annotator requests.
      await setViewport(cdp, 1440, 900, false);
      await cdp.send('Network.setCacheDisabled', { cacheDisabled: true });
      await setPen80(true);
      net.clear();
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
      await waitFor(cdp, `document.querySelectorAll('imp-message').length >= 1`, 15_000, 'cold 80ms-RTT chat messages');
      const chatAudit = await evalJs<{ frames: number; styledFrames: number; bad: string[] }>(cdp, 'window.__impFoucAudit()');
      assert.deepEqual(chatAudit.bad, [], `cold 80ms-RTT / FOUC violations: ${JSON.stringify(chatAudit)}`);
      assert.ok(chatAudit.styledFrames >= 1, 'expected non-vacuous styled frames on cold /');

      const entries = [...net.values()].filter((e) => e.url.startsWith(srv.baseUrl));
      const cssReqs = entries.filter((e) => new URL(e.url).pathname.endsWith('.css'));
      assert.ok(
        cssReqs.length >= 2 && cssReqs.length <= 5,
        `expected 2..=5 bundled CSS requests on cold / (was 67), got ${cssReqs.length}: ${cssReqs.map((c) => c.url).join(', ')}`,
      );
      assert.ok(
        entries.every((e) => !new URL(e.url).pathname.startsWith('/api/state')),
        'cold / must not fetch monolithic /api/state',
      );
      assert.ok(
        entries.every((e) => new URL(e.url).pathname !== '/api/mvp/plugins'),
        'cold / must hydrate inline #imp-mvp-plugins without extra /api/mvp/plugins RTT',
      );
      assert.ok(
        entries.every((e) => !e.url.includes('canvas_annotator')),
        'lazy canvas_annotator.{js,css} must not load on initial /',
      );
      const largeUncompressed = entries.filter(
        (e) =>
          e.status === 200 &&
          !e.fromCache &&
          e.encodedBytes >= 1024 &&
          !e.mime.includes('event-stream') &&
          !e.mime.startsWith('image/') &&
          e.encoding !== 'gzip',
      );
      assert.deepEqual(
        largeUncompressed.map((e) => `${e.url} (${e.encodedBytes}B)`),
        [],
        'every >=1KB textual/JSON response on cold / must be gzip-compressed',
      );

      // 2. Warm reload over 80ms-RTT with browser cache ENABLED: 100% of immutable /assets/ & /plugin-assets/ cached + 0 FOUC.
      await cdp.send('Network.setCacheDisabled', { cacheDisabled: false });
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
      await waitFor(cdp, `document.querySelectorAll('imp-message').length >= 1`, 15_000, 'cache-prime chat messages');
      await evalJs(cdp, `window.__impPreReload = true; true`);
      net.clear();
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitFor(
        cdp,
        `window.__impPreReload !== true && document.querySelectorAll('imp-message').length >= 1`,
        15_000,
        'warm reload committed fresh document + chat messages',
      );
      const warmAudit = await evalJs<{ styledFrames: number; bad: string[] }>(cdp, 'window.__impFoucAudit()');
      assert.deepEqual(warmAudit.bad, [], 'warm reload must have 0 FOUC frames');
      assert.ok(warmAudit.styledFrames >= 1, 'warm reload must sample >=1 styled frame on new document');
      const warmImmutable = [...net.values()].filter((e) => {
        if (!e.url.startsWith(srv.baseUrl) || e.status === 0) return false;
        const p = new URL(e.url).pathname;
        return p.startsWith('/assets/') || p.startsWith('/plugin-assets/');
      });
      const warmCachedImmutable = warmImmutable.filter(
        (e) => e.fromCache || e.status === 304 || e.encodedBytes === 0,
      );
      const warmUncachedImmutable = warmImmutable.filter(
        (e) => !e.fromCache && e.status !== 304 && e.encodedBytes > 0,
      );
      assert.ok(
        warmCachedImmutable.length >= 10,
        `expected >=10 cache-served immutable assets on warm reload, got ${warmCachedImmutable.length}`,
      );
      assert.deepEqual(
        warmUncachedImmutable.map((e) => e.url),
        [],
        'warm reload must not re-download immutable content-hashed assets over the wire',
      );

      // 3. Cold mobile 412x915 + 80ms-RTT dark mode across all 3 themes (`imp:theme`) + cold/switch coverage
      //    across Guardrails, Quota, Agents, Settings, and open Thread.
      type FoucThemeAudit = {
        styledFrames: number;
        darkFramesChecked: number;
        theme: string | null;
        scheme: string | null;
        bad: string[];
      };
      await setViewport(cdp, 412, 915, true);
      await cdp.send('Network.setCacheDisabled', { cacheDisabled: true });
      await evalJs(
        cdp,
        `localStorage.setItem('imp:theme', JSON.stringify({ theme: 'default', scheme: 'dark' })); true`,
      );
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=guardrails`);
      await waitFor(cdp, `Boolean(document.querySelector('imp-models-quota-view'))`, 15_000, 'cold mobile guardrails view');
      const grAudit = await evalJs<FoucThemeAudit>(cdp, 'window.__impFoucAudit()');
      assert.equal(grAudit.theme, 'default');
      assert.equal(grAudit.scheme, 'dark');
      assert.ok(grAudit.darkFramesChecked >= 1, 'dark guardrails must sample >=1 dark frame');
      assert.deepEqual(grAudit.bad, [], 'cold mobile 80ms-RTT dark guardrails must have 0 FOUC and 0 light flash');

      // Live view switches on 80ms-RTT: Quota -> Settings -> Chat+Thread with 0 FOUC and 0 light flash.
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota`);
      await waitFor(cdp, `Boolean(document.querySelector('imp-models-quota-view'))`, 15_000, 'cold mobile quota view');
      await evalJs(cdp, `window.__impWorkbench.navigateView('settings'); true`);
      await waitFor(
        cdp,
        `Boolean(document.querySelector('[data-wb-view="settings"]:not([hidden])') && (document.querySelector('[data-wb-view="settings"]')?.textContent || '').trim().length > 0)`,
        15_000,
        'settings view rendered',
      );
      await evalJs(
        cdp,
        `window.__impWorkbench.navigateView('chat'); window.__impWorkbench.openThread(${JSON.stringify(seeded.rootThreadId)}); true`,
      );
      await waitFor(
        cdp,
        `document.querySelectorAll('[data-surface="swarm.thread"] article.swarm-entry').length >= 1`,
        15_000,
        'thread surface rendered',
      );
      const switchAudit = await evalJs<FoucThemeAudit>(cdp, 'window.__impFoucAudit()');
      assert.equal(switchAudit.scheme, 'dark');
      assert.ok(switchAudit.darkFramesChecked >= 1);
      assert.deepEqual(switchAudit.bad, [], 'Quota -> Settings -> Thread switches must have 0 FOUC / 0 light flash');

      for (const themeId of ['warm-paper', 'terminal', 'default']) {
        await evalJs(
          cdp,
          `localStorage.setItem('imp:theme', JSON.stringify({ theme: '${themeId}', scheme: 'dark' })); true`,
        );
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents`);
        await waitFor(
          cdp,
          `Boolean(document.querySelector('[data-wb-view="agents"]:not([hidden])') && (document.querySelector('[data-surface="swarm.agents"]')?.textContent || '').trim().length > 0)`,
          15_000,
          `rendered agents view theme=${themeId}`,
        );
        const thAudit = await evalJs<FoucThemeAudit>(cdp, 'window.__impFoucAudit()');
        assert.equal(thAudit.theme, themeId, `expected data-theme=${themeId}`);
        assert.equal(thAudit.scheme, 'dark', `expected data-scheme=dark on theme=${themeId}`);
        assert.ok(thAudit.darkFramesChecked >= 1, `expected >=1 dark frame checked on theme=${themeId}`);
        assert.deepEqual(thAudit.bad, [], `0 FOUC / 0 light->dark flash on theme=${themeId}`);
      }
      await evalJs(cdp, `localStorage.removeItem('imp:theme'); true`);

      // 4. Delayed lazy stylesheet (`canvas_annotator.css` held 220ms) & failed (404) stylesheet fallback:
      //    annotator waits for CSS with 0 unstyled frames; 404 settles cleanly without hanging!
      await setPen80(false);
      await setViewport(cdp, 1440, 900, false);
      let mode: 'delay' | '404' = 'delay';
      const onPaused = (p: Record<string, unknown>): void => {
        const requestId = String(p['requestId'] ?? '');
        if (mode === '404') {
          void cdp.send('Fetch.fulfillRequest', {
            requestId,
            responseCode: 404,
            responseHeaders: [{ name: 'content-type', value: 'text/plain' }],
            body: '',
          });
        } else {
          setTimeout(() => {
            void cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
          }, 220);
        }
      };
      let interceptActive = true;
      cdp.on('Fetch.requestPaused', (p) => { if (interceptActive) onPaused(p); });
      await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*canvas_annotator.css*', requestStage: 'Request' }] });
      try {
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
        await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.feedback.open', {}); true`);
        await waitFor(
          cdp,
          `Boolean(document.querySelector('imp-dialog[data-widget="workbench.feedback"] [data-action="toggle-screenshot"]'))`,
          8_000,
          'feedback dialog opened with default-collapsed screenshot disclosure',
        );
        await evalJs(
          cdp,
          `document.querySelector('imp-dialog[data-widget="workbench.feedback"] [data-action="toggle-screenshot"]')?.click(); true`,
        );
        await waitFor(
          cdp,
          `Boolean(document.querySelector('imp-canvas-annotator'))`,
          8_000,
          'lazy annotator mounts after delayed stylesheet resolves',
        );
        const delayAudit = await evalJs<{ bad: string[]; sheetLoaded: boolean }>(cdp, `(() => {
          const link = document.querySelector('link[data-imp-lazy="canvas-annotator"]');
          return { ...window.__impFoucAudit(), sheetLoaded: Boolean(link && link.sheet) };
        })()`);
        assert.equal(delayAudit.sheetLoaded, true, 'canvas_annotator.css sheet must be attached before annotator paints');
        assert.deepEqual(delayAudit.bad, [], 'delayed lazy stylesheet must cause 0 unstyled frames');
        // Assert zero console/page/HTTP>=400 errors across steps 1-3 + 4a before triggering the intentional 404.
        assertZeroRuntimeErrors('Oracle #9 cold/warm/3-theme-dark/views/delayed-css');

        // 404 fallback must settle promptly without hanging Feedback dialog open.
        mode = '404';
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
        await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.feedback.open', {}); true`);
        await waitFor(
          cdp,
          `Boolean(document.querySelector('imp-dialog[data-widget="workbench.feedback"] [data-action="toggle-screenshot"]'))`,
          4_000,
          'feedback dialog opened before 404 lazy stylesheet expand',
        );
        const t404 = Date.now();
        await evalJs(
          cdp,
          `document.querySelector('imp-dialog[data-widget="workbench.feedback"] [data-action="toggle-screenshot"]')?.click(); true`,
        );
        await waitFor(
          cdp,
          `Boolean(document.querySelector('imp-canvas-annotator'))`,
          2_400,
          '404 lazy stylesheet must settle via error listener without hanging',
        );
        assert.ok(Date.now() - t404 < 2_400, '404 stylesheet settled promptly');
      } finally {
        interceptActive = false;
        await cdp.send('Fetch.disable');
      }
      chrome.resetErrors(); // Clear deliberate 404 from `badHttp` before `/__gallery` check.

      // 5. Cold `--hot-reload` `/__gallery` over 80ms-RTT: <=2 CSS requests (`base.css` + `ui/all.css`),
      //    all 53 components styled on very first painted frame (0 FOUC, 0 console/HTTP errors).
      const hotSrv = await startImpUiServer(INITIAL_CONFIG_TOML, { hotReload: true, cwd: REPO_ROOT });
      try {
        await setPen80(true);
        net.clear();
        await cdp.send('Page.navigate', { url: `${hotSrv.baseUrl}/__gallery` });
        await waitFor(cdp, `document.querySelectorAll('imp-button').length >= 1`, 20_000, 'cold 80ms-RTT /__gallery');
        const galAudit = await evalJs<{ styledFrames: number; bad: string[] }>(cdp, 'window.__impFoucAudit()');
        assert.deepEqual(galAudit.bad, [], `cold 80ms-RTT /__gallery FOUC violations: ${JSON.stringify(galAudit)}`);
        assert.ok(galAudit.styledFrames >= 1, 'expected styled frames on cold /__gallery');
        const galCss = [...net.values()].filter(
          (e) => e.url.startsWith(hotSrv.baseUrl) && new URL(e.url).pathname.endsWith('.css'),
        );
        assert.equal(
          galCss.length,
          2,
          `/__gallery must load exactly 2 bundled CSS files (was 57), got ${galCss.map((c) => c.url).join(', ')}`,
        );
        assert.ok(
          galCss.every((c) => c.encoding === 'gzip'),
          `/__gallery CSS under --hot-reload must be gzipped: ${JSON.stringify(galCss)}`,
        );
        assertZeroRuntimeErrors('Oracle #9 /__gallery --hot-reload');
      } finally {
        await hotSrv.stop();
      }
    } finally {
      trackingNet = false;
      await setPen80(false).catch(() => {});
      await cdp.send('Network.setCacheDisabled', { cacheDisabled: false }).catch(() => {});
      await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: foucScriptId }).catch(() => {});
    }
  });

  it('Oracle #10 (task-6254): clean single-line thread composer & thread header across mobile 443x511 / 443x862 / 390x844 (dark Terminal & Default) and desktop 1440x900', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    // Seed two 0-reply root threads with realistic long internal node IDs:
    //   1) `node-1797479539033-3` (no subject -> clean 'Thread', hidden 0-reply count)
    //   2) `node-1797479539033-4` (explicit human subject -> 'Release checklist', hidden 0-reply count)
    const threadA = 'node-1797479539033-3';
    const threadB = 'node-1797479539033-4';
    const seedRes = await fetch(`${srv.baseUrl}/api/commit`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        client_op_id: 'task6254-seed-threads',
        ops: [
          {
            PutNode: {
              id: threadA,
              tags: ['message'],
              body: {
                author: 'agent:lead',
                body: 'Thread feedback verification message (node-1797479539033-3).',
                created_at: Date.now(),
              },
            },
          },
          {
            PutNode: {
              id: threadB,
              tags: ['message'],
              body: {
                author: 'agent:builder',
                subject: 'Release checklist',
                body: 'Second thread with explicit human subject.',
                created_at: Date.now() + 1,
              },
            },
          },
        ],
      }),
    });
    assert.equal(seedRes.status, 200, 'seeding task-6254 threads must succeed');

    const measureComposerAndHeader = `(() => {
      const bar = document.querySelector('[data-widget="workbench.omnibox"] [data-part="bar"]');
      const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
      const chip = document.querySelector('[data-widget="workbench.omnibox"] [data-part="target"]');
      const header = document.querySelector('.swarm-thread .swarm-thread-header');
      const titleEl = header?.querySelector('.swarm-thread-title');
      const countEl = header?.querySelector('.swarm-thread-count');
      const closeBtn = header?.querySelector('.swarm-thread-close');
      const br = bar.getBoundingClientRect();
      const tr = ta.getBoundingClientRect();
      const cr = chip ? chip.getBoundingClientRect() : { width: 0, height: 0 };
      const clr = closeBtn ? closeBtn.getBoundingClientRect() : { width: 0, height: 0 };
      const chipHidden = !chip || chip.hidden || getComputedStyle(chip).display === 'none' || cr.width === 0;
      const countHidden = !countEl || countEl.hidden || getComputedStyle(countEl).display === 'none' || !(countEl.textContent || '').trim();
      const overflowPx = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
      return {
        chipHidden,
        chipText: chipHidden ? '' : (chip.textContent || '').trim(),
        barWidth: Math.round(br.width),
        barHeight: Math.round(br.height),
        taWidth: Math.round(tr.width),
        taHeight: Math.round(tr.height),
        taRatio: br.width > 0 ? +(tr.width / br.width).toFixed(3) : 0,
        placeholder: ta.placeholder || '',
        targetKind: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKind || '',
        headerText: (header?.textContent || '').replace(/\\s+/g, ' ').trim(),
        titleText: (titleEl?.textContent || '').trim(),
        countText: (countEl?.textContent || '').trim(),
        countHidden,
        closeW: Math.round(clr.width),
        closeH: Math.round(clr.height),
        overflowPx,
      };
    })()`;

    try {
      // 1. Mobile viewports (443x511 keyboard-up, 443x862, 390x844) in dark mode across Terminal (mono) & Default (sans).
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      for (const vp of [
        { width: 443, height: 511, theme: 'terminal', shot: 'task6254_after_443x511_dark_terminal.png' },
        { width: 443, height: 511, theme: 'default', shot: '' },
        { width: 443, height: 862, theme: 'terminal', shot: '' },
        { width: 390, height: 844, theme: 'terminal', shot: '' },
        { width: 360, height: 640, theme: 'terminal', shot: '' },
      ]) {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.width,
          height: vp.height,
          deviceScaleFactor: 2,
          mobile: true,
        });
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
        await evalJs(cdp, `(() => {
          window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: ${JSON.stringify(vp.theme)} });
          window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: 'dark' });
        })()`);
        await sleep(100);
        const rootMeas = await evalJs<{ barHeight: number; taHeight: number; placeholder: string }>(
          cdp,
          measureComposerAndHeader,
        );
        // Save a root Chat draft to verify close-to-root preserves it.
        if (vp.width === 443 && vp.height === 511 && vp.theme === 'terminal') {
          await evalJs(cdp, `(() => {
            const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
            ta.focus();
            ta.value = 'Root draft stays intact';
            ta.dispatchEvent(new Event('input', { bubbles: true }));
          })()`);
          await sleep(60);
        }

        await evalJs(cdp, `window.__impWorkbench.openThread(${JSON.stringify(threadA)})`);
        await waitFor(
          cdp,
          `document.querySelector('.swarm-thread[data-open="true"] .swarm-thread-title') && window.__impWorkbench.inspect().target.kind === 'thread'`,
          6_000,
          `open threadA at ${vp.width}x${vp.height} (${vp.theme})`,
        );
        await sleep(160);

        const m = await evalJs<{
          chipHidden: boolean;
          chipText: string;
          barWidth: number;
          barHeight: number;
          taWidth: number;
          taHeight: number;
          taRatio: number;
          placeholder: string;
          targetKind: string;
          headerText: string;
          titleText: string;
          countText: string;
          countHidden: boolean;
          closeW: number;
          closeH: number;
          overflowPx: number;
        }>(cdp, measureComposerAndHeader);

        assert.equal(m.chipHidden, true, `${vp.width}x${vp.height} ${vp.theme}: redundant inline Thread #id chip must be hidden (got ${JSON.stringify(m.chipText)})`);
        assert.ok(m.taRatio >= 0.7, `${vp.width}x${vp.height} ${vp.theme}: textarea must span >=70% of composer bar (got ${m.taWidth}/${m.barWidth} = ${m.taRatio})`);
        assert.ok(
          Math.abs(m.taHeight - rootMeas.taHeight) <= 2 && Math.abs(m.barHeight - rootMeas.barHeight) <= 2,
          `${vp.width}x${vp.height} ${vp.theme}: thread composer resting height (${m.barHeight}/${m.taHeight}px) must stay single-line matching root chat (${rootMeas.barHeight}/${rootMeas.taHeight}px)`,
        );
        assert.equal(m.placeholder, 'Reply \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump', `${vp.width}x${vp.height} ${vp.theme}: succinct single-line thread trigger placeholder`);
        assert.equal(m.titleText, 'Thread', `${vp.width}x${vp.height} ${vp.theme}: clean 'Thread' header without raw #id`);
        assert.doesNotMatch(m.headerText, /#\d+/, `${vp.width}x${vp.height} ${vp.theme}: thread header must not leak raw #<digits> node ID`);
        assert.equal(m.countHidden, true, `${vp.width}x${vp.height} ${vp.theme}: 0-reply count must be hidden`);
        assert.ok(!m.headerText.includes('0 replies'), `${vp.width}x${vp.height} ${vp.theme}: thread header must omit '0 replies'`);
        assert.ok(m.closeW >= 44 && m.closeH >= 44, `${vp.width}x${vp.height} ${vp.theme}: close button touch target must be >=44x44px (got ${m.closeW}x${m.closeH})`);
        assert.ok(m.overflowPx <= 1, `${vp.width}x${vp.height} ${vp.theme}: horizontal overflow must be <=1px (got ${m.overflowPx})`);

        if (vp.shot && SCREENSHOT_DIR) {
          mkdirSync(SCREENSHOT_DIR, { recursive: true });
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
          writeFileSync(join(SCREENSHOT_DIR, vp.shot), Buffer.from(shot.data, 'base64'));
        }
      }

      // 2. On 443x511 dark Terminal: verify Backspace on empty input does NOT retarget out of open thread,
      //    @mention and / slash popups work in thread replies, submitting posts to active thread (not root chat)
      //    updating header count from hidden -> '1 reply', switching to threadB shows human title 'Release checklist',
      //    and clicking header 'x' exits thread mode and restores root Chat placeholder & root draft!
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 511, deviceScaleFactor: 2, mobile: true });
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?thread=${threadA}`);
      await waitFor(cdp, `document.querySelector('.swarm-thread[data-open="true"] .swarm-thread-title')`, 6_000, 'reopen threadA');

      // Backspace on empty input must keep targetKind === 'thread' (no silent retarget while chip is hidden).
      const afterEmptyBackspace = await evalJs<string>(cdp, `(async () => {
        const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
        ta.focus();
        ta.value = '';
        ta.setSelectionRange(0, 0);
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return document.querySelector('[data-widget="workbench.omnibox"]').dataset.targetKind || '';
      })()`);
      assert.equal(afterEmptyBackspace, 'thread', 'Backspace on empty thread composer in Chat must not silently exit thread target');

      // @mention and / command popups work inside thread composer.
      const triggersOk = await evalJs<{ mentionPopup: boolean; slashPopup: boolean }>(cdp, `(async () => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const ta = om.querySelector('[data-part="input"]');
        ta.focus();
        ta.value = '@b';
        ta.setSelectionRange(2, 2);
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 80));
        const mentionPopup = Boolean(om.popupOpen);
        ta.value = '/quota';
        ta.setSelectionRange(6, 6);
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 80));
        const slashPopup = Boolean(om.popupOpen);
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        ta.value = '';
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        return { mentionPopup, slashPopup };
      })()`);
      assert.equal(triggersOk.mentionPopup, true, '@mention completion must still open in clean thread composer');
      assert.equal(triggersOk.slashPopup, true, '/ command completion must still open in clean thread composer');

      // Submit a reply from the clean mobile thread composer -> posts to threadA (NOT root chat) & header shows '1 reply'.
      const mobileReplyText = 'Clean mobile thread reply via task-6254 @builder';
      await evalJs(cdp, `(() => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const ta = om.querySelector('[data-part="input"]');
        ta.focus();
        ta.value = ${JSON.stringify(mobileReplyText)};
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        if (om.popupOpen) ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitFor(
        cdp,
        `document.querySelector('.swarm-thread')?.textContent.includes(${JSON.stringify(mobileReplyText)}) && document.querySelector('.swarm-thread-count')?.textContent === '1 reply'`,
        8_000,
        'mobile thread reply rendered and header updated to 1 reply',
      );
      const afterFirstReply = await evalJs<{ countText: string; countHidden: boolean; inRootFeed: boolean }>(cdp, `(() => {
        const countEl = document.querySelector('.swarm-thread-count');
        const rootFeed = document.querySelector('[data-widget="swarm.feed"]');
        return {
          countText: (countEl?.textContent || '').trim(),
          countHidden: !countEl || countEl.hidden || getComputedStyle(countEl).display === 'none',
          inRootFeed: Boolean(rootFeed && (rootFeed.textContent || '').includes(${JSON.stringify(mobileReplyText)})),
        };
      })()`);
      assert.equal(afterFirstReply.countText, '1 reply');
      assert.equal(afterFirstReply.countHidden, false, 'reply count must appear once replyCount >= 1');
      assert.equal(afterFirstReply.inRootFeed, false, 'thread reply must land in active thread, NOT root chat feed');

      // Switch to threadB (explicit human subject) -> header shows 'Release checklist' and hides '0 replies'.
      await evalJs(cdp, `window.__impWorkbench.openThread(${JSON.stringify(threadB)})`);
      await waitFor(
        cdp,
        `document.querySelector('.swarm-thread-title')?.textContent === 'Release checklist'`,
        6_000,
        'switching to threadB updates header to explicit human title',
      );
      const threadBMeas = await evalJs<{ titleText: string; countHidden: boolean; chipHidden: boolean }>(
        cdp,
        measureComposerAndHeader,
      );
      assert.equal(threadBMeas.titleText, 'Release checklist');
      assert.equal(threadBMeas.countHidden, true);
      assert.equal(threadBMeas.chipHidden, true);

      // Click thread header 'x' close button -> exits thread mode & restores root Chat placeholder + root draft.
      await evalJs(cdp, `document.querySelector('.swarm-thread .swarm-thread-close').click()`);
      await waitFor(
        cdp,
        `!window.__impWorkbench.params.peek().thread && window.__impWorkbench.inspect().target.kind === 'omni'`,
        6_000,
        'clicking thread header close button exits thread mode',
      );
      const afterClose = await evalJs<{ placeholder: string; draft: string; targetKind: string }>(cdp, `(() => {
        const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
        return {
          placeholder: ta?.placeholder || '',
          draft: ta?.value || '',
          targetKind: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKind || '',
        };
      })()`);
      assert.equal(afterClose.targetKind, 'omni');
      assert.ok(afterClose.placeholder.startsWith('Message'), `expected root Message placeholder, got ${JSON.stringify(afterClose.placeholder)}`);
      assert.equal(afterClose.draft, 'Root draft stays intact', 'closing thread via x must preserve root Chat draft');

      // Clear root draft so subsequent checks start clean.
      await evalJs(cdp, `(() => {
        const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
        ta.value = '';
        ta.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);

      // 3. Desktop 1440x900 split view (chat + thread open): chip-free single-line composer, 'Reply in thread…',
      //    sending lands in thread ('2 replies'), and header 'x' returns cleanly to root chat.
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
      await sleep(100);
      const desktopRoot = await evalJs<{ barHeight: number; taHeight: number }>(cdp, measureComposerAndHeader);
      await evalJs(cdp, `window.__impWorkbench.openThread(${JSON.stringify(threadA)})`);
      await waitFor(
        cdp,
        `document.querySelector('.swarm-thread[data-open="true"] .swarm-thread-count')?.textContent === '1 reply'`,
        6_000,
        'desktop split view opened threadA with 1 reply',
      );
      await sleep(120);
      const desktopOpen = await evalJs<{
        chipHidden: boolean;
        barWidth: number;
        barHeight: number;
        taWidth: number;
        taHeight: number;
        taRatio: number;
        placeholder: string;
        titleText: string;
        headerText: string;
        countText: string;
      }>(cdp, measureComposerAndHeader);
      assert.equal(desktopOpen.chipHidden, true, 'desktop 1440x900 split view must not render redundant Thread #id chip');
      assert.ok(desktopOpen.taRatio >= 0.7, `desktop textarea ratio must be >=0.7 (got ${desktopOpen.taRatio})`);
      assert.ok(Math.abs(desktopOpen.barHeight - desktopRoot.barHeight) <= 2, 'desktop thread composer must match root single-line height');
      assert.equal(desktopOpen.placeholder, 'Reply \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump');
      assert.equal(desktopOpen.titleText, 'Thread');
      assert.doesNotMatch(desktopOpen.headerText, /#\d+/);
      assert.equal(desktopOpen.countText, '1 reply');

      const desktopReplyText = 'Desktop split reply confirms thread targeting';
      await evalJs(cdp, `(() => {
        const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
        ta.focus();
        ta.value = ${JSON.stringify(desktopReplyText)};
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitFor(
        cdp,
        `document.querySelector('.swarm-thread-count')?.textContent === '2 replies'`,
        8_000,
        'desktop thread reply updated header count to 2 replies',
      );
      await evalJs(cdp, `document.querySelector('.swarm-thread .swarm-thread-close').click()`);
      await waitFor(
        cdp,
        `!window.__impWorkbench.params.peek().thread && document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]')?.placeholder.startsWith('Message')`,
        6_000,
        'desktop close button returned to root Chat composer',
      );
      assertZeroRuntimeErrors('Oracle #10 task-6254 thread composer & header');
    } finally {
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }).catch(() => {});
    }
  });

  it('Oracle #11 (task-6239): Chat & thread feeds hug composer top with compact gap (0 dead space, 0 clipping) across mobile/tablet/desktop, safe-area/VK, short/empty/long variable-height feeds & dynamic transitions', async () => {
    const cdp = chrome.cdp;
    chrome.resetErrors();
    const batch = async (baseUrl: string, ops: unknown[]): Promise<void> => {
      await commitOps(baseUrl, ops);
    };
    const setVp = async (w: number, h: number, mobile: boolean, dpr = 2): Promise<void> => {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: dpr, mobile });
      await sleep(80);
    };
    const waitFrames = async (n = 4): Promise<void> => {
      await evalJs(cdp, `new Promise((r) => { const step = (k) => k <= 0 ? r(true) : requestAnimationFrame(() => step(k - 1)); step(${n}); })`);
    };
    interface GapMeasurement {
      readonly gapToBar: number;
      readonly gapToOmnibox: number;
      readonly chipClearance: number | null;
      readonly lastBottom: number;
      readonly barTop: number;
      readonly omniboxTop: number;
      readonly logPadBottom: number;
      readonly localReserve: number;
      readonly shellReserve: number;
      readonly distBottom: number;
      readonly spacerBotH: number;
      readonly count: number;
      readonly scrollH: number;
      readonly clientH: number;
    }
    const measureGap = async (scopeSel: string): Promise<GapMeasurement> =>
      await evalJs<GapMeasurement>(
        cdp,
        `(() => {
          const scope = document.querySelector(${JSON.stringify(scopeSel)});
          if (!scope) throw new Error('missing scope ' + ${JSON.stringify(scopeSel)});
          const feed = scope.querySelector('imp-feed');
          const scroller = feed && feed.querySelector('imp-scroll');
          const log = feed && feed.querySelector('.imp-feed-log');
          const items = Array.from(log ? log.querySelectorAll('.imp-feed-item') : []);
          const last = items[items.length - 1];
          const bar = document.getElementById('pane-bottombar');
          const omni = document.querySelector('imp-omnibox .imp-omni-bar, imp-omnibox .imp-omnibox-bar, imp-omnibox');
          const shell = document.querySelector('imp-shell');
          if (!feed || !scroller || !log || !last || !bar || !omni || !shell) {
            throw new Error('missing chat DOM elements in ' + ${JSON.stringify(scopeSel)} + ': ' + JSON.stringify({
              feed: Boolean(feed), scroller: Boolean(scroller), log: Boolean(log), last: Boolean(last),
              bar: Boolean(bar), omni: Boolean(omni), shell: Boolean(shell),
            }));
          }
          const lr = last.getBoundingClientRect();
          const br = bar.getBoundingClientRect();
          const or = omni.getBoundingClientRect();
          const chips = Array.from(last.querySelectorAll('.swarm-chip, .swarm-aux-chip'));
          const chipBottom = chips.length ? Math.max(...chips.map((c) => c.getBoundingClientRect().bottom)) : null;
          const spBot = log.querySelectorAll('.imp-feed-spacer')[1];
          return {
            gapToBar: Math.round((br.top - lr.bottom) * 10) / 10,
            gapToOmnibox: Math.round((or.top - lr.bottom) * 10) / 10,
            chipClearance: chipBottom === null ? null : Math.round((br.top - chipBottom) * 10) / 10,
            lastBottom: Math.round(lr.bottom * 10) / 10,
            barTop: Math.round(br.top * 10) / 10,
            omniboxTop: Math.round(or.top * 10) / 10,
            logPadBottom: Math.round((parseFloat(getComputedStyle(log).paddingBottom) || 0) * 10) / 10,
            localReserve: Math.round((parseFloat(getComputedStyle(log).getPropertyValue('--imp-reserve-bottom')) || 0) * 10) / 10,
            shellReserve: Math.round((parseFloat(getComputedStyle(shell).getPropertyValue('--imp-reserve-bottom')) || 0) * 10) / 10,
            distBottom: Math.round(Math.max(0, scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop) * 10) / 10,
            spacerBotH: spBot ? Math.round(spBot.getBoundingClientRect().height * 10) / 10 : 0,
            count: items.length,
            scrollH: scroller.scrollHeight,
            clientH: scroller.clientHeight,
          };
        })()`,
      );
    const assertCompactGap = (m: GapMeasurement, label: string): void => {
      assert.ok(
        m.gapToBar >= 4 && m.gapToBar <= 24,
        `${label}: expected compact bottombar.top - lastMsg.bottom in [4, 24]px, got ${JSON.stringify(m)}`,
      );
      assert.ok(
        m.gapToOmnibox >= 4 && m.gapToOmnibox <= 24,
        `${label}: expected compact omnibox.top - lastMsg.bottom in [4, 24]px, got ${JSON.stringify(m)}`,
      );
      assert.equal(m.localReserve, 0, `${label}: local --imp-reserve-bottom must be 0px when docked bottombar is present`);
      assert.ok(m.shellReserve > 0, `${label}: shell root must keep viewport --imp-reserve-bottom`);
      assert.equal(m.spacerBotH, 0, `${label}: trailing virtualizer spacer must be 0px at tail`);
      assert.ok(m.distBottom <= 2, `${label}: scroller must sit at max scrollTop (dist=${m.distBottom}px)`);
      if (m.chipClearance !== null) {
        assert.ok(m.chipClearance >= 4, `${label}: attachment chip must not be clipped (${m.chipClearance}px)`);
      }
    };

    const feedSrv = await startImpUiServer(INITIAL_CONFIG_TOML, { includeTelemetryAlias: true });
    try {
      // 1. Empty store (0 messages) on mobile 443x862 & desktop 1440x900: clean empty state, 0 dead overflow.
      await setVp(443, 862, true);
      await navigateAndWaitReady(cdp, `${feedSrv.baseUrl}/`);
      await waitFrames(4);
      const emptyMob = await evalJs<{ hasState: boolean; emptyCenterY: number; barTop: number }>(
        cdp,
        `(() => {
          const st = document.querySelector('#pane-feed .swarm-feed-state');
          const bar = document.getElementById('pane-bottombar');
          const sr = st && !st.hidden ? st.getBoundingClientRect() : null;
          return {
            hasState: Boolean(sr && sr.height > 0),
            emptyCenterY: sr ? sr.top + sr.height / 2 : -1,
            barTop: bar.getBoundingClientRect().top,
          };
        })()`,
      );
      assert.equal(emptyMob.hasState, true, 'empty mobile chat renders calm empty state');
      assert.ok(emptyMob.emptyCenterY > 80 && emptyMob.emptyCenterY < emptyMob.barTop - 40, 'empty state stays centered above composer');

      // 2. Short feed (2 messages) on mobile 443x862 & desktop 1440x900: clean top-aligned layout, 0 clipping.
      const baseNow = Date.now() - 600_000;
      await batch(feedSrv.baseUrl, [
        { PutNode: { id: 'doc-chip-1', tags: ['knowledge'], body: { kind: 'doc', title: 'node-1797433230686-22', summary: 'Live verification note', format: 'markdown', body: '# ok', updated_at: baseNow } } },
        { PutNode: { id: 'short-1', tags: ['message'], body: { author: 'alice', role: 'user', seq: 1, created_at: baseNow, text: 'Quick check on short feed alignment.' } } },
        { PutNode: { id: 'short-2', tags: ['message'], body: { author: 'lead', role: 'lead', seq: 2, created_at: baseNow + 1000, text: 'Confirmed short feed lays out cleanly with aux://doc-chip-1.' } } },
      ]);
      await navigateAndWaitReady(cdp, `${feedSrv.baseUrl}/`);
      await waitFrames(4);
      for (const [w, h, mob] of [[443, 862, true], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        await waitFrames(3);
        const shortCheck = await evalJs<{ firstTop: number; lastBottom: number; barTop: number; localReserve: number }>(
          cdp,
          `(() => {
            const log = document.querySelector('#pane-feed .imp-feed-log');
            const items = Array.from(log.querySelectorAll('.imp-feed-item'));
            return {
              firstTop: items[0].getBoundingClientRect().top,
              lastBottom: items[items.length - 1].getBoundingClientRect().bottom,
              barTop: document.getElementById('pane-bottombar').getBoundingClientRect().top,
              localReserve: parseFloat(getComputedStyle(log).getPropertyValue('--imp-reserve-bottom')) || 0,
            };
          })()`,
        );
        assert.ok(shortCheck.firstTop < 120, `short feed ${w}x${h} starts near top (${shortCheck.firstTop}px), not floating mid-screen`);
        assert.ok(shortCheck.lastBottom < shortCheck.barTop - 4, `short feed ${w}x${h} never clips against composer`);
        assert.equal(shortCheck.localReserve, 0, `short feed ${w}x${h} local reserve is 0px`);
      }

      // 3. Long variable-height feed (120 multi-line + code block + aux:// attachment-chip messages,
      //    plus a 40-reply thread) mirroring post-125083 live :7700 node messages.
      const ops: unknown[] = [];
      const threadRootId = 'chat-msg-118';
      for (let i = 3; i <= 120; i++) {
        const id = `chat-msg-${String(i).padStart(3, '0')}`;
        const author = i % 3 === 0 ? 'alice' : i % 2 === 0 ? 'lead' : 'worker1';
        const role = author === 'alice' ? 'user' : author === 'lead' ? 'lead' : 'worker';
        const text =
          i % 4 === 0
            ? `Status checkpoint #${i} across mobile and desktop viewports:\n- Verified compositor draw budget and scroll pinning.\n\`\`\`ts\nconst gap = composerTop - lastMsgBottom;\n\`\`\`\nAttached artifact aux://doc-chip-1 for inspection.`
            : i === 120
              ? `I am **Impromptu** (\`imp\`), a local-first AI agent workspace.\n\n**What I am:**\n- A lightweight, scriptable CLI & web workbench for multi-agent coordination.\n- Built around a pure event kernel and composable UI widgets.\n\nReference artifact: aux://doc-chip-1`
              : `Multi-line variable-height message #${i} validating tail measurement convergence and compact composer seam across viewports (aux://doc-chip-1).`;
        ops.push({
          PutNode: {
            id,
            tags: ['message'],
            body: { author, role, seq: i, created_at: baseNow + i * 1000, text },
          },
        });
      }
      for (let r = 1; r <= 40; r++) {
        const rid = `thread-rep-${String(r).padStart(3, '0')}`;
        ops.push({
          PutNode: {
            id: rid,
            tags: ['message'],
            body: {
              author: r % 2 === 0 ? 'lead' : 'worker1',
              role: r % 2 === 0 ? 'lead' : 'worker',
              seq: 200 + r,
              created_at: baseNow + (200 + r) * 1000,
              text: `Thread reply #${r}: verifying variable-height reply stream hugs the composer with zero dead space and preserves chip aux://doc-chip-1 clearance.`,
            },
          },
        });
        ops.push({ PutEdge: { src: rid, dst: `node:${threadRootId}`, kind: 'reply_to' } });
      }
      for (let i = 0; i < ops.length; i += 60) {
        await batch(feedSrv.baseUrl, ops.slice(i, i + 60));
      }

      // 4. Cold load across 443x862 dark & light, 412x915, 390x844 (0px & 34px safe-area + VK open),
      //    tablet 900x800, and desktop 1440x900.
      const cases: ReadonlyArray<{ label: string; w: number; h: number; mob: boolean; dark: boolean; safeBottom?: number; kb?: number; shot?: string }> = [
        { label: 'mobile-443x862-dark', w: 443, h: 862, mob: true, dark: true, shot: process.env['IMP_6239_AFTER_PNG'] || '' },
        { label: 'mobile-443x862-light', w: 443, h: 862, mob: true, dark: false },
        { label: 'mobile-412x915-dark', w: 412, h: 915, mob: true, dark: true },
        { label: 'mobile-390x844-no-inset', w: 390, h: 844, mob: true, dark: true, safeBottom: 0 },
        { label: 'mobile-390x844-ios-chin', w: 390, h: 844, mob: true, dark: true, safeBottom: 34 },
        { label: 'mobile-390x844-vk-open', w: 390, h: 844, mob: true, dark: true, safeBottom: 34, kb: 280 },
        { label: 'tablet-900x800', w: 900, h: 800, mob: false, dark: true },
        { label: 'desktop-1440x900', w: 1440, h: 900, mob: false, dark: true },
      ];
      for (const c of cases) {
        await cdp.send('Emulation.setEmulatedMedia', {
          features: [{ name: 'prefers-color-scheme', value: c.dark ? 'dark' : 'light' }],
        });
        await setVp(c.w, c.h, c.mob);
        await navigateAndWaitReady(cdp, `${feedSrv.baseUrl}/`);
        await evalJs(
          cdp,
          `(() => {
            const r = document.documentElement;
            r.dataset.colorMode = ${JSON.stringify(c.dark ? 'dark' : 'light')};
            r.dataset.mode = ${JSON.stringify(c.dark ? 'dark' : 'light')};
            r.style.colorScheme = ${JSON.stringify(c.dark ? 'dark' : 'light')};
            r.dataset.theme = 'default';
            if (${c.safeBottom ?? 0} > 0) r.style.setProperty('--imp-inset-bottom', '${c.safeBottom ?? 0}px');
            else r.style.removeProperty('--imp-inset-bottom');
            if (${c.kb ?? 0} > 0) r.style.setProperty('--imp-inset-kb', '${c.kb ?? 0}px');
            else r.style.removeProperty('--imp-inset-kb');
            document.querySelector('imp-shell')?.measure();
          })()`,
        );
        await waitFrames(5);
        const m = await measureGap('#pane-feed');
        assertCompactGap(m, c.label);
        if (c.shot) {
          const cap = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data?: string };
          assert.ok(cap.data, 'expected PNG screenshot data');
          writeFileSync(c.shot, Buffer.from(cap.data, 'base64'));
        }
      }
      await evalJs(cdp, `document.documentElement.style.removeProperty('--imp-inset-bottom'); document.documentElement.style.removeProperty('--imp-inset-kb'); document.querySelector('imp-shell')?.measure();`);

      // 5. Dynamic transitions on mobile 443x862 dark:
      //    (a) composer multi-line auto-grow, (b) live message append (follow-bottom),
      //    (c) manual scroll-up -> unseen append -> jump-to-latest pill click,
      //    (d) manual scroll-to-bottom drag, (e) thread switch (mobile & desktop).
      await setVp(443, 862, true);
      await navigateAndWaitReady(cdp, `${feedSrv.baseUrl}/`);
      await evalJs(cdp, `document.documentElement.dataset.mode = 'dark'; document.querySelector('imp-shell')?.measure();`);
      await waitFrames(4);

      // (a) Composer auto-grow to 4 lines
      const beforeBarTop = (await measureGap('#pane-feed')).barTop;
      await evalJs(
        cdp,
        `(() => {
          const ta = document.querySelector('imp-omnibox [data-part="input"]');
          ta.value = 'Line 1\\nLine 2\\nLine 3\\nLine 4 expanding composer';
          ta.dispatchEvent(new Event('input', { bubbles: true }));
          document.querySelector('imp-shell')?.measure();
        })()`,
      );
      await waitFrames(5);
      const afterGrow = await measureGap('#pane-feed');
      assert.ok(afterGrow.barTop < beforeBarTop - 20, `composer grew upward (${beforeBarTop} -> ${afterGrow.barTop})`);
      assertCompactGap(afterGrow, 'mobile-443x862-composer-autogrow');
      await evalJs(
        cdp,
        `(() => {
          const ta = document.querySelector('imp-omnibox [data-part="input"]');
          ta.value = '';
          ta.dispatchEvent(new Event('input', { bubbles: true }));
          document.querySelector('imp-shell')?.measure();
        })()`,
      );
      await waitFrames(4);

      // (b) Live message append while tail-pinned
      await batch(feedSrv.baseUrl, [
        { PutNode: { id: 'chat-msg-121', tags: ['message'], body: { author: 'worker1', role: 'worker', seq: 121, created_at: Date.now(), text: 'Live appended multi-line message verifying follow-bottom gap stays compact.\nSecond line with aux://doc-chip-1.' } } },
      ]);
      await waitFor(cdp, `Boolean(document.querySelector('#pane-feed [data-key="chat-msg-121"]'))`, 6_000, 'live append msg-121');
      await waitFrames(4);
      assertCompactGap(await measureGap('#pane-feed'), 'mobile-443x862-live-append');

      // (c) Scroll up, append unseen message, verify jump-to-latest pill stays near composer (not 105px+ high), click pill
      await evalJs(
        cdp,
        `(() => {
          const sc = document.querySelector('#pane-feed imp-feed imp-scroll');
          sc.scrollTop = Math.max(0, sc.scrollTop - 600);
          sc.dispatchEvent(new Event('scroll'));
        })()`,
      );
      await waitFrames(3);
      await batch(feedSrv.baseUrl, [
        { PutNode: { id: 'chat-msg-122', tags: ['message'], body: { author: 'lead', role: 'lead', seq: 122, created_at: Date.now(), text: 'Unseen arrival triggering compact jump-to-latest pill (aux://doc-chip-1).' } } },
      ]);
      await waitFor(
        cdp,
        `(() => { const b = document.querySelector('#pane-feed .imp-feed-jump'); return Boolean(b && !b.hidden && b.getBoundingClientRect().height > 0); })()`,
        6_000,
        'jump-to-latest pill visible',
      );
      const pillGap = await evalJs<number>(
        cdp,
        `(() => {
          const b = document.querySelector('#pane-feed .imp-feed-jump').getBoundingClientRect();
          const bar = document.getElementById('pane-bottombar').getBoundingClientRect();
          return Math.round((bar.top - b.bottom) * 10) / 10;
        })()`,
      );
      assert.ok(pillGap >= 4 && pillGap <= 28, `jump-to-latest pill must sit compactly above composer, got ${pillGap}px`);
      await evalJs(cdp, `document.querySelector('#pane-feed .imp-feed-jump').click(); true`);
      await waitFrames(5);
      assertCompactGap(await measureGap('#pane-feed'), 'mobile-443x862-jump-pill');

      // (d) Manual scroll up and back down to max scrollTop
      await evalJs(
        cdp,
        `(() => {
          const sc = document.querySelector('#pane-feed imp-feed imp-scroll');
          sc.scrollTop = 200;
          sc.dispatchEvent(new Event('scroll'));
        })()`,
      );
      await waitFrames(3);
      await evalJs(
        cdp,
        `(() => {
          const sc = document.querySelector('#pane-feed imp-feed imp-scroll');
          sc.scrollTop = sc.scrollHeight;
          sc.dispatchEvent(new Event('scroll'));
        })()`,
      );
      await waitFrames(5);
      assertCompactGap(await measureGap('#pane-feed'), 'mobile-443x862-manual-scroll-bottom');

      // (e) Thread pane at desktop 1440x900, tablet 900x800, and mobile 443x862
      for (const [label, w, h, mob] of [
        ['thread-desktop-1440x900', 1440, 900, false],
        ['thread-tablet-900x800', 900, 800, false],
        ['thread-mobile-443x862', 443, 862, true],
      ] as const) {
        await setVp(w, h, mob);
        await navigateAndWaitReady(cdp, `${feedSrv.baseUrl}/?thread=${encodeURIComponent(threadRootId)}`);
        await waitFor(
          cdp,
          `document.querySelectorAll('[data-widget="swarm.thread"] .imp-feed-item').length >= 1`,
          8_000,
          `${label} replies mounted`,
        );
        await waitFrames(5);
        assertCompactGap(await measureGap('[data-widget="swarm.thread"]'), label);
      }

      assertZeroRuntimeErrors('Oracle #11 chat/thread composer seam');
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => {});
      await setVp(1440, 900, false).catch(() => {});
      await feedSrv.stop();
    }
  });

  it('Oracle #12 (task-6273): unified non-flanking navigation across phone (443x862), fold/tablet (600x800, 768x1024, 820x1180, 851x785, 900x800), and desktop (1024x768, 1280x800, 1440x900) across all views, RTL & keyboard roving', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width,
        height,
        deviceScaleFactor: mobile ? 2 : 1,
        mobile,
      });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
      await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))`);
    };

    const auditViewport = async (
      label: string,
      width: number,
      height: number,
      mobile: boolean,
      expectFeedHug = false,
    ): Promise<void> => {
      const m = await evalJs<{
        overflowX: number;
        railHidden: boolean;
        railRect: { left: number; right: number; top: number; bottom: number; width: number; height: number } | null;
        botRect: { left: number; right: number; top: number; bottom: number; width: number; height: number };
        mainRect: { left: number; right: number; top: number; bottom: number; width: number; height: number };
        omniRect: { left: number; right: number; top: number; bottom: number; width: number; height: number };
        omniBarHeight: number;
        botNavCount: number;
        topbarNavCount: number;
        btns: Array<{ id: string; left: number; right: number; top: number; bottom: number; width: number; height: number }>;
        navOrientation: string;
        feedGap: number | null;
        dir: string;
      }>(
        cdp,
        `(() => {
          const r = document.documentElement;
          const rail = document.getElementById('pane-rail');
          const main = document.getElementById('views');
          const bot = document.getElementById('pane-bottombar');
          const top = document.getElementById('pane-topbar');
          const nav = document.querySelector('[data-widget="workbench.nav"]');
          const omni = document.querySelector('[data-widget="workbench.omnibox"]');
          const omniBar = document.querySelector('imp-omnibox [data-part="bar"]');
          const toR = (el) => {
            const b = el.getBoundingClientRect();
            return { left: b.left, right: b.right, top: b.top, bottom: b.bottom, width: b.width, height: b.height };
          };
          const btns = nav
            ? [...nav.querySelectorAll('button[data-slot-id]')].map((b) => ({ id: b.dataset.slotId || '', ...toR(b) }))
            : [];
          let feedGap = null;
          const feedItems = [...document.querySelectorAll('#pane-feed .imp-feed-item')];
          if (feedItems.length > 0 && !document.getElementById('chat')?.hidden) {
            const last = feedItems[feedItems.length - 1].getBoundingClientRect();
            const br = bot.getBoundingClientRect();
            if (last.height > 0) feedGap = Math.round((br.top - last.bottom) * 10) / 10;
          }
          return {
            overflowX: r.scrollWidth - r.clientWidth,
            railHidden: !rail || rail.hidden,
            railRect: rail && !rail.hidden ? toR(rail) : null,
            botRect: toR(bot),
            mainRect: toR(main),
            omniRect: toR(omni),
            omniBarHeight: omniBar ? Math.round(omniBar.getBoundingClientRect().height * 10) / 10 : 0,
            botNavCount: bot.querySelectorAll('button[data-slot-id]').length,
            topbarNavCount: top ? top.querySelectorAll('button[data-slot-id]').length : 0,
            btns,
            navOrientation: nav?.dataset.orientation || '',
            feedGap,
            dir: getComputedStyle(r).direction,
          };
        })()`,
      );

      assert.ok(m.overflowX <= 1, `${label}: horizontal overflow ${m.overflowX}px`);
      assert.equal(m.topbarNavCount, 0, `${label}: topbar must have 0 global nav buttons (found ${m.topbarNavCount})`);
      assert.deepEqual(
        m.btns.map((b) => b.id),
        ['back', 'chat', 'models.quota_pill', 'swarm.agents_pet', 'feedback', 'settings'],
        `${label}: expected unified 6-item nav order`,
      );

      // Core invariant: nav items NEVER flank both left and right sides of the omnibox!
      const leftOfOmni = m.btns.filter((b) => b.right <= m.omniRect.left + 1).length;
      const rightOfOmni = m.btns.filter((b) => b.left >= m.omniRect.right - 1).length;
      assert.equal(
        leftOfOmni > 0 && rightOfOmni > 0,
        false,
        `${label}: nav buttons must NEVER flank both sides of omnibox (left=${leftOfOmni}, right=${rightOfOmni})`,
      );

      // Single-line compact omnibox (<= 52px) aligned cleanly inside main column with zero clipping.
      assert.ok(m.omniBarHeight > 28 && m.omniBarHeight <= 52, `${label}: omnibox bar height ${m.omniBarHeight}px must be <= 52px`);
      assert.ok(m.omniRect.left >= m.mainRect.left - 1, `${label}: omnibox left (${m.omniRect.left}) inside main (${m.mainRect.left})`);
      assert.ok(m.omniRect.right <= m.mainRect.right + 1, `${label}: omnibox right (${m.omniRect.right}) inside main (${m.mainRect.right})`);
      const omniCenter = (m.omniRect.left + m.omniRect.right) / 2;
      const mainCenter = (m.mainRect.left + m.mainRect.right) / 2;
      assert.ok(Math.abs(omniCenter - mainCenter) <= 2, `${label}: omnibox center (${omniCenter}) must align with main center (${mainCenter})`);

      // Zero overlap between nav buttons and omnibox, and zero clipping outside viewport.
      for (const b of m.btns) {
        assert.ok(b.left >= -0.5 && b.right <= width + 0.5 && b.top >= -0.5 && b.bottom <= height + 0.5, `${label}: btn ${b.id} clipped`);
        const overlapsOmni =
          b.left < m.omniRect.right - 0.5 &&
          b.right > m.omniRect.left + 0.5 &&
          b.top < m.omniRect.bottom - 0.5 &&
          b.bottom > m.omniRect.top + 0.5;
        assert.equal(overlapsOmni, false, `${label}: btn ${b.id} must not overlap omnibox`);
        if (mobile) {
          assert.ok(b.width >= 44 && b.height >= 44, `${label}: coarse-pointer btn ${b.id} must be >= 44x44px, got ${b.width}x${b.height}`);
        }
      }

      if (width < 600) {
        assert.equal(m.railHidden, true, `${label}: phone <600px hides vertical rail`);
        assert.equal(m.navOrientation, 'horizontal', `${label}: phone nav is horizontal`);
        assert.equal(m.botNavCount, 6, `${label}: phone nav lives in bottombar below omnibox`);
        for (let i = 0; i < m.btns.length; i++) {
          const b = m.btns[i]!;
          assert.ok(b.top >= m.omniRect.bottom - 1, `${label}: phone btn ${b.id} sits below omnibox`);
          assert.ok(Math.abs(b.top - m.btns[0]!.top) <= 1, `${label}: phone nav buttons share one row`);
          if (i > 0) {
            const gap = b.left - m.btns[i - 1]!.right;
            assert.ok(gap >= -1 && gap <= 8, `${label}: phone nav buttons form one contiguous row (gap=${gap}px)`);
          }
        }
      } else {
        assert.equal(m.railHidden, false, `${label}: >=600px shows unified vertical rail`);
        assert.ok(m.railRect && m.railRect.width >= 44 && m.railRect.width <= 72, `${label}: rail width ${m.railRect?.width}px`);
        assert.equal(m.navOrientation, 'vertical', `${label}: >=600px nav is vertical`);
        assert.equal(m.botNavCount, 0, `${label}: >=600px bottombar has zero nav buttons`);
        if (m.dir === 'rtl') {
          assert.ok(m.railRect.left >= m.mainRect.right - 1, `${label}: RTL rail sits on physical right edge`);
          assert.ok(m.botRect.right <= m.railRect.left + 1, `${label}: RTL bottombar stays clear of rail`);
        } else {
          assert.ok(m.railRect.right <= m.mainRect.left + 1, `${label}: LTR rail sits on physical left edge`);
          assert.ok(m.botRect.left >= m.railRect.right - 1, `${label}: LTR bottombar stays clear of rail`);
        }
        for (let i = 0; i < m.btns.length; i++) {
          const b = m.btns[i]!;
          assert.ok(Math.abs(b.left - m.btns[0]!.left) <= 1, `${label}: rail buttons share one vertical column`);
          if (i > 0) {
            const gap = b.top - m.btns[i - 1]!.bottom;
            assert.ok(gap >= 0 && gap <= 16, `${label}: rail buttons form one contiguous cluster (gap=${gap}px)`);
          }
        }
      }

      if (expectFeedHug && m.feedGap !== null) {
        assert.ok(m.feedGap >= -1 && m.feedGap <= 28, `${label}: last chat message must hug top of composer (gap=${m.feedGap}px)`);
      }
    };

    try {
      // (a) Smooth transition sweep across phone -> narrow fold -> tablet -> Pixel Fold -> desktop -> back to phone.
      await setVp(443, 862, true);
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
      const sweep: ReadonlyArray<readonly [string, number, number, boolean]> = [
        ['sweep-360x800', 360, 800, true],
        ['sweep-443x862', 443, 862, true],
        ['sweep-600x800', 600, 800, true],
        ['sweep-768x1024', 768, 1024, true],
        ['sweep-820x1180', 820, 1180, true],
        ['sweep-851x785', 851, 785, true],
        ['sweep-851x488', 851, 488, true],
        ['sweep-900x800', 900, 800, true],
        ['sweep-1024x768', 1024, 768, false],
        ['sweep-1280x800', 1280, 800, false],
        ['sweep-1440x900', 1440, 900, false],
        ['sweep-return-443x862', 443, 862, true],
      ];
      for (const [label, w, h, mob] of sweep) {
        await setVp(w, h, mob);
        await auditViewport(label, w, h, mob, true);
      }

      // (b) Matrix across all primary views (Chat, Chat+Thread, Quota, Guardrails, Agents, Settings) x key viewports.
      const viewRoutes: ReadonlyArray<readonly [string, string]> = [
        ['chat', '/'],
        ['chat-thread', `/?thread=${encodeURIComponent(seeded.rootThreadId)}`],
        ['quota', '/?view=quota&tab=models'],
        ['guardrails', '/?view=guardrails'],
        ['agents', '/?view=agents'],
        ['settings', '/?view=settings'],
      ];
      const keyViewports: ReadonlyArray<readonly [string, number, number, boolean]> = [
        ['phone-443x862', 443, 862, true],
        ['tablet-768x1024', 768, 1024, true],
        ['fold-851x785', 851, 785, true],
        ['compact-1024x768', 1024, 768, false],
        ['desktop-1440x900', 1440, 900, false],
      ];
      for (const [vName, route] of viewRoutes) {
        await navigateAndWaitReady(cdp, `${srv.baseUrl}${route}`);
        for (const [vpName, w, h, mob] of keyViewports) {
          await setVp(w, h, mob);
          await auditViewport(`${vName}@${vpName}`, w, h, mob, vName === 'chat');
        }
      }

      // (c) RTL layout & vertical keyboard roving (ArrowDown / ArrowUp / End / Home) at 851x785!
      await setVp(851, 785, true);
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
      await evalJs(cdp, `document.documentElement.dir = 'rtl'; new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))`);
      await auditViewport('rtl-fold-851x785', 851, 785, true, true);
      await evalJs(cdp, `document.documentElement.dir = 'ltr'; new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))`);

      const roving = await evalJs<{ afterDown: string; afterEnd: string; afterUp: string; afterHome: string }>(
        cdp,
        `(() => {
          const chatBtn = document.getElementById('imp-wb-btn-chat');
          chatBtn.focus();
          const press = (key) => {
            document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
            return document.activeElement?.dataset?.slotId || '';
          };
          const afterDown = press('ArrowDown');
          const afterEnd = press('End');
          const afterUp = press('ArrowUp');
          const afterHome = press('Home');
          return { afterDown, afterEnd, afterUp, afterHome };
        })()`,
      );
      assert.equal(roving.afterDown, 'models.quota_pill', 'vertical rail ArrowDown advances Chat -> Quota');
      assert.equal(roving.afterEnd, 'settings', 'vertical rail End jumps to Settings');
      assert.equal(roving.afterUp, 'feedback', 'vertical rail ArrowUp moves Settings -> Feedback');
      assert.equal(roving.afterHome, 'chat', 'vertical rail Home jumps to first enabled button (Chat at root)');

      // (d) Active state (`aria-current="page"`) & live 599 <-> 600px DOM identity + omnibox focus preservation.
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota&focus=slot:stale`);
      const activeQuota = await evalJs<string[]>(
        cdp,
        `[...document.querySelectorAll('[data-widget="workbench.nav"] button[aria-current="page"]')].map((b) => b.dataset.slotId || '')`,
      );
      assert.deepEqual(activeQuota, ['models.quota_pill'], 'opening ?view=quota highlights Quota only');
      await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="models.quota_pill"]').click()`);
      await waitFor(cdp, `!location.search.includes('focus=')`, 3_000, 'Quota re-click clears focus=');

      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents`);
      const activeAgents = await evalJs<string[]>(
        cdp,
        `[...document.querySelectorAll('[data-widget="workbench.nav"] button[aria-current="page"]')].map((b) => b.dataset.slotId || '')`,
      );
      assert.deepEqual(activeAgents, ['swarm.agents_pet'], 'opening ?view=agents highlights Agents only');

      const resizeCheck = await evalJs<{ preservedQuota: boolean; preservedAgents: boolean; focusPreserved: boolean }>(
        cdp,
        `(async () => {
          const q = document.querySelector('[data-widget="workbench.nav"] imp-models-quota-pill');
          const a = document.querySelector('[data-widget="workbench.nav"] .swarm-agents-pet');
          const ed = document.querySelector('imp-omnibox [contenteditable="true"], imp-omnibox textarea, imp-omnibox input');
          ed?.focus();
          window.__qRef = q;
          window.__aRef = a;
          window.__edRef = ed;
          return { preservedQuota: Boolean(q), preservedAgents: Boolean(a), focusPreserved: document.activeElement === ed };
        })()`,
      );
      assert.equal(resizeCheck.preservedQuota && resizeCheck.preservedAgents, true, 'live quota & agents mounted before resize');
      await setVp(599, 800, true);
      await setVp(600, 800, true);
      const afterResize = await evalJs<{ preservedQuota: boolean; preservedAgents: boolean; focusPreserved: boolean }>(
        cdp,
        `({
          preservedQuota: document.querySelector('[data-widget="workbench.nav"] imp-models-quota-pill') === window.__qRef,
          preservedAgents: document.querySelector('[data-widget="workbench.nav"] .swarm-agents-pet') === window.__aRef,
          focusPreserved: document.activeElement === window.__edRef,
        })`,
      );
      assert.equal(afterResize.preservedQuota, true, '599 <-> 600px preserves live quota dial DOM node');
      assert.equal(afterResize.preservedAgents, true, '599 <-> 600px preserves live agents cat DOM node');
      assert.equal(afterResize.focusPreserved, true, '599 <-> 600px preserves omnibox focus');

      assertZeroRuntimeErrors('Oracle #12 unified tablet/fold navigation');
    } finally {
      await evalJs(cdp, `document.documentElement.dir = 'ltr'; true`).catch(() => {});
      await setVp(1440, 900, false).catch(() => {});
    }
  });
});
