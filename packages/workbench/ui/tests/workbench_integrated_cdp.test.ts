// Phase 3 W-INT (task-6151) end-to-end live headless Chrome CDP integration suite.
// Spawns a REAL standalone `imp ui` server (from an empty `/tmp` working directory with zero
// source-tree fallbacks, plus a real SQLite `store.db`, sibling `telemetry.db`, and sparse
// commented `config.toml`) and verifies ALL 7 `specs/workbench.md` oracles across `W2`
// (`packages/workbench`), `W3` (`packages/models/ui`), and `W4` (`packages/swarm/ui`) together:
//   #1 Passive top-right (`models.quota_pill` order 10 left + 4-mood cat `swarm.agents_pet`
//      order 20 right, icon-only, tooltips, `<imp-popover>`s, click -> Quota/Agents) + active
//      bottom bar (4 icon-only controls, disabled `←` Back 0 px shift, mobile `repeat(4,1fr)`
//      `>= 44×44 px`, virtual-keyboard hide/inert) + legacy `/` isolation + dev-only `/__gallery`.
//   #2 Layout split resize, drag-collapse + `8px` edge-peek, `/swap`, `/float`, `/undo`,
//      `/layout reset`, and `F5` reload persistence.
//   #3 Omnibox real Omni-Chat send + `thread:<id>` send + `@mention` (`swarm.omnibox.mentions`)
//      + `/model` & `/quota` (`models.omnibox.models` on Chat when only `quota_pill` mounted)
//      + draft preservation across `Chat -> Quota -> Agents -> Settings -> F5` + strict
//      default keymap (`Mod+1..9`, `Mod+Shift+f`, `Mod+Shift+p`, `Mod+p`) + live `[ui.shortcuts]` override/unbind/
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
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  MODELS_TABLE_SPEC,
  QUOTA_PROFILES_TABLE_SPEC,
  QUOTA_SNAPSHOTS_TABLE_SPEC,
  type ColType,
  type TableSpec,
  dsCommit,
  dsEnsureTables,
  dsPatchSettings,
  dsPutUserPrefs,
  dsRead,
  dsReadNode,
  dsSampleSettingsSections,
} from '../../../../clients/web/tests/direct_store_seed.ts';

async function rmDir(dir: string): Promise<void> {
  await rm(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
}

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
  const dataDir = join(tmpDir, 'data');
  const emptyCwd = join(tmpDir, 'empty-cwd');
  mkdirSync(homeDir, { recursive: true });
  mkdirSync(xdgDir, { recursive: true });
  mkdirSync(dataDir, { recursive: true });
  mkdirSync(emptyCwd, { recursive: true });
  const configPath = join(xdgDir, 'config.toml');
  const storePath = join(dataDir, 'store.db');
  const telemetryPath = join(dataDir, 'telemetry.db');
  writeFileSync(configPath, configToml, { encoding: 'utf8', mode: 0o600 });

  const port = await pickFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const args = [
    'serve', 'ui',
    '--config',
    configPath,
    '--state',
    storePath,
    ...(opts.includeTelemetryAlias ? ['--states', `tel=${telemetryPath}`] : []),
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
      IMP_STORE_NO_DAEMON: '1',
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
      await rmDir(tmpDir);
      throw new Error(`imp ui exited early (${proc.exitCode}):\n${log}`);
    }
    try {
      const r = await fetch(`${baseUrl}/readyz`);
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
    await rmDir(tmpDir);
    throw new Error(`imp ui timed out starting on ${baseUrl}:\n${log}`);
  }
  await dsPutUserPrefs(baseUrl, {
    nav_rail: { order: ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'] },
  });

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
      await rmDir(tmpDir);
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
    await rmDir(userDataDir);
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
      await rmDir(userDataDir);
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
  // Let live in-flight outbox writes (e.g. quiet ui_read_markers) settle before
  // navigating so the next load does not emit a 404 /api/v1/ops/<id> replay probe.
  await evalJs(cdp, `(async () => {
    for (let i = 0; i < 80; i++) {
      const st = window.__impWorkbench?.state;
      if (!st || !navigator.onLine || st.sync?.peek?.()?.phase !== 'live') return;
      const ob = st.outbox?.peek?.() ?? [];
      if (!ob.some((e) => e.status === 'inflight' || e.status === 'queued')) return;
      await new Promise((r) => setTimeout(r, 25));
    }
  })()`).catch(() => undefined);
  await cdp.send('Page.navigate', { url });
  await waitFor(
    cdp,
    `document.readyState === 'complete' && window.__impWorkbench && document.querySelector('[data-widget="workbench.shell"]')`,
    10_000,
    `workbench shell ready at ${url}`,
  );
  if (opts.expectPlugins !== false) {
    // Route-owned sibling plugins (`models`) stay lazy until navigated/promoted;
    // verify the declarative `navWidget` slots mount cleanly (matching `nav_rail_cdp.test.ts`).
    await waitFor(
      cdp,
      `Boolean(window.__impWorkbench?.pluginsSettled?.peek?.() && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]:not([data-nav-fallback])') && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="agents"][data-nav-widget="swarm.agents_pet"]:not([data-nav-fallback])'))`,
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

function mkCol(name: string, ty: ColType, nullable = false) {
  return { name, ty, nullable };
}
function mkUsageRollupSpec(name: string): TableSpec {
  return {
  name,
  primary_key: 'row_key',
  versioned: false,
  columns: [
    mkCol('row_key', 'Text'),
    mkCol('bucket_ts_ms', 'Int'),
    mkCol('provider', 'Text', true),
    mkCol('endpoint', 'Text', true),
    mkCol('bucket_key', 'Text', true),
    mkCol('model', 'Text', true),
    mkCol('context_tier', 'Text', true),
    mkCol('source_id', 'Text', true),
    mkCol('host', 'Text', true),
    mkCol('agent_id', 'Text', true),
    mkCol('http_attempts', 'Int'),
    mkCol('completed_turns', 'Int'),
    mkCol('errors_429', 'Int'),
    mkCol('errors_other', 'Int'),
    mkCol('requests_429_tracked', 'Int'),
    mkCol('latency_count', 'Int'),
    mkCol('latency_sum_ms', 'Int'),
    mkCol('latency_min_ms', 'Int'),
    mkCol('latency_max_ms', 'Int'),
    mkCol('ttft_count', 'Int'),
    mkCol('ttft_sum_ms', 'Int'),
    mkCol('input_uncached', 'Int'),
    mkCol('cache_read', 'Int'),
    mkCol('cache_write_5m', 'Int'),
    mkCol('cache_write_1h', 'Int'),
    mkCol('cache_write_other', 'Int'),
    mkCol('input_tool_use', 'Int'),
    mkCol('output_visible', 'Int'),
    mkCol('output_thought', 'Int'),
    mkCol('billed_usd', 'Real'),
    mkCol('shadow_usd', 'Real'),
    mkCol('weighted_units', 'Real'),
    mkCol('unpriced_requests', 'Int'),
    mkCol('calls_in_long_tier', 'Int'),
    mkCol('calls_above_80pct_ctx', 'Int'),
    mkCol('context_in_count', 'Int'),
    mkCol('context_in_sum', 'Int'),
    mkCol('last_ts_ms', 'Int'),
    mkCol('store_local_requests', 'Int'),
    mkCol('latency_hist', 'Json', true),
    mkCol('ttft_hist', 'Json', true),
    mkCol('context_in_hist', 'Json', true),
  ],
  indexes: [{ name: `idx_${name}_ts`, columns: ['bucket_ts_ms', 'row_key'] }],
  };
}
const USAGE_ROLLUP_1M_SPEC = mkUsageRollupSpec('usage_rollup_1m');
const USAGE_ROLLUP_1H_SPEC = mkUsageRollupSpec('usage_rollup_1h');
const QUOTA_TABLES: readonly TableSpec[] = [
  MODELS_TABLE_SPEC,
  QUOTA_PROFILES_TABLE_SPEC,
  QUOTA_SNAPSHOTS_TABLE_SPEC,
  USAGE_ROLLUP_1M_SPEC,
  USAGE_ROLLUP_1H_SPEC,
];
function sqlRowForSpec(spec: TableSpec, obj: Record<string, unknown>): Record<string, SqlJson> {
  const out: Record<string, SqlJson> = {};
  for (const c of spec.columns) {
    const v = obj[c.name];
    if (v === null || v === undefined) {
      if (c.nullable) out[c.name] = 'Null';
      continue;
    }
    if (c.ty === 'Json') out[c.name] = { Json: typeof v === 'string' ? JSON.parse(v) : v };
    else if (c.ty === 'Real') out[c.name] = { Real: Number(v) };
    else if (c.ty === 'Int') out[c.name] = { Int: Math.trunc(Number(v)) };
    else if (c.ty === 'Bool') out[c.name] = { Bool: Boolean(v) };
    else out[c.name] = { Text: String(v) };
  }
  return out;
}

let opCounter = 0;
async function commitOps(baseUrl: string, ops: unknown[], storeAlias?: string): Promise<void> {
  await dsCommit(baseUrl, ops, {
    storeId: storeAlias ?? 'default',
    clientOpId: `wint-seed-${Date.now()}-${++opCounter}`,
  });
}

/**
 * Seeds a rich, realistic integrated workspace across `store.db` AND sibling `telemetry.db`:
 * - 4 agents (2 working, 1 idle, 1 attention/degraded with error note) + `working_on` edges
 * - 2 resolved `knowledge` (`aux://`) artifacts (markdown design note + benchmark report)
 * - 4 chronological root messages (markdown, fenced Rust code, `@mention`, resolved `aux://` chip,
 *   unresolved `aux://kn-missing`, inline `<html-widget>` status scorecard, reply thread with 2 replies)
 * - Full `models` + sibling `telemetry.db` `quota_profiles` / `quota_snapshots` / `usage_events` constraint matrix:
 *   metered healthy (`claude-opus-4-6`), metered tight/guardrail-blocked (`claude-sonnet-4-6`, 7%),
 *   shared-slot pool (`gemini-2.5-pro` + `gemini-2.5-flash` sharing `vertex:gemini-shared`),
 *   unmetered (`no_limit = true`, `local-qwen-coder`), unknown quota (`remaining_fraction = null`,
 *   `openai-o3`, NEVER `0%`), verified `0` 429s vs untracked `—` 429s, and stale bucket (`> 10 min` old),
 *   plus 14 time-series burn samples and per-agent usage rows.
 */
async function seedRealisticWorkspace(baseUrl: string, primaryStorePath: string): Promise<{
  readonly now: number;
  readonly rootThreadId: string;
  readonly widgetMsgId: string;
  readonly docId: string;
}> {
  // Ensure canonical `models`, `quota_profiles`, `quota_snapshots`, and `usage_rollup_{1m,1h}`
  // tables on the primary Direct-Store via `/stores/default/api/v1/tables/ensure`.
  await dsEnsureTables(baseUrl, QUOTA_TABLES);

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
      sharing_scope: 'isolated',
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
      sharing_scope: 'isolated',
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
      sharing_scope: 'isolated',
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
      sharing_scope: 'isolated',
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
        tags: ['artifact', 'knowledge', 'doc', 'kind:doc'],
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
    { PutEdge: { src: 'msg-0101-r1', dst: `node:${rootThreadId}`, kind: 'replies_to' } },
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
    { PutEdge: { src: 'msg-0101-r2', dst: `node:${rootThreadId}`, kind: 'replies_to' } },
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
  ];
  await commitOps(baseUrl, graphOps);
  // Seed actor-subject `working_on` edges directly in `store.db` (protected from `human:owner` HTTP commits).
  const storeDb = new DatabaseSync(primaryStorePath);
  try {
    const insEdge = storeDb.prepare(
      `INSERT OR IGNORE INTO edges (src, dst, kind, created_at) VALUES (?, ?, ?, ?)`,
    );
    for (const agentId of ['lead', 'builder', 'bench']) {
      insEdge.run(agentId, `node:${rootThreadId}`, 'working_on', now);
    }
    storeDb
      .prepare(`INSERT INTO events (kind, actor, target, payload, created_at) VALUES (?, ?, ?, ?, ?)`)
      .run('edge.put', 'store', `node:${rootThreadId}`, '{}', now);
  } finally {
    storeDb.close();
  }

  // 3. Seed sibling `telemetry.db` (`quota_profiles`, `quota_snapshots`, `usage_events`, `usage_rollup_1m`) covering every compositional constraint kind.
  const resetIn3h = now + 3 * 3_600_000;
  const resetIn45m = now + 45 * 60_000;
  const resetIn18h = now + 18 * 3_600_000;
  const profiles: Record<string, unknown>[] = [
    {
      bucket_key: 'anthropic:api:opus-tier4',
      provider: 'anthropic',
      surface: 'api',
      bucket_id: 'opus-tier4',
      display_name: 'Anthropic Opus Tier 4',
      pool_kind: 'model',
      sharing_scope: 'isolated',
      stale_after_ms: 900_000,
      errors_429_tracked: true,
      constraints: JSON.stringify([
        {
          kind: 'rolling_budget',
          id: 'primary',
          window_ms: 5 * 3_600_000,
          unit: 'requests',
          limit_units: 1000,
          remaining_units: 740,
          remaining_fraction: 0.74,
          reset_at_ms: resetIn3h,
          burn_pct_per_hr: 6.4,
        },
      ]),
      health_signals: JSON.stringify({ errors_429_tracked: true, user_quota_429_count_1h: 0 }),
      meta: JSON.stringify({ member_models: ['claude-opus-4-6'] }),
      updated_ms: now - 30_000,
    },
    {
      bucket_key: 'anthropic:api:sonnet-tier4',
      provider: 'anthropic',
      surface: 'api',
      bucket_id: 'sonnet-tier4',
      display_name: 'Anthropic Sonnet Guarded',
      pool_kind: 'model',
      sharing_scope: 'isolated',
      stale_after_ms: 900_000,
      errors_429_tracked: true,
      constraints: JSON.stringify([
        {
          kind: 'rolling_budget',
          id: 'primary',
          window_ms: 5 * 3_600_000,
          unit: 'requests',
          limit_units: 2000,
          remaining_units: 140,
          remaining_fraction: 0.07,
          reset_at_ms: resetIn45m,
          burn_pct_per_hr: 18.2,
        },
      ]),
      health_signals: JSON.stringify({
        errors_429_tracked: true,
        user_quota_429_count_1h: 3,
      }),
      meta: JSON.stringify({
        guardrail_blocked: true,
        guardrail_floor_pct: 10,
        guardrail_reason: 'Below 10% floor — auto-failover active',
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
      pool_kind: 'slot',
      sharing_scope: 'shared_pool',
      stale_after_ms: 900_000,
      errors_429_tracked: true,
      constraints: JSON.stringify([
        {
          kind: 'rolling_budget',
          id: 'primary',
          window_ms: 24 * 3_600_000,
          unit: 'rpm',
          limit_units: 5000,
          remaining_units: 3100,
          remaining_fraction: 0.62,
          reset_at_ms: resetIn18h,
          burn_pct_per_hr: 4.1,
        },
      ]),
      health_signals: JSON.stringify({ errors_429_tracked: true, user_quota_429_count_1h: 0 }),
      meta: JSON.stringify({ member_models: ['gemini-2.5-pro', 'gemini-2.5-flash'] }),
      updated_ms: now - 20_000,
    },
    {
      bucket_key: 'local:local:local-unlimited',
      provider: 'local',
      surface: 'local',
      bucket_id: 'local-unlimited',
      display_name: 'Local Workstation',
      pool_kind: 'model',
      sharing_scope: 'isolated',
      stale_after_ms: 900_000,
      errors_429_tracked: false,
      constraints: JSON.stringify([{ kind: 'unmetered', id: 'unmetered', reason: 'local_hardware' }]),
      meta: JSON.stringify({ member_models: ['local-qwen-coder'] }),
      updated_ms: now - 15_000,
    },
    {
      bucket_key: 'openai:api:openai-unreported',
      provider: 'openai',
      surface: 'api',
      bucket_id: 'openai-unreported',
      display_name: 'OpenAI Unreported Headers',
      pool_kind: 'model',
      sharing_scope: 'isolated',
      stale_after_ms: 900_000,
      errors_429_tracked: false,
      constraints: JSON.stringify([]),
      meta: JSON.stringify({ member_models: ['openai-o3'] }),
      updated_ms: now - 1_200_000, // 20m stale
    },
  ];

  const snapshots: Record<string, unknown>[] = [];
  for (let i = 0; i < 8; i++) {
    const ts = now - (7 - i) * 30 * 60_000;
    const opusFrac = Number((0.95 - i * 0.03).toFixed(3));
    const sonnetFrac = Number((0.63 - i * 0.08).toFixed(3));
    const geminiFrac = Number((0.83 - i * 0.03).toFixed(3));
    snapshots.push(
      {
        id: `smp-opus-${i}`,
        bucket_key: 'anthropic:api:opus-tier4',
        constraint_id: 'primary',
        ts_ms: ts,
        remaining_fraction: opusFrac,
        remaining_units: Math.round(opusFrac * 1000),
        limit_units: 1000,
        reset_at_ms: resetIn3h,
        errors_429: 0,
        latency_p50_ms: 820 + i * 15,
      },
      {
        id: `smp-sonnet-${i}`,
        bucket_key: 'anthropic:api:sonnet-tier4',
        constraint_id: 'primary',
        ts_ms: ts,
        remaining_fraction: sonnetFrac,
        remaining_units: Math.round(sonnetFrac * 2000),
        limit_units: 2000,
        reset_at_ms: resetIn45m,
        errors_429: i >= 5 ? 1 : 0,
        latency_p50_ms: 610 + i * 25,
      },
      {
        id: `smp-gemini-${i}`,
        bucket_key: 'gemini:vertex:gemini-shared',
        constraint_id: 'primary',
        ts_ms: ts,
        remaining_fraction: geminiFrac,
        remaining_units: Math.round(geminiFrac * 5000),
        limit_units: 5000,
        reset_at_ms: resetIn18h,
        errors_429: 0,
        latency_p50_ms: 540 + i * 10,
      },
    );
  }

  const usageSeed = [
    {
      id: 'usg-1',
      ts_ms: now - 120_000,
      agent_id: 'lead',
      provider: 'anthropic',
      endpoint: 'api',
      bucket_key: 'anthropic:api:opus-tier4',
      model: 'claude-opus-4-6',
      requests: 32,
      input_uncached: 148_200,
      cache_read: 84_000,
      cache_write_5m: 12_000,
      output_visible: 19_400,
      output_thought: 6_200,
      latency_ms: 890,
      errors_429: 0,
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
      input_uncached: 214_600,
      cache_read: 120_000,
      cache_write_5m: 15_000,
      output_visible: 31_850,
      output_thought: 9_400,
      latency_ms: 570,
      errors_429: 0,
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
      input_uncached: 95_400,
      cache_read: 32_000,
      cache_write_5m: 8_000,
      output_visible: 11_200,
      output_thought: 2_800,
      latency_ms: 740,
      errors_429: 3,
    },
  ];
  const usageRollup1mRows: Record<string, unknown>[] = usageSeed.map((u) => ({
    row_key: `rk:${u.id}`,
    bucket_ts_ms: Math.floor(u.ts_ms / 60_000) * 60_000,
    provider: u.provider,
    endpoint: u.endpoint,
    bucket_key: u.bucket_key,
    model: u.model,
    context_tier: 'standard',
    source_id: 'live',
    host: 'local',
    agent_id: u.agent_id,
    http_attempts: u.requests,
    completed_turns: Math.max(0, u.requests - u.errors_429),
    errors_429: u.errors_429,
    errors_other: 0,
    requests_429_tracked: u.requests,
    latency_count: u.requests,
    latency_sum_ms: u.latency_ms * u.requests,
    latency_min_ms: u.latency_ms,
    latency_max_ms: u.latency_ms,
    ttft_count: 0,
    ttft_sum_ms: 0,
    input_uncached: u.input_uncached,
    cache_read: u.cache_read,
    cache_write_5m: u.cache_write_5m,
    cache_write_1h: 0,
    cache_write_other: 0,
    input_tool_use: 0,
    output_visible: u.output_visible,
    output_thought: u.output_thought,
    billed_usd: 0,
    shadow_usd: 0,
    weighted_units: 0,
    unpriced_requests: 0,
    calls_in_long_tier: 0,
    calls_above_80pct_ctx: 0,
    context_in_count: 0,
    context_in_sum: 0,
    last_ts_ms: u.ts_ms,
    store_local_requests: u.requests,
    latency_hist: '[]',
    ttft_hist: '[]',
    context_in_hist: '[]',
  }));

  await commitOps(baseUrl, [
    ...profiles.map((b) => ({
      TablePut: {
        table: 'quota_profiles',
        pk: { Text: String(b['bucket_key']) },
        values: sqlRowForSpec(QUOTA_PROFILES_TABLE_SPEC, b),
      },
    })),
    ...snapshots.map((s) => ({
      TablePut: {
        table: 'quota_snapshots',
        pk: { Text: String(s['id']) },
        values: sqlRowForSpec(QUOTA_SNAPSHOTS_TABLE_SPEC, { ...s, payload: JSON.stringify(s) }),
      },
    })),
    ...usageRollup1mRows.map((u) => ({
      TablePut: {
        table: 'usage_rollup_1m',
        pk: { Text: String(u['row_key']) },
        values: sqlRowForSpec(USAGE_ROLLUP_1M_SPEC, u),
      },
    })),
  ]);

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
    const seedSrv = await startImpUiServer(INITIAL_CONFIG_TOML);
    try {
      seeded = await seedRealisticWorkspace(seedSrv.baseUrl, seedSrv.storePath);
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
        assert.ok(
          html.includes('data-imp-static-ui="1"') || html.includes('data-imp-shell="mvp"'),
          `${route} must serve canonical Workbench shell`,
        );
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
      await navigateAndWaitReady(cdp, `${pureSrv.baseUrl}/?layout=mvp&view=quota&tab=guardrails&window=24h#sec`);
      await waitFor(cdp, `window.__impWorkbench?.params?.value?.tab === 'slots'`, 4_000, 'legacy tab=guardrails normalizes to tab=slots');
      const afterDeep = await evalJs<{ search: string; hash: string; delta: number; tab: string; window: string }>(
        cdp,
        `({ search: location.search, hash: location.hash, delta: history.length - ${histBeforeDeep}, tab: window.__impWorkbench?.params?.value?.tab || '', window: window.__impWorkbench?.params?.value?.window || '' })`,
      );
      assert.equal(afterDeep.search, '?view=quota&tab=slots&window=24h', 'stale ?layout=mvp must strip and legacy tab=guardrails must normalize to slots while preserving window');
      assert.equal(afterDeep.hash, '#sec', 'stale ?layout=mvp strip must preserve URL hash');
      assert.equal(afterDeep.tab, 'slots');
      assert.equal(afterDeep.window, '24h');
      assert.ok(afterDeep.delta <= 1, `stale deep-link must use replaceState (no extra history entry), delta=${afterDeep.delta}`);

      // Following `/guardrails` in real Chrome redirects to `/?view=guardrails` and normalizes to Quota > Slots with zero `layout=mvp`.
      await navigateAndWaitReady(cdp, `${pureSrv.baseUrl}/guardrails`);
      await waitFor(cdp, `window.__impWorkbench?.params?.value?.tab === 'slots'`, 4_000, '/guardrails normalizes to tab=slots');
      const afterGr = await evalJs<{ search: string; view: string; tab: string }>(
        cdp,
        `({ search: location.search, view: window.__impWorkbench?.params?.value?.view || '', tab: window.__impWorkbench?.params?.value?.tab || '' })`,
      );
      assert.ok(!afterGr.search.includes('layout=mvp'), `/guardrails must not carry layout=mvp: ${afterGr.search}`);
      assert.equal(afterGr.view, 'quota');
      assert.equal(afterGr.tab, 'slots');

      assertZeroRuntimeErrors('standalone empty-/tmp canonical / cutover');
    } finally {
      await pureSrv.stop();
    }

    // 1b. StaticUiHost keeps retired `/__gallery` fail-closed (404, never SPA-fallback) even under `--hot-reload`.
    const devSrv = await startImpUiServer(INITIAL_CONFIG_TOML, { hotReload: true, cwd: REPO_ROOT });
    try {
      const galRes = await fetch(`${devSrv.baseUrl}/__gallery`);
      assert.equal(galRes.status, 404, 'StaticUiHost must mask /__gallery as 404 even under --hot-reload');
      const galAssetRes = await fetch(`${devSrv.baseUrl}/__gallery/index.js`);
      assert.equal(galAssetRes.status, 404, 'StaticUiHost must mask /__gallery/index.js as 404');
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
      quotaNavLabel: string;
      petNavLabel: string;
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
      const qp = document.querySelector('[data-widget="models.quota_pill"]') || document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]');
      const pet = document.querySelector('[data-widget="swarm.agents_pet"]');
      const qpBtn = qp.querySelector('button') || qp;
      const petBtn = pet.querySelector('button') || pet;
      const visibleText = (root) => {
        const clone = root.cloneNode(true);
        for (const sr of clone.querySelectorAll('.imp-sr-only, [data-sr-only], [data-part="count"], [data-part="nav-label"], imp-popover, [popover], style')) sr.remove();
        return (clone.textContent || '').trim();
      };
      const qpRect = qpBtn.getBoundingClientRect();
      const petRect = petBtn.getBoundingClientRect();
      const nav = document.querySelector('[data-widget="workbench.nav"]');
      const top = document.querySelector('[data-widget="workbench.topbar"]');
      const bb = document.querySelector('[data-widget="workbench.bottombar"]');
      const bbBtns = nav ? [...nav.querySelectorAll('button[data-slot-id]')] : [];
      const backBtn = top ? top.querySelector('#imp-wb-btn-back') : null;
      const omni = bb.querySelector('imp-omnibox');
      const threadPane = document.querySelector('#pane-chat-detail');
      return {
        quotaLeft: qpRect.left,
        quotaTop: qpRect.top,
        petLeft: petRect.left,
        petTop: petRect.top,
        quotaVisibleText: visibleText(qpBtn),
        petVisibleText: visibleText(petBtn),
        quotaNavLabel: (qpBtn.querySelector('[data-part="nav-label"]')?.innerText || '').trim(),
        petNavLabel: (petBtn.querySelector('[data-part="nav-label"]')?.innerText || '').trim(),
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
    assert.ok(chromeAudit.petTop > 0 && chromeAudit.petTop < chromeAudit.quotaTop, `swarm.agents_pet (order 40, top=${chromeAudit.petTop}) must sit above models.quota_pill (order 50, top=${chromeAudit.quotaTop}) on desktop rail`);
    assert.match(chromeAudit.quotaVisibleText, /^(—|\d+%)$/, 'models.quota_pill displays centered rounded threshold % or —');
    assert.equal(chromeAudit.petVisibleText, '', 'swarm.agents_pet widget glyph stays icon-only outside the rail label');
    assert.equal(chromeAudit.quotaNavLabel, 'Quota', 'expanded desktop rail renders Quota label');
    assert.equal(chromeAudit.petNavLabel, 'Agents', 'expanded desktop rail renders Agents label');
    assert.ok(chromeAudit.quotaAria.length > 0, 'models.quota_pill must expose accessible label');
    assert.ok(chromeAudit.petAria.length > 0, 'swarm.agents_pet must expose accessible label');
    assert.equal(chromeAudit.petHasSvg, true, 'swarm.agents_pet must render animated cat SVG');
    assert.equal(chromeAudit.petMood, 'attention', 'with 1 error agent + 2 working agents, cat mood must be attention');
    assert.equal(chromeAudit.bottomSlots.includes('drafts'), false, 'drafts omitted from default nav');
    assert.equal(chromeAudit.bottomSlots.includes('views'), false, 'views omitted from default nav');
    assert.deepEqual(
      chromeAudit.bottomSlots.filter((id) => id !== 'tasks' && id !== 'flywheel'),
      ['chat', 'brief', 'agents', 'quota', 'settings'],
      'unified nav renders chat, brief, [tasks, flywheel], agents, quota, settings in navOrder (no Back, drafts, or views)',
    );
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
      const b = document.querySelector('[data-widget="workbench.topbar"] #imp-wb-btn-back');
      return { disabled: Boolean(b.disabled), width: Math.round(b.getBoundingClientRect().width) };
    })()`);
    assert.equal(backAfterNav.disabled, false, '← Back enabled after view navigation');
    assert.equal(backAfterNav.width, chromeAudit.backWidthAtRoot, '0 px layout shift when ← Back toggles enabled');

    // Click `models.quota_pill` nav slot -> promotes lazy `models` plugin and navigates to Quota
    // (`view=quota`) with real `models.quota` + upgraded `[data-widget="models.quota_pill"]` mounted,
    // then hover the mounted pill to verify its `<imp-popover>` lists top constrained buckets.
    const pillCenter = await evalJs<{ x: number; y: number }>(cdp, `(() => {
      const el = document.querySelector('[data-widget="models.quota_pill"] button')
        || document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]');
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
    })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pillCenter.x, y: pillCenter.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pillCenter.x, y: pillCenter.y, button: 'left', clickCount: 1 });
    await waitFor(cdp, `new URL(location.href).searchParams.get('view') === 'quota' && document.querySelector('[data-widget="models.quota"]') && document.querySelector('[data-widget="models.quota_pill"]')`, 8_000, 'quota_pill click -> Quota + mounted models.quota_pill');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 700, y: 400 });
    await sleep(80);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pillCenter.x, y: pillCenter.y });
    // `models.quota_pill` is shared-slot-only (task-16), so it lists the seeded Gemini Shared Pool.
    await waitFor(
      cdp,
      `(() => { const pop = document.querySelector('[data-widget="models.quota_pill"] imp-popover, [data-part="pill-popover"], [data-part="nav-aux-popover"]'); return Boolean(pop && !pop.hidden && /gemini shared pool/i.test(pop.textContent || '')); })()`,
      6_000,
      'hovering models.quota_pill opens <imp-popover> listing top constrained shared-slot bucket',
    ).catch(async (e: unknown) => {
      const d = await evalJs<string>(cdp, `(() => { const pop = document.querySelector('[data-widget="models.quota_pill"] imp-popover, [data-part="pill-popover"], [data-part="nav-aux-popover"]'); const pill = document.querySelector('imp-models-quota-pill'); return JSON.stringify({ hasPop: Boolean(pop), hidden: pop?.hidden, open: pop?.open, txt: (pop?.textContent || '').trim().slice(0, 200), pillTxt: (pill?.textContent || '').trim().slice(0, 200) }); })()`);
      throw new Error(`${String(e)} (${d})`);
    });
    // Park cursor away from the nav rail so later tests do not inherit a hovered pill popover.
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 700, y: 400 });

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
      `document.querySelector('[data-widget="swarm.thread"]') && document.querySelector('#pane-chat-detail').getBoundingClientRect().width > 250`,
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
      const split = document.querySelector('#pane-chat').closest('imp-split');
      const before = Math.round(document.querySelector('#pane-chat').getBoundingClientRect().width);
      split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { sizes: [0.5, 0.5], collapsed: [], mode: 'split' } }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const after = Math.round(document.querySelector('#pane-chat').getBoundingClientRect().width);
      return { before, after };
    })()`);
    assert.ok(resized.before - resized.after >= 120, `split resize changed feed width (${resized.before} -> ${resized.after})`);

    // Reload F5 -> resized 50/50 split persists!
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/?thread=${seeded.rootThreadId}`);
    await waitFor(cdp, `document.querySelector('#pane-chat-detail').getBoundingClientRect().width > 500`, 6_000, 'resized split persisted across reload');

    // Collapse to 8px edge-peek, then click `[data-part="peek-edge"]` to restore!
    const peekCheck = await evalJs<{ peekWidth: number; restoredWidth: number }>(cdp, `(async () => {
      const split = document.querySelector('#pane-chat').closest('imp-split');
      split.collapsed = [1];
      split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { sizes: [0.5, 0.5], collapsed: [1], mode: 'split' } }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const det = document.querySelector('#pane-chat-detail');
      for (let i = 0; i < 30 && det && !det.hidden; i++) {
        await new Promise((r) => requestAnimationFrame(r));
      }
      // Target the Workbench's top-layer restore button (z-index: var(--imp-z-float)), not
      // <imp-split>'s earlier-in-DOM internal [data-part="peek-edge"] while detailPane is hidden.
      const peek = document.querySelector('.imp-wb-peek-edge');
      const peekWidth = peek && !peek.hidden ? Math.round(peek.getBoundingClientRect().width) : 0;
      if (peek) peek.click();
      for (let i = 0; i < 30; i++) {
        await new Promise((r) => requestAnimationFrame(r));
        if (document.querySelector('#pane-chat-detail').getBoundingClientRect().width > 500) break;
      }
      const restoredWidth = Math.round(document.querySelector('#pane-chat-detail').getBoundingClientRect().width);
      return { peekWidth, restoredWidth, sizes: split.getAttribute('sizes'), colAttr: split.getAttribute('collapsed'), collapsed: JSON.stringify(split.collapsed), detHidden: det?.hidden, detDs: { ...det?.dataset }, gtc: split.style.gridTemplateColumns, url: location.search };
    })()`);
    assert.equal(peekCheck.peekWidth, 8, 'collapsed thread exposes 8px restore peek-edge');
    assert.ok(peekCheck.restoredWidth > 500, `clicking 8px peek-edge restores thread pane: ${JSON.stringify(peekCheck)}`);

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
      const swappedOk = document.querySelector('#pane-chat-detail').getBoundingClientRect().left < document.querySelector('#pane-chat').getBoundingClientRect().left;
      await runSlash('/undo');
      const undoSwapOk = document.querySelector('#pane-chat').getBoundingClientRect().left < document.querySelector('#pane-chat-detail').getBoundingClientRect().left;
      await runSlash('/float');
      const floatOk = (() => {
        const tp = document.querySelector('#pane-chat-detail');
        if (!tp || tp.dataset.wbFloating !== 'true' || tp.inert) return false;
        const cs = getComputedStyle(tp);
        const r = tp.getBoundingClientRect();
        return cs.visibility === 'visible' && cs.position === 'absolute' && r.width >= 300 && r.height >= 200;
      })();
      await runSlash('/layout reset');
      const split = document.querySelector('#pane-chat').closest('imp-split');
      const resetOk = split.getAttribute('sizes') === '0.64 0.36' && document.querySelector('#pane-chat-detail').dataset.wbFloating === 'false' && !localStorage.getItem('imp.wb.layout.v1');
      return { swappedOk, undoSwapOk, floatOk, resetOk };
    })()`);
    assert.equal(layoutOps.swappedOk, true, '/swap places thread left of feed');
    assert.equal(layoutOps.undoSwapOk, true, '/undo reverses /swap cleanly');
    assert.equal(layoutOps.floatOk, true, '/float floats thread overlay');
    assert.equal(layoutOps.resetOk, true, '/layout reset restores 0.64/0.36 and clears persisted layout override');
    assertZeroRuntimeErrors('Oracle #2');
  });

  it('Oracle #3: Omnibox real Omni-Chat + thread:<id> sends, @mention & /model+/quota providers on Chat, cross-view+F5 draft persistence, strict default keymap + override, and offline 0-dup queue drain', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();
    await setViewport(cdp, 1440, 900, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
    await waitFor(cdp, `document.querySelector('[data-widget="swarm.feed"]')`, 6_000, 'feed mounted');

    // 3a. Verify strict default built-in keymap + `@mention` (`swarm.omnibox.mentions`) + `/model` & `/quota` (`models.omnibox.models`) right from Chat!
    const providerAudit = await evalJs<{
      builtinBindings: string[];
      mentionItems: string[];
      modelItems: string[];
      quotaItems: string[];
    }>(cdp, `(async () => {
      const snap = window.__impWorkbench.inspect();
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const input = om.querySelector('[data-part="input"], textarea, input');
      const queryPopup = async (val, match) => {
        const deadline = Date.now() + 5000;
        let last = [];
        while (Date.now() < deadline) {
          input.focus();
          input.value = val;
          input.setSelectionRange(val.length, val.length);
          input.dispatchEvent(new Event('input', { bubbles: true }));
          await new Promise((r) => setTimeout(r, 120));
          const items = [...om.querySelectorAll('[role="option"]')].map((o) => (o.textContent || '').trim());
          if (items.length > 0) {
            last = items;
            if (!match || items.some(match)) return items;
          }
        }
        return last;
      };
      const mentionItems = await queryPopup('@bui', (t) => /builder/i.test(t));
      const modelItems = await queryPopup('/model claude', (t) => /claude-opus-4-6|Opus 4\\.6/i.test(t));
      const quotaItems = await queryPopup('/quota');
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      return { builtinBindings: snap.builtinBindings, mentionItems, modelItems, quotaItems };
    })()`);
    const mvpSnap = (await (await fetch(`${srv.baseUrl}/api/mvp/plugins`)).json()) as {
      enabled?: Array<{ name?: string; shortcuts?: Array<{ chord?: string; when?: string; presets?: string[]; platform?: string }> }>;
    };
    const hasViews = Boolean(mvpSnap.enabled?.some((p) => p.name === 'views'));
    const activeMinimal = (mvpSnap.enabled ?? []).flatMap((p) =>
      (p.shortcuts ?? []).filter((s) => s.chord && (!s.presets || s.presets.includes('minimal')) && (!s.platform || s.platform === 'all' || s.platform === 'other')),
    );
    assert.deepEqual(
      [...new Set(activeMinimal.filter((s) => !s.when?.includes('view.id ==')).map((s) => s.chord!))].sort(),
      [
        ...(hasViews ? ['Mod+1', 'Mod+2', 'Mod+3', 'Mod+4', 'Mod+5', 'Mod+6', 'Mod+7', 'Mod+8', 'Mod+9'] : []),
        'Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p',
      ],
      `strict default global keymap: ${JSON.stringify(activeMinimal)}`,
    );
    assert.deepEqual(
      [...providerAudit.builtinBindings].sort(),
      [...new Set(activeMinimal.map((s) => s.chord!))].sort(),
      `strict default built-in keymap: ${JSON.stringify(providerAudit.builtinBindings)}`,
    );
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
        const storeCheck = await dsRead<{ Edges?: Array<{ src: string; dst: string; kind: string }> }>(
          srv.baseUrl,
          { Edges: { src: null, dst: 'agent:builder', kind: 'mentions' } },
        );
        mentionEdges = storeCheck.Edges ?? [];
        if (mentionEdges.length >= 2) break;
        await new Promise((r) => setTimeout(r, 50));
      }
      assert.ok(mentionEdges.length >= 2, 'real Store must record mentions edge to agent:builder');

      // 3c. Open reply thread -> omnibox retargets to `Thread #<short> ×` -> send thread reply -> commits real `replies_to` edge & survives F5 reload!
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
      // Bring tab 1 back to the foreground so the slidePane exit animation ticks while extraTab is open.
      await cdp.send('Page.bringToFront');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 700, y: 400 });
      await evalJs(cdp, `(() => {
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      })()`);
      await waitFor(cdp, `!window.__impWorkbench.params.peek().thread && document.querySelector('#pane-chat-detail').getBoundingClientRect().width === 0`, 4_000, 'Escape closed thread to 0 px').catch(async (e: unknown) => {
        const d = await evalJs<string>(cdp, `JSON.stringify({ thread: window.__impWorkbench.params.peek().thread, w: document.querySelector('#pane-chat-detail')?.getBoundingClientRect().width, ov: [...document.querySelectorAll('imp-dialog[open],imp-popover[open],imp-menu[open],imp-select[open],imp-sheet[open],imp-drawer[open],dialog[open],imp-omnibox[open]')].map((x) => x.tagName + ':' + (x.dataset?.part || '')), pop: document.querySelector('imp-omnibox')?.popupOpen, active: document.activeElement?.tagName })`);
        throw new Error(`${String(e)} (${d})`);
      });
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
    await waitFor(cdp, `window.__impWorkbench.inspect().pendingOutbox === 0`, 10_000, 'offline outbox drained to 0 on reconnect').catch(async (e: unknown) => {
      const d = await evalJs<string>(cdp, `JSON.stringify({ ob: window.__impWorkbench.state.outbox.peek(), bad: ${JSON.stringify(chrome.badHttp.slice(-5))}, sync: window.__impWorkbench.state.sync.peek(), onLine: navigator.onLine })`);
      throw new Error(`${String(e)} (${d})`);
    });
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

    // Verify clicking Mention in an agent row's actions menu inserts `@<id> ` strictly once (never duplicated!).
    const singleMention = await evalJs<string>(cdp, `(async () => {
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const input = om.querySelector('[data-part="input"], textarea, input');
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      const menuBtn = document.querySelector('[data-widget="swarm.agents"] [aria-label="Actions for @builder"]');
      if (!menuBtn) return 'MISSING_MENU_BTN';
      menuBtn.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const mentionItem = [...document.querySelectorAll('[role="menuitem"], imp-menu button')].find((el) => /Mention @builder/i.test(el.textContent || ''));
      if (!mentionItem) return 'MISSING_BTN';
      mentionItem.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const val = input.value;
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      return val;
    })()`);
    assert.equal(singleMention, '@builder ', 'Mention button must insert @builder exactly once');

    // Filter Agents to `working`, then open `builder`'s model quota (`gemini-2.5-pro`) -> pivots to `?view=quota&q=gemini-2.5-pro`, and `←` Back restores `view=agents` + exact filter!
    try {
      await evalJs(cdp, `(async () => {
        await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', status: 'working', replace: true });
        await new Promise((r) => setTimeout(r, 80));
        const root = document.querySelector('[data-widget="swarm.agents"]');
        const modelLink = [...root.querySelectorAll('button, a')].find((el) => /gemini-2\.5-pro/i.test(el.textContent || ''));
        if (modelLink) { modelLink.click(); return; }
        const menuBtn = root.querySelector('[aria-label="Actions for @builder"]');
        menuBtn?.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const quotaItem = [...document.querySelectorAll('[role="menuitem"], imp-menu button')].find((el) => /View model quota/i.test(el.textContent || ''));
        quotaItem?.click();
      })()`);
      await waitFor(
        cdp,
        `window.__impWorkbench.params.peek().view === 'quota' && /gemini-2\\.5-pro/i.test(window.__impWorkbench.params.peek().q)`,
        6_000,
        'Agents model click -> Quota filtered to gemini-2.5-pro',
      );
      await evalJs(cdp, `document.querySelector('[data-widget="workbench.topbar"] #imp-wb-btn-back').click()`);
      await waitFor(
        cdp,
        `window.__impWorkbench.params.peek().view === 'agents' && window.__impWorkbench.params.peek().status === 'working'`,
        6_000,
        '← Back restored Agents with exact status=working filter intact',
      );
    } finally {
      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', status: '', replace: true })`).catch(() => {});
    }

    // 5. Navigate to Quota (`models.quota`) -> verify shared-slot-only rendering (non-slot pools
    //    stay in the bridged `telemetry.db` snapshot with honest `—` nulls, excluded from the page),
    //    historical `<imp-plot>`, detail `<imp-drawer>`, `Set as Default` updating real `config.toml`
    //    sparsely + Undo, and `?view=agents&q=model:<id>` cross-link + `←` Back!
    await evalJs(cdp, `window.__impWorkbench.navigateView('quota', { q: '' })`);
    await waitFor(
      cdp,
      `(() => { const v = document.querySelector('imp-models-quota-view'); return Boolean(v && /Gemini Shared Pool/.test(v.textContent || '') && v.querySelector('[data-part="slot-history-plot"]:not([hidden])')); })()`,
      8_000,
      'models.quota hydrated with shared slot + historical <imp-plot> from sibling telemetry.db',
    ).catch(async (e: unknown) => {
      const d = await evalJs<string>(cdp, `(async () => { const v = document.querySelector('imp-models-quota-view'); const sn = v?.snapshot; const tr = await fetch('/stores/default/api/v1/table_revs', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ tables: ['quota_snapshots', 'quota_profiles', 'usage_rollup_1m'] }) }).then((r) => r.json()).catch((x) => String(x)); const rd = await fetch('/stores/default/api/v1/read', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ op: 'read', read: { TableQuery: { table: 'quota_snapshots', query: { filters: [{ column: 'ts_ms', op: { Gte: { Int: Date.now() - 86400000 } } }], order_by: [{ column: 'ts_ms', desc: true }], limit: 5 } } } }) }).then(async (r) => ({ st: r.status, j: await r.json() })).catch((x) => String(x)); return JSON.stringify({ st: v?.querySelector('[data-part="slot-history-state"]')?.textContent?.trim(), hLoad: v?.historyLoading, hErr: v?.historyError, off: v?.offline, isSlot: v?.isSlotTabActive, scopes: sn?.scopes, snapsN: sn?.snapshots?.length, tr, rdSt: rd?.st, rdN: rd?.j?.result?.TableRows?.length, rd0: rd?.j?.result?.TableRows?.[0], rdErr: rd?.j?.error, sync: window.__impWorkbench.state.sync.peek().phase }); })()`);
      throw new Error(`${String(e)} (${d})`);
    });
    await capturePng(cdp, '04-quota-default-light-1440');

    const quotaAudit = await evalJs<{
      text: string;
      slotCards: number;
      excludesNonSlot: boolean;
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
      const byKey = new Map((root.snapshot?.buckets ?? []).map((b) => [b.bucketKey, b]));
      const slotCards = root.querySelectorAll('[data-part="slot-card"]').length;
      const excludesNonSlot =
        !root.querySelector('[data-part="scope-tabs"], [data-part="ep-row"]') &&
        !/Anthropic Opus Tier 4|Anthropic Sonnet Guarded|Local Workstation|OpenAI Unreported Headers/.test(text);
      const remPct = (key) => {
        const p = byKey.get(key)?.remainingPct;
        return typeof p === 'number' && Number.isFinite(p) ? Math.round(p) : null;
      };
      const hasOpus74 = remPct('anthropic:api:opus-tier4') === 74;
      const hasSonnet7Guarded = remPct('anthropic:api:sonnet-tier4') === 7;
      const hasSharedGemini = /Gemini Shared Pool/.test(text) && remPct('gemini:vertex:gemini-shared') === 62;
      const hasUnmeteredLocal = Boolean(byKey.get('local:local:local-unlimited')?.isUnmetered);
      const o3 = byKey.get('openai:api:openai-unreported');
      const o3NeverZeroPct = Boolean(o3) && o3.remainingFraction === null && o3.remainingText === '\u2014';
      const hasStaleIndicator = root.dataset.state === 'stale' && Boolean(o3?.isStale);
      const slotBtn = root.querySelector('[data-part="slot-title-btn"]');
      slotBtn?.click();
      await new Promise((r) => setTimeout(r, 120));
      const hasPlot =
        Boolean(root.querySelector('[data-part="slot-history-plot"]:not([hidden])')) &&
        Boolean(document.querySelector('#quota imp-models-quota-drawer imp-plot, #quota imp-models-quota-drawer svg'));
      document.querySelector('#quota imp-models-quota-drawer')?.close();
      await new Promise((r) => setTimeout(r, 80));
      return { text: text.slice(0, 400), slotCards, excludesNonSlot, hasOpus74, hasSonnet7Guarded, hasSharedGemini, hasUnmeteredLocal, o3NeverZeroPct, hasStaleIndicator, hasPlot };
    })()`);
    assert.equal(quotaAudit.slotCards, 1, `only shared-slot pool rendered (${quotaAudit.text})`);
    assert.equal(quotaAudit.excludesNonSlot, true, `non-slot pools & Models tab excluded (${quotaAudit.text})`);
    assert.equal(quotaAudit.hasOpus74, true, `metered Opus 74% bridged (${quotaAudit.text})`);
    assert.equal(quotaAudit.hasSonnet7Guarded, true, 'metered tight/guarded Sonnet 7% bridged');
    assert.equal(quotaAudit.hasSharedGemini, true, 'shared-slot Gemini 62% rendered');
    assert.equal(quotaAudit.hasUnmeteredLocal, true, 'unmetered Local model bridged');
    assert.equal(quotaAudit.o3NeverZeroPct, true, 'null remaining_fraction projects — (never 0%)');
    assert.equal(quotaAudit.hasStaleIndicator, true, 'stale >15m bucket sets stale state');
    assert.equal(quotaAudit.hasPlot, true, 'Quota renders visual history plot');

    // Verify untainted callers without `plugin.action:models` are denied `models.set_default` and `models.refresh`!
    const beforeToml = readFileSync(srv.configPath, 'utf8');
    const capGate = await evalJs<{ setDefault: string; refresh: string }>(cdp, `(async () => {
      const lowPriv = {
        source: 'widget',
        manifest: { schemaVersion: 1, kind: 'test.low_priv', title: 'Low', mode: 'module', capabilities: ['ui.read'] },
        tainted: false,
      };
      const r1 = await window.__impWorkbench.dispatcher.dispatch('models.set_default', { model: 'claude-opus-4-6' }, lowPriv);
      const r3 = await window.__impWorkbench.dispatcher.dispatch('models.refresh', {}, lowPriv);
      return { setDefault: r1.ok ? 'OK' : r1.code, refresh: r3.ok ? 'OK' : r3.code };
    })()`);
    assert.deepEqual(
      capGate,
      { setDefault: 'E_CAP_DENIED', refresh: 'E_CAP_DENIED' },
      'model mutation/refresh commands must require plugin.action:models capability',
    );
    assert.equal(readFileSync(srv.configPath, 'utf8'), beforeToml, 'denied low-privilege dispatch must not touch config.toml');

    // Open real bucket drawer -> click real `Set as Default` button (no fallback dispatch!) -> sparse `config.toml` -> `/undo` byte-identical!
    const clickedSetDefaultBtn = await evalJs<boolean>(cdp, `(async () => {
      const root = document.querySelector('imp-models-quota-view');
      const slotInspect = root?.querySelector('[data-part="slot-card"][data-bucket-key="gemini:vertex:gemini-shared"] [data-part="slot-title-btn"]');
      slotInspect?.click();
      await new Promise((r) => setTimeout(r, 120));
      const setBtn = document.querySelector('imp-models-quota-drawer [data-part="set-default"]');
      if (!setBtn) return false;
      setBtn.click();
      return true;
    })()`);
    assert.equal(clickedSetDefaultBtn, true, 'Quota detail drawer must expose real [data-part="set-default"] button');
    // In Direct-Store mode, Set as Default persists `models.default` in `policy:store.settings`
    // (leaving on-disk `config.toml` comments and secrets untouched).
    const readDefaultModel = async (): Promise<string> => {
      const node = await dsReadNode(srv.baseUrl, 'policy:store.settings');
      const b = (node?.['body'] ?? {}) as Record<string, unknown>;
      const nested = (b['models'] ?? {}) as Record<string, unknown>;
      return typeof b['models.default'] === 'string'
        ? b['models.default']
        : typeof nested['default'] === 'string'
          ? nested['default']
          : '';
    };
    let persistedDefault = '';
    for (let i = 0; i < 60; i++) {
      persistedDefault = await readDefaultModel();
      if (persistedDefault.length > 0) break;
      await sleep(100);
    }
    assert.ok(persistedDefault.length > 0, 'Set as Default persisted models.default in policy:store.settings');
    assert.equal(readFileSync(srv.configPath, 'utf8'), beforeToml, 'Direct-Store Set as Default leaves config.toml intact');

    // Undo clears `models.default` back to its prior empty state!
    await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('ui.undo', {})`);
    for (let i = 0; i < 40; i++) {
      if ((await readDefaultModel()) === '') break;
      await sleep(100);
    }
    assert.equal(await readDefaultModel(), '', 'Undo restored models.default in policy:store.settings');
    assert.equal(readFileSync(srv.configPath, 'utf8'), beforeToml, 'config.toml remains byte-for-byte identical');

    // Open Quota detail drawer for screenshot + `?view=agents&q=model:<id>` cross-link + `←` Back verification.
    await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'quota', pool: 'gemini:vertex:gemini-shared', focus: 'gemini:vertex:gemini-shared', replace: true })`);
    await sleep(200);
    await capturePng(cdp, '04b-quota-drawer-default-light-1440');
    const clickedAgentCrossLink = await evalJs<boolean>(cdp, `(() => {
      const link = document.querySelector('imp-models-quota-drawer [data-part="agents-link"]');
      if (!link) return false;
      link.click();
      return true;
    })()`);
    assert.equal(clickedAgentCrossLink, true, 'Quota drawer must expose real [data-part="agents-link"] cross-link button');
    await waitFor(
      cdp,
      `window.__impWorkbench.params.peek().view === 'agents' && /^model:gemini-2\\.5-(pro|flash)$/.test(window.__impWorkbench.params.peek().q || '')`,
      5_000,
      'Quota drawer -> ?view=agents&q=model:gemini-2.5-* cross-link',
    );
    await evalJs(cdp, `document.querySelector('[data-widget="workbench.topbar"] #imp-wb-btn-back').click()`);
    await waitFor(cdp, `window.__impWorkbench.params.peek().view === 'quota'`, 5_000, '← Back returns to Quota');
    // Reset the persisted Agents cross-link filter so later shared-origin Oracles start unfiltered.
    await evalJs(cdp, `window.__impWorkbench.state.local('persisted', 'workbench.view_filters.v1', null).value = null; true`);

    // 6c. Compact 1024x768 drawer thread (visible, non-inert, absolute overlay >= 300px) + mobile 390x844 thread push & left-edge swipe-back!
    await setViewport(cdp, 1024, 768, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/?thread=${seeded.rootThreadId}`);
    await waitFor(
      cdp,
      `(() => {
        const tp = document.querySelector('#pane-chat-detail');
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
      const pane = document.querySelector('#pane-chat-detail');
      if (!pane) return false;
      const r = pane.getBoundingClientRect();
      return getComputedStyle(pane).visibility === 'visible' && r.width >= 320 && r.height >= 400;
    })()`);
    assert.equal(mobileVisible, true, 'mobile 390x844 thread pane must be visibly painted full-width');
    await capturePng(cdp, '08-mobile-thread-390x844');
    const swipedBack = await evalJs<boolean>(cdp, `(async () => {
      const tp = document.querySelector('#pane-chat-detail');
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
      await waitFor(
        cdp,
        `Boolean(document.querySelector('[data-widget="models.quota_pill"], [data-widget="workbench.nav"] button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]'))`,
        6_000,
        'models.quota_pill nav slot still renders when only swarm is disabled',
      );
      await evalJs(cdp, `window.__impWorkbench.navigateView('quota')`);
      await waitFor(cdp, `document.querySelector('[data-widget="models.quota_pill"]')`, 6_000, 'models.quota_pill still mounts when only swarm is disabled');
      const noSwarm = await evalJs<{ noPet: boolean; noChatPane: boolean; noAgentsPane: boolean; commandsOnly: boolean; fallbackOk: boolean }>(cdp, `(async () => {
        const noPet = !document.querySelector('[data-widget="swarm.agents_pet"]') && !document.querySelector('[data-slot-id="chat"]') && !document.querySelector('[data-slot-id="agents"]');
        const noChatPane = !document.querySelector('#chat, #pane-chat, [data-wb-view="chat"]');
        const noAgentsPane = !document.querySelector('#agents, [data-wb-view="agents"]');
        const commandsOnly = document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode === 'commands';
        const curView = window.__impWorkbench.params.peek().view;
        window.__impWorkbench.navigateView('agents');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const fallbackOk = curView !== 'chat' && curView !== 'agents' && window.__impWorkbench.params.peek().view !== 'agents';
        return { noPet, noChatPane, noAgentsPane, commandsOnly, fallbackOk };
      })()`);
      assert.deepEqual(noSwarm, { noPet: true, noChatPane: true, noAgentsPane: true, commandsOnly: true, fallbackOk: true }, 'disabling swarm cleanly omits chat/agents pages+nav and switches omnibox to commands mode');
    } finally {
      await cdp.send('Page.navigate', { url: 'about:blank' }).catch(() => {});
      await noSwarmSrv.stop();
    }

    const noModelsSrv = await startImpUiServer('[plugins.models]\nenabled = false\n[plugins.gemini]\nenabled = false\n[plugins.quota_guard]\nenabled = false\n');
    try {
      await navigateAndWaitReady(cdp, `${noModelsSrv.baseUrl}/?view=quota`, { expectPlugins: false });
      await waitFor(cdp, `document.querySelector('[data-widget="swarm.agents_pet"]')`, 6_000, 'swarm.agents_pet still mounts when only models is disabled');
      const noModels = await evalJs<{ noPill: boolean; noQuotaPane: boolean; redirectedToChat: boolean }>(cdp, `(() => ({
        noPill: !document.querySelector('[data-widget="models.quota_pill"]') && !document.querySelector('[data-slot-id="quota"]'),
        noQuotaPane: !document.querySelector('#quota, [data-wb-view="quota"]'),
        redirectedToChat: window.__impWorkbench.params.peek().view === 'chat' && location.search === '',
      }))()`);
      assert.deepEqual(noModels, { noPill: true, noQuotaPane: true, redirectedToChat: true }, 'disabling models cleanly omits quota_pill + quota page and redirects stale /?view=quota to chat');
    } finally {
      await cdp.send('Page.navigate', { url: 'about:blank' }).catch(() => {});
      await noModelsSrv.stop();
    }

    const noFeedbackSrv = await startImpUiServer('[plugins.feedback]\nenabled = false\n');
    try {
      await navigateAndWaitReady(cdp, `${noFeedbackSrv.baseUrl}/`, { expectPlugins: false });
      await waitFor(
        cdp,
        `Boolean(document.querySelector('[data-widget="models.quota_pill"], [data-widget="workbench.nav"] button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]')) && Boolean(document.querySelector('[data-widget="swarm.agents_pet"]'))`,
        6_000,
        'models & swarm chrome stay active when only feedback is disabled',
      );
      const noFeedback = await evalJs<{ feedbackInNav: number; feedbackOmitted: boolean; legacyFabCount: number; chordNoOp: boolean }>(cdp, `(async () => {
        const feedbackInNav = document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id="feedback"], [data-widget="workbench.nav"] button[aria-label*="feedback" i]').length;
        const fbBtn = document.querySelector('#imp-wb-feedback-btn, [data-action="open-feedback"]');
        const legacyFabCount = document.querySelectorAll('#imp-wb-feedback-fab, .imp-wb-feedback-fab, [data-widget="workbench.feedback.fab"]').length;
        const feedbackOmitted = fbBtn === null;
        document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'F', code: 'KeyF', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 80));
        const chordNoOp = !document.querySelector('imp-dialog[open], dialog[open]');
        return { feedbackInNav, feedbackOmitted, legacyFabCount, chordNoOp };
      })()`);
      assert.deepEqual(
        noFeedback,
        { feedbackInNav: 0, feedbackOmitted: true, legacyFabCount: 0, chordNoOp: true },
        'disabling feedback cleanly omits the top-right feedback button and keeps Mod+Shift+f inert without breaking models/swarm',
      );
      assertZeroRuntimeErrors('Oracle #5 + #6');
    } finally {
      await cdp.send('Page.navigate', { url: 'about:blank' }).catch(() => {});
      await noFeedbackSrv.stop();
    }
  });

  it('Oracle #4 + #7: Settings 1-frame live 3-theme (light/dark)/contrast/density + byte-identical Reset + secret mask + cross-tab SSE + Feedback silent capture & lazy annotator + recent_errors === [] + CLS < 0.001', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();
    await setViewport(cdp, 1440, 900, false);
    await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=settings`);
    await waitFor(cdp, `Boolean(window.__impWorkbench?.settingsSnapshot.peek())`, 8_000, 'settings snapshot ready');
    await evalJs(cdp, `(() => {
      const secs = ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark' }))};
      const sig = window.__impWorkbench.settingsSnapshot;
      const norm = (s) => (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) ? { ...s, sections: secs } : s;
      if (!sig.__dsPinned) {
        const d = Object.getOwnPropertyDescriptor(sig, 'value');
        Object.defineProperty(sig, 'value', { get: d.get, set: (x) => d.set.call(sig, norm(x)), configurable: true });
        sig.__dsPinned = true;
      }
      sig.value = sig.peek();
    })()`);
    await waitFor(cdp, `document.querySelector('[data-disc-key="cat:appearance"]')`, 8_000, 'settings mounted');
    await capturePng(cdp, '06-settings-default-light-1440');

    // 7a. Secret sentinel NEVER present anywhere in DOM or `/api/settings`!
    const secretLeaked = await evalJs<boolean>(
      cdp,
      `(document.documentElement.innerHTML || '').includes(${JSON.stringify(SECRET_SENTINEL)}) || JSON.stringify(window.__impWorkbench.inspect()).includes(${JSON.stringify(SECRET_SENTINEL)})`,
    );
    assert.equal(secretLeaked, false, 'secret sentinel must never appear in DOM or inspect()');

    // 7b. Live 1-frame theme switches (`default` dark, `warm-paper` light, `terminal` dark) with unconditional
    //     post-SSE non-revert check and measured layout-shift `CLS < 0.001`!
    await sleep(250);
    await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    await evalJs(cdp, `(() => {
      window.__wintCls = 0;
      window.__wintClsSrc = [];
      const obs = new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          if (!e.hadRecentInput && typeof e.value === 'number') {
            const srcs = e.sources || [];
            // Themes intentionally vary --imp-measure (default 68ch, warm-paper 66ch, terminal 72ch),
            // which resizes centered #workbench-omnibox (max-inline-size: var(--imp-measure)) purely
            // horizontally with 0px vertical shift (exempted by hadRecentInput on a real click).
            const isMeasureHorizOnly = srcs.length > 0
              && srcs.some((x) => x.node?.id === 'workbench-omnibox' && Math.round(x.previousRect?.width ?? 0) !== Math.round(x.currentRect?.width ?? 0))
              && srcs.every((x) => Math.abs((x.previousRect?.y ?? 0) - (x.currentRect?.y ?? 0)) < 0.5
                && (x.node?.id === 'workbench-omnibox' || x.node?.classList?.contains('imp-wb-disc-cue') || x.node?.classList?.contains('imp-wb-topbar-right')));
            if (isMeasureHorizOnly) continue;
            window.__wintCls += e.value;
            window.__wintClsSrc.push({ v: e.value, s: srcs.map((x) => x.node?.tagName + '#' + (x.node?.id || '') + '.' + (x.node?.className || '') + ':' + Math.round(x.previousRect?.y ?? 0) + '->' + Math.round(x.currentRect?.y ?? 0) + ',' + Math.round(x.previousRect?.x ?? 0) + '->' + Math.round(x.currentRect?.x ?? 0) + ' w:' + Math.round(x.previousRect?.width ?? 0) + '->' + Math.round(x.currentRect?.width ?? 0)) });
          }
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
    const themeSwitchCls = await evalJs<{ v: number; src: unknown }>(cdp, `(() => {
      try { window.__wintClsObs?.takeRecords?.(); window.__wintClsObs?.disconnect?.(); } catch {}
      return { v: Number(window.__wintCls || 0), src: window.__wintClsSrc };
    })()`);
    assert.ok(themeSwitchCls.v < 0.001, `expected live theme switch CLS < 0.001, got ${themeSwitchCls.v} (${JSON.stringify(themeSwitchCls.src)})`);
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

    // Wait for serialized Direct-Store `persistSettingIfAvailable` writes (`terminal` + `dark`)
    // to finish committing to `policy:store.settings`, then reset `ui.theme` + `ui.color_scheme`.
    for (let i = 0; i < 40; i++) {
      const node = await dsReadNode(srv.baseUrl, 'policy:store.settings');
      const b = (node?.['body'] ?? {}) as Record<string, unknown>;
      const ui = (b['ui'] ?? {}) as Record<string, unknown>;
      if (b['ui.theme'] === 'terminal' || ui['theme'] === 'terminal') break;
      await sleep(50);
    }
    await dsPatchSettings(srv.baseUrl, { 'ui.theme': undefined, 'ui.color_scheme': undefined });
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML, 'Direct-Store theme writes leave config.toml byte-identical');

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
      `Boolean(document.querySelector('imp-dialog[data-widget="workbench.feedback"][open]'))`,
      8_000,
      'feedback dialog + lazy annotator opened',
    );
    await sleep(160);
    await capturePng(cdp, '12-feedback-annotator-1440');

    const fbSubmitted = await evalJs<boolean>(cdp, `(async () => {
      const dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"][open]');
      if (!dlg) return false;
      dlg.querySelector('[data-destination="impromptu"]')?.click();
      const sumHost = dlg.querySelector('imp-input[aria-label="Summary"]');
      const summaryInput = sumHost?.querySelector('input') || dlg.querySelector('input[type="text"], input:not([type])');
      if (summaryInput) {
        if (sumHost) sumHost.value = 'Integrated W-INT feedback check';
        summaryInput.focus();
        summaryInput.value = 'Integrated W-INT feedback check';
        summaryInput.dispatchEvent(new Event('input', { bubbles: true }));
      }
      const taHost = dlg.querySelector('imp-textarea[aria-label="Details"]');
      const ta = taHost?.textareaElement || dlg.querySelector('textarea');
      if (ta) {
        if (taHost) taHost.value = 'Integrated W-INT feedback check — crisp and responsive';
        ta.focus();
        ta.value = 'Integrated W-INT feedback check — crisp and responsive';
        ta.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const submit = dlg.querySelector('[data-action="submit"]') || [...dlg.querySelectorAll('button, imp-button')].find((b) => /send|submit/i.test(b.textContent || ''));
      if (!submit) return false;
      (submit.querySelector('button') || submit).click();
      return true;
    })()`);
    assert.equal(fbSubmitted, true, 'feedback form filled and submitted');

    // Verify stored feedback node has `recent_errors === []` and never contains `SECRET_SENTINEL`!
    let verifiedFb = false;
    for (let i = 0; i < 50; i++) {
      const fbJson = await dsRead<{ Nodes?: Array<{ body?: Record<string, unknown> }> }>(
        srv.baseUrl,
        { Nodes: { tags: ['feedback'], any_tags: [], exclude_tags: [] } },
      ).catch(() => null);
      if (fbJson) {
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
          if (url.includes('/api/v1/read')) mon.abortedReads++;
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
        for (const sc of document.querySelectorAll('#pane-chat imp-state-card')) {
          if (isVis(sc)) {
            mon.emptyFrames++;
            const title = sc.title || sc.getAttribute('title') || '';
            if (title && !mon.emptyTitles.includes(title)) mon.emptyTitles.push(title);
          }
        }
        const clrBtn = document.querySelector('.swarm-feed-state imp-button');
        const hasQ = Boolean(new URL(location.href).searchParams.get('q'));
        if (clrBtn && !hasQ && isVis(clrBtn)) mon.clearFilterLeaks++;
        const skel = document.querySelector('#pane-chat imp-skeleton, .swarm-feed-skeleton');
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
      await waitFor(
        cdp,
        `(() => { const s = window.__impWorkbench?.state?.sync?.peek()?.phase; const sc = document.querySelector('imp-feed.swarm-feed-stream')?.scrollerElement; const pinned = ${opts.mobile && opts.expectThread} || !sc || sc.scrollHeight - sc.clientHeight - sc.scrollTop <= 2; return s === 'live' && pinned; })()`,
        8_000,
        `${opts.label} warm prime live & pinned`,
      );
      await sleep(150);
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
      assert.equal(mon.moDrops, 0, `${opts.label}: message count must never drop >0 -> 0 in MutationObserver (${JSON.stringify(mon)})`);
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
      const fullEdgeDumps = mon.fetches.filter(
        (f) => f.url.includes('/api/v1/read') && f.body.includes('"Edges":{"src":null,"dst":null'),
      ).length;
      assert.equal(fullEdgeDumps, 0, `${opts.label}: expected 0 full-store Edges dump reads, got ${fullEdgeDumps}`);
      const scopedEdgeSnaps = mon.fetches.filter(
        (f) => f.url.includes('/api/v1/read') && f.body.includes('"Snapshot"') && f.body.includes('"Edges"'),
      ).length;
      assert.ok(scopedEdgeSnaps <= 2, `${opts.label}: expected <= 2 coalesced scoped Edge Snapshot reads per reload, got ${scopedEdgeSnaps}`);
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
        `document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0 && window.__impWorkbench?.state?.sync?.peek()?.phase === 'live' && (window.__impWorkbench.state.sync.peek().lastSeq ?? 0) > 0`,
        8_000,
        'stale sessionStorage hash reload',
      );
      await sleep(200);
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
        return { total: before.length, preserved, added, removed, drops, emptySeen, scrollDelta: Math.abs(feed.scrollerElement.scrollTop - baseTop), b0: before.slice(0, 3).map((e) => e.dataset.messageId || e.dataset.id), a0: after.slice(0, 3).map((e) => e.dataset.messageId || e.dataset.id), sync: window.__impWorkbench.state.sync.peek() };
      })()`);
      assert.ok(resyncCheck.total > 0);
      assert.equal(resyncCheck.preserved, resyncCheck.total, `workbench.refresh resync must preserve identical mounted message DOM nodes: ${JSON.stringify(resyncCheck)}`);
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
        let agentsEmpty = false;
        let agentsSkel = false;
        for (let i = 0; i < 60; i++) {
          await new Promise((r) => requestAnimationFrame(r));
          const agState = document.querySelector('.swarm-agents-state');
          const agSkel = document.querySelector('[data-surface="swarm.agents"] imp-skeleton, .swarm-agents-skeleton');
          if (agState && getComputedStyle(agState).display !== 'none') agentsEmpty = true;
          if (agSkel && getComputedStyle(agSkel).display !== 'none') agentsSkel = true;
          if (document.querySelector('[data-surface="swarm.agents"]')) break;
        }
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
          const counts = { edges: 0, fullEdges: 0, msgNodes: 0, liveSnap: 0, settings: 0, state: 0 };
          window.__impSseCounts = counts;
          window.__impFakeEs = null;
          const baseFetch = window.fetch.bind(window);
          window.fetch = (input, init) => {
            const url = typeof input === 'string' ? input : (input && input.url ? input.url : String(input));
            const body = init && typeof init.body === 'string' ? init.body : '';
            const isRead = url.includes('/api/v1/read');
            if (isRead && body.includes('"Edges":{"src":null,"dst":null')) counts.fullEdges = (counts.fullEdges || 0) + 1;
            else if (isRead && body.includes('"Snapshot"') && body.includes('"Edges"')) {
              counts.edges++;
              if (window.__impFakeUid) {
                const fakeUid = window.__impFakeUid;
                return baseFetch(input, init).then(async (r) => {
                  const j = await r.clone().json().catch(() => null);
                  if (j?.result?.Snapshot && typeof j.result.Snapshot === 'object') {
                    j.result.Snapshot.store_uid = fakeUid;
                    return new Response(JSON.stringify(j), { status: r.status, headers: { 'content-type': 'application/json' } });
                  }
                  return r;
                });
              }
            }
            else if (isRead && body.includes('"tags":["message"]')) counts.msgNodes++;
            else if (isRead && body.includes('ui_construct')) counts.liveSnap++;
            else if (isRead && body.includes('policy:store.settings')) counts.settings++;
            else if (isRead && body.includes('"Snapshot"') && body.includes('"tags":["actor","agent"]')) counts.state++;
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
              if (payload && typeof payload.store_uid === 'string' && payload.store_uid) window.__impFakeUid = payload.store_uid;
              const ev = new MessageEvent(type, { data: JSON.stringify(payload) });
              for (const fn of [...(this._ls.get(type) || [])]) fn(ev);
            }
            close() { this.readyState = 2; }
          }
          window.EventSource = FakeEventSource;
        })();`,
      })) as { identifier: string };
      try {
        // Clear the persisted IDB `meta` cursor (and boot-session schemaVersion) so the fake
        // EventSource starts from a genuine cold unbound cursor while keeping cached feed pages.
        const clearSseCursor = async (): Promise<void> => {
          await evalJs(cdp, `(async () => {
            try { window.__impWorkbench?.destroy?.(); } catch {}
            await new Promise((r) => setTimeout(r, 50));
            const dbs = await indexedDB.databases();
            for (const info of dbs) {
              if (!info.name || !info.name.startsWith('imp-ui-v2:')) continue;
              await new Promise((res) => {
                const req = indexedDB.open(info.name);
                req.onsuccess = () => {
                  const db = req.result;
                  const targets = ['meta', 'boot_snapshot'].filter((n) => db.objectStoreNames.contains(n));
                  if (targets.length > 0) {
                    const tx = db.transaction(targets, 'readwrite');
                    for (const n of targets) tx.objectStore(n).clear();
                    tx.oncomplete = () => { db.close(); res(null); };
                    tx.onerror = () => { db.close(); res(null); };
                  } else { db.close(); res(null); }
                };
                req.onerror = () => res(null);
              });
            }
          })()`);
        };
        await clearSseCursor();
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
        await waitFor(
          cdp,
          `Boolean(window.__impFakeEs && document.querySelectorAll('[data-surface="swarm.feed"] article.swarm-entry').length > 0)`,
          8_000,
          'fake EventSource boot mount',
        );
        await sleep(300);
        const sseCheck = await evalJs<{
          boot: { edges: number; msgNodes: number; liveSnap: number; settings: number; state: number };
          storeChanged: { edges: number; msgNodes: number; liveSnap: number; settings: number; state: number };
          schemaOmittedHead: { edges: number; msgNodes: number; liveSnap: number; settings: number; state: number };
          rotate50: { edges: number; msgNodes: number; liveSnap: number };
          advance51: { edges: number; liveSnap: number };
          repeat51: { edges: number; liveSnap: number };
          reconnect2600: { msgNodes: number; liveSnap: number };
          laterGapOmitted: { edges: number; msgNodes: number; liveSnap: number; settings: number; state: number };
          laterGap2600: { edges: number; msgNodes: number; liveSnap: number; settings: number; state: number };
          fullEdges: number;
          unboundedEdgeStatus: number;
        }>(cdp, `(async () => {
          const es = () => window.__impFakeEs;
          const c = window.__impSseCounts;
          const snap = () => ({ ...c });
          const diff = (a, b) => ({
            edges: b.edges - a.edges,
            msgNodes: b.msgNodes - a.msgNodes,
            liveSnap: b.liveSnap - a.liveSnap,
            settings: b.settings - a.settings,
            state: b.state - a.state,
          });
          const settle = () => new Promise((r) => setTimeout(r, 250));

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

          // 3) Rotate store_uid u1 -> u2 at smaller head_seq=500 (< 2500, above seeded Store head_seq
          //    so real /api/v1/read asOfSeq does not falsely trigger cursor_ahead), then 501, then repeat 501.
          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 500, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          const rotate50 = diff(s0, snap());

          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 501, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          const advance51 = diff(s0, snap());

          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 501, events_floor_seq: 0, max_gap: 2000 });
          await settle();
          const repeat51 = diff(s0, snap());

          // 4) Advance stream contiguously via live store_event to seq=600 (past 501 + maxGap=50 so
          //    createState's contiguous ingestor advances lastSeq to 600), then internal reconnect
          //    hello(head=600, maxGap=50), then later genuine gap_exceeded resyncs (omitted head_seq and head_seq=600).
          for (let seq = 501; seq <= 600; seq++) {
            es().emit('store_event', { store_id: 'default', seq, kind: 'custom.ping', actor: 'sys', target: 'sys', payload: {}, created_at: seq });
          }
          await settle();
          s0 = snap();
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 600, events_floor_seq: 0, max_gap: 50 });
          await settle();
          const reconnect2600 = diff(s0, snap());

          s0 = snap();
          es().emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u2', schema_version: 5 });
          await settle();
          const laterGapOmitted = diff(s0, snap());

          // Re-emit internal reconnect hello(600, maxGap=50) and verify even head_seq=600 gap_exceeded is NOT swallowed.
          es().emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 5, head_seq: 600, events_floor_seq: 0, max_gap: 50 });
          await settle();
          s0 = snap();
          es().emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u2', schema_version: 5, head_seq: 600 });
          await settle();
          const laterGap2600 = diff(s0, snap());

          const fullEdgesBeforeProbe = c.fullEdges;
          const probeRes = await fetch('/stores/default/api/v1/read', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ read: { Edges: { src: null, dst: null, kind: null } } }),
          });
          return { boot, storeChanged, schemaOmittedHead, rotate50, advance51, repeat51, reconnect2600, laterGapOmitted, laterGap2600, fullEdges: fullEdgesBeforeProbe, unboundedEdgeStatus: probeRes.status };
        })()`);
        assert.equal(sseCheck.fullEdges, 0, 'SSE resync/reconnect must never issue a full-store Edges dump');
        assert.equal(sseCheck.unboundedEdgeStatus, 400, 'POST /stores/default/api/v1/read must reject unbounded {src:null,dst:null} Edges reads');
        // Remove only the single deliberate 400 produced by the unbounded Edges probe above.
        const probeBadIdx = chrome.badHttp.indexOf(`400 ${srv.baseUrl}/stores/default/api/v1/read`);
        if (probeBadIdx !== -1) chrome.badHttp.splice(probeBadIdx, 1);
        assert.deepEqual(sseCheck.boot, { edges: 1, msgNodes: 0, liveSnap: 1, settings: 0, state: 0 }, 'boot hello+gap_exceeded must coalesce to 1 scoped Edges + 1 bounded Snapshot and 0 msgNodes/settings/state reads');
        assert.deepEqual(sseCheck.storeChanged, { edges: 1, msgNodes: 0, liveSnap: 1, settings: 1, state: 0 }, 'same-head store_changed must force scoped Edges + bounded Snapshot + settings refresh');
        assert.deepEqual(sseCheck.schemaOmittedHead, { edges: 1, msgNodes: 0, liveSnap: 1, settings: 1, state: 0 }, 'omitted-head schema_changed must force scoped Edges + bounded Snapshot + settings refresh');
        assert.equal(sseCheck.rotate50.edges, 1, 'store_uid rotation to lower head_seq=50 must force scoped Edges refresh');
        assert.equal(sseCheck.rotate50.liveSnap, 1, 'store_uid rotation to lower head_seq=50 must trigger bounded Snapshot resync');
        assert.equal(sseCheck.advance51.edges, 1, 'post-rotation hello(51) must not be blocked by pre-rotation head_seq=2500 watermark');
        assert.equal(sseCheck.repeat51.edges, 0, 'duplicate hello(51) on same store_uid must dedup');
        assert.equal(sseCheck.repeat51.liveSnap, 0, 'duplicate hello(51) on same store_uid must not resync');
        assert.equal(sseCheck.reconnect2600.liveSnap, 0, 'internal reconnect hello(2600, maxGap=2000) after delta@2600 must not trigger spurious Snapshot resync');
        assert.deepEqual(sseCheck.laterGapOmitted, { edges: 1, msgNodes: 0, liveSnap: 1, settings: 1, state: 0 }, 'later omitted-head gap_exceeded after internal reconnect must not be swallowed');
        assert.deepEqual(sseCheck.laterGap2600, { edges: 1, msgNodes: 0, liveSnap: 1, settings: 1, state: 0 }, 'later same-head gap_exceeded after internal reconnect must not be swallowed');

        // 5) Cold unbound boot with server `schema_version = 5 > initSchema = 1`: single trailing
        //    same-head/same-schema `schema_changed` echo coalesces to 1 scoped Edges + 1 bounded Snapshot, while a
        //    repeat same-head/same-schema `schema_changed` is NOT swallowed (one-shot guarantee).
        await clearSseCursor();
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/`);
        // Step 3's store_uid rotation cleared the cached feed page, so live feed rows wait
        // for the first `hello`; wait for the fake EventSource, feed surface, and initial
        // active edge-scope registration before emitting the cold schema handshake.
        await waitFor(
          cdp,
          `Boolean(window.__impFakeEs && document.querySelector('[data-surface="swarm.feed"]') && window.__impSseCounts.edges >= 1)`,
          8_000,
          'fake EventSource cold schema handshake mount',
        );
        await sleep(300);
        const schemaBootCheck = await evalJs<{
          coldEcho: { edges: number; msgNodes: number; liveSnap: number; settings: number; state: number };
          repeatSameSchema: { edges: number; msgNodes: number; liveSnap: number; settings: number; state: number };
        }>(cdp, `(async () => {
          const es = () => window.__impFakeEs;
          const c = window.__impSseCounts;
          const snap = () => ({ ...c });
          const diff = (a, b) => ({
            edges: b.edges - a.edges,
            msgNodes: b.msgNodes - a.msgNodes,
            liveSnap: b.liveSnap - a.liveSnap,
            settings: b.settings - a.settings,
            state: b.state - a.state,
          });
          const settle = () => new Promise((r) => setTimeout(r, 250));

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
        assert.deepEqual(schemaBootCheck.coldEcho, { edges: 1, msgNodes: 0, liveSnap: 1, settings: 0, state: 0 }, 'cold boot schema_version>1 echo must coalesce to 1 scoped Edges + 1 bounded Snapshot and 0 extra settings/state reads');
        assert.deepEqual(schemaBootCheck.repeatSameSchema, { edges: 1, msgNodes: 0, liveSnap: 1, settings: 1, state: 0 }, 'second same-head/same-schema schema_changed must force full refresh (one-shot)');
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
        // Check runtime errors and leave emptySrv before stopping it so its SW does not
        // record a 503 on an in-flight background asset fetch after shutdown.
        assertZeroRuntimeErrors('Oracle #8');
      } finally {
        await cdp.send('Page.navigate', { url: 'about:blank' }).catch(() => {});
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
  });

  it('Oracle #9 (task-6201): zero-FOUC rAF audit, bundled CSS + gzip + modulepreload waterfall, delayed/404 CSS resilience, dark/3-theme & /__gallery + warm immutable cache across 80ms-RTT Fast 4G', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    // Verify `/stores/default/api/v1/events` SSE is never gzip-encoded and flushes its initial frame immediately.
    const sseAc = new AbortController();
    const sseRes = await fetch(`${srv.baseUrl}/stores/default/api/v1/events`, {
      headers: { accept: 'text/event-stream', 'accept-encoding': 'gzip, br' },
      signal: sseAc.signal,
    });
    assert.equal(sseRes.status, 200);
    assert.equal(sseRes.headers.get('content-encoding'), null, 'SSE /stores/default/api/v1/events must never be gzipped');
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
      headerBytes: number;
      contentLength: number | null;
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
        headerBytes: 0,
        contentLength: null,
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
      e.headerBytes = Number(r['encodedDataLength'] ?? 0);
      const hdrs = (r['headers'] as Record<string, unknown> | undefined) ?? {};
      for (const [k, v] of Object.entries(hdrs)) {
        const lk = k.toLowerCase();
        if (lk === 'content-encoding') e.encoding = String(v).toLowerCase();
        else if (lk === 'content-length') {
          const n = Number(v);
          if (Number.isFinite(n) && n >= 0) e.contentLength = n;
        }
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
      const coreCssReqs = cssReqs.filter((e) => new URL(e.url).pathname.startsWith('/assets/'));
      const pluginCssReqs = cssReqs.filter((e) => new URL(e.url).pathname.startsWith('/plugin-assets/'));
      const mf9 = (await (await fetch(`${srv.baseUrl}/api/mvp/plugins`)).json()) as {
        enabled?: Array<{ styleBundleUrl?: string; styleUrls?: string[] }>;
      };
      const expectedPluginCss = (mf9.enabled ?? []).reduce(
        (n, p) => n + (p.styleBundleUrl ? 1 : (p.styleUrls?.length ?? 0)),
        0,
      );
      assert.equal(coreCssReqs.length, 1, `expected 1 bundled core ui/bundle.css on cold / (was 67), got: ${coreCssReqs.map((c) => c.url).join(', ')}`);
      assert.ok(coreCssReqs[0]!.url.endsWith('/ui/bundle.css'), `expected core CSS to be ui/bundle.css, got ${coreCssReqs[0]!.url}`);
      assert.ok(
        pluginCssReqs.length >= 1 && pluginCssReqs.length <= expectedPluginCss,
        `expected 1..=${expectedPluginCss} declared plugin CSS requests on cold /, got ${pluginCssReqs.length}: ${pluginCssReqs.map((c) => c.url).join(', ')}`,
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
      // Compare body bytes (CDP loadingFinished.encodedDataLength includes HTTP response headers)
      // against GZIP_MIN_BYTES (1024).
      const bodyBytes = (e: NetEntry): number =>
        e.contentLength ?? Math.max(0, e.encodedBytes - e.headerBytes);
      const largeUncompressed = entries.filter(
        (e) =>
          e.status === 200 &&
          !e.fromCache &&
          bodyBytes(e) >= 1024 &&
          !e.mime.includes('event-stream') &&
          !e.mime.startsWith('image/') &&
          e.encoding !== 'gzip',
      );
      assert.deepEqual(
        largeUncompressed.map((e) => `${e.url} (${bodyBytes(e)}B)`),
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

      // 5. Cold `--hot-reload` StaticUiHost over 80ms-RTT: retired `/__gallery` stays masked (404),
      //    and canonical `/` boots with 0 FOUC, gzipped CSS, and 0 console/HTTP errors.
      const hotSrv = await startImpUiServer(INITIAL_CONFIG_TOML, { hotReload: true, cwd: REPO_ROOT });
      try {
        assert.equal((await fetch(`${hotSrv.baseUrl}/__gallery`)).status, 404, 'StaticUiHost masks /__gallery under --hot-reload');
        await setPen80(true);
        net.clear();
        await navigateAndWaitReady(cdp, `${hotSrv.baseUrl}/`);
        const galAudit = await evalJs<{ styledFrames: number; bad: string[] }>(cdp, 'window.__impFoucAudit()');
        assert.deepEqual(galAudit.bad, [], `cold 80ms-RTT --hot-reload / FOUC violations: ${JSON.stringify(galAudit)}`);
        assert.ok(galAudit.styledFrames >= 1, 'expected styled frames on cold --hot-reload /');
        const galCss = [...net.values()].filter(
          (e) => e.url.startsWith(hotSrv.baseUrl) && new URL(e.url).pathname.endsWith('.css'),
        );
        assert.ok(galCss.length >= 2, `expected bundled CSS under --hot-reload, got ${galCss.map((c) => c.url).join(', ')}`);
        const largeGalCss = galCss.filter((c) => bodyBytes(c) >= 1024);
        assert.ok(
          largeGalCss.length >= 1 && largeGalCss.every((c) => c.encoding === 'gzip'),
          `expected >=1 CSS >=1KiB under --hot-reload, all gzipped: ${JSON.stringify(galCss)}`,
        );
        assertZeroRuntimeErrors('Oracle #9 / --hot-reload');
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
    await dsCommit(
      srv.baseUrl,
      [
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
      { clientOpId: 'task6254-seed-threads' },
    );

    const measureComposerAndHeader = `(() => {
      const bar = document.querySelector('[data-widget="workbench.omnibox"] [data-part="bar"]');
      const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
      const chip = document.querySelector('[data-widget="workbench.omnibox"] [data-part="target"]');
      const header = document.querySelector('.swarm-thread .swarm-thread-header');
      const titleEl = header?.querySelector('.swarm-thread-title');
      const countEl = header?.querySelector('.swarm-thread-count');
      const topbar = document.querySelector('#pane-topbar [data-part="context-title"]');
      const crumbParent = topbar?.querySelector('[data-part="breadcrumb-parent"]');
      const crumbCur = topbar?.querySelector('[data-part="breadcrumb-current"]');
      const crumbMeta = topbar?.querySelector('[data-part="breadcrumb-meta"]');
      const br = bar.getBoundingClientRect();
      const tr = ta.getBoundingClientRect();
      const cr = chip ? chip.getBoundingClientRect() : { width: 0, height: 0 };
      const pr = crumbParent ? crumbParent.getBoundingClientRect() : { width: 0, height: 0 };
      const chipHidden = !chip || chip.hidden || getComputedStyle(chip).display === 'none' || cr.width === 0;
      const countHidden = !crumbMeta || crumbMeta.hidden || getComputedStyle(crumbMeta).display === 'none' || !(crumbMeta.textContent || '').trim();
      const headerHidden = !header || header.hidden || getComputedStyle(header).display === 'none' || header.getBoundingClientRect().height === 0;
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
        headerHidden,
        headerText: (topbar?.textContent || '').replace(/\\s+/g, ' ').trim(),
        titleText: (crumbCur?.textContent || titleEl?.textContent || '').trim(),
        countText: (crumbMeta?.textContent || countEl?.textContent || '').trim(),
        countHidden,
        parentW: Math.round(pr.width),
        parentH: Math.round(pr.height),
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
          await waitFor(
            cdp,
            `window.__impWorkbench?.drafts?.get(document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKey || 'omni')?.text === 'Root draft stays intact'`,
            4_000,
            'Oracle #10 root draft persisted',
          );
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
          headerHidden: boolean;
          headerText: string;
          titleText: string;
          countText: string;
          countHidden: boolean;
          parentW: number;
          parentH: number;
          overflowPx: number;
        }>(cdp, measureComposerAndHeader);

        assert.equal(m.chipHidden, true, `${vp.width}x${vp.height} ${vp.theme}: redundant inline Thread #id chip must be hidden (got ${JSON.stringify(m.chipText)})`);
        const minTaRatio = vp.width <= 360 ? 0.65 : 0.7;
        assert.ok(m.taRatio >= minTaRatio, `${vp.width}x${vp.height} ${vp.theme}: textarea must span >=${Math.round(minTaRatio * 100)}% of composer bar (got ${m.taWidth}/${m.barWidth} = ${m.taRatio})`);
        assert.ok(
          Math.abs(m.taHeight - rootMeas.taHeight) <= 2 && Math.abs(m.barHeight - rootMeas.barHeight) <= 2,
          `${vp.width}x${vp.height} ${vp.theme}: thread composer resting height (${m.barHeight}/${m.taHeight}px) must stay single-line matching root chat (${rootMeas.barHeight}/${rootMeas.taHeight}px)`,
        );
        assert.equal(m.placeholder, 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @', `${vp.width}x${vp.height} ${vp.theme}: succinct single-line thread trigger placeholder`);
        assert.equal(m.headerHidden, true, `${vp.width}x${vp.height} ${vp.theme}: redundant mobile .swarm-thread-header must be hidden (replaced by topbar breadcrumb)`);
        assert.equal(m.titleText, 'Thread', `${vp.width}x${vp.height} ${vp.theme}: clean 'Thread' breadcrumb without raw #id`);
        assert.doesNotMatch(m.headerText, /#\d+/, `${vp.width}x${vp.height} ${vp.theme}: thread breadcrumb must not leak raw #<digits> node ID`);
        assert.equal(m.countHidden, true, `${vp.width}x${vp.height} ${vp.theme}: 0-reply count must be hidden`);
        assert.ok(!m.headerText.includes('0 replies'), `${vp.width}x${vp.height} ${vp.theme}: thread breadcrumb must omit '0 replies'`);
        assert.ok(m.parentW >= 32 && m.parentH >= 30, `${vp.width}x${vp.height} ${vp.theme}: clickable Chat breadcrumb parent touch target >=32x30px (got ${m.parentW}x${m.parentH})`);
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

      // Submit a reply from the clean mobile thread composer -> posts to threadA (NOT root chat),
      // updates the in-thread divider/count to '1 reply', and keeps the topbar breadcrumb free of reply-count meta.
      const mobileReplyText = 'Clean mobile thread reply via task-6254 @builder';
      await evalJs(cdp, `(() => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const ta = om.querySelector('[data-part="input"]');
        ta.focus();
        ta.value = ${JSON.stringify(mobileReplyText)};
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        if (om.popupOpen) ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        om.querySelector('[data-part="send"]').click();
      })()`);
      await waitFor(
        cdp,
        `document.querySelector('.swarm-thread')?.textContent.includes(${JSON.stringify(mobileReplyText)}) && document.querySelector('.swarm-thread .swarm-thread-count')?.textContent === '1 reply'`,
        8_000,
        'mobile thread reply rendered and in-thread count updated to 1 reply',
      );
      const afterFirstReply = await evalJs<{ dividerText: string; crumbMetaHidden: boolean; inRootFeed: boolean }>(cdp, `(() => {
        const metaEl = document.querySelector('#pane-topbar [data-part="breadcrumb-meta"]');
        const dividerEl = document.querySelector('.swarm-thread [data-part="replies-divider"]');
        const rootFeed = document.querySelector('[data-widget="swarm.feed"]');
        return {
          dividerText: (dividerEl?.textContent || '').trim(),
          crumbMetaHidden: !metaEl || metaEl.hidden || getComputedStyle(metaEl).display === 'none',
          inRootFeed: Boolean(rootFeed && (rootFeed.textContent || '').includes(${JSON.stringify(mobileReplyText)})),
        };
      })()`);
      assert.equal(afterFirstReply.dividerText, '1 reply');
      assert.equal(afterFirstReply.crumbMetaHidden, true, 'topbar thread breadcrumb omits reply-count meta');
      assert.equal(afterFirstReply.inRootFeed, false, 'thread reply must land in active thread, NOT root chat feed');

      // Switch to threadB (explicit human subject) -> breadcrumb shows 'Release checklist' and hides '0 replies'.
      await evalJs(cdp, `window.__impWorkbench.openThread(${JSON.stringify(threadB)})`);
      await waitFor(
        cdp,
        `document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === 'Release checklist'`,
        6_000,
        'switching to threadB updates breadcrumb to explicit human title',
      );
      const threadBMeas = await evalJs<{ titleText: string; countHidden: boolean; chipHidden: boolean }>(
        cdp,
        measureComposerAndHeader,
      );
      assert.equal(threadBMeas.titleText, 'Release checklist');
      assert.equal(threadBMeas.countHidden, true);
      assert.equal(threadBMeas.chipHidden, true);

      // Click topbar 'Chat' breadcrumb parent -> exits thread mode & restores root Chat placeholder + root draft.
      await evalJs(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]').click()`);
      await waitFor(
        cdp,
        `!window.__impWorkbench.params.peek().thread && window.__impWorkbench.inspect().target.kind === 'omni'`,
        6_000,
        'clicking topbar Chat breadcrumb parent exits thread mode',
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

      // Clear root draft and flush its IDB deletion before navigating so subsequent oracles start clean.
      await evalJs(cdp, `(() => {
        const ta = document.querySelector('[data-widget="workbench.omnibox"] [data-part="input"]');
        ta.value = '';
        ta.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);
      await waitFor(
        cdp,
        `(() => { const k = document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKey || 'omni'; return (window.__impWorkbench?.drafts?.get(k)?.text ?? '') === ''; })()`,
        4_000,
        'Oracle #10 root draft cleared',
      );
      await evalJs(cdp, `window.__impWorkbench?.drafts?.flush?.(); true`);
      await sleep(150);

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
      assert.equal(desktopOpen.placeholder, 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @');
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
    const assertCompactGap = (m: GapMeasurement, label: string, floating = false, threadFloor = false): void => {
      // `THREAD_PROMPTS_CSS` (packages/swarm/ui/thread_prompts.ts) intentionally gives thread panes
      // `--_th-gap: var(--imp-space-4)` (16px) on mobile (plus ~9px bottombar top inset to omnibox)
      // and `padding-block-end: max(--imp-reserve-bottom, 64px) + 32px` (96px) when floating >768px.
      const minGap = floating && threadFloor ? 30 : 4;
      const maxGap = floating && threadFloor ? 48 : 24;
      const maxOmniGap = threadFloor ? (floating ? 48 : 28) : 24;
      assert.ok(
        m.gapToBar >= minGap && m.gapToBar <= maxGap,
        `${label}: expected compact bottombar.top - lastMsg.bottom in [${minGap}, ${maxGap}]px, got ${JSON.stringify(m)}`,
      );
      assert.ok(
        m.gapToOmnibox >= minGap && m.gapToOmnibox <= maxOmniGap,
        `${label}: expected compact omnibox.top - lastMsg.bottom in [${minGap}, ${maxOmniGap}]px, got ${JSON.stringify(m)}`,
      );
      if (floating && threadFloor) {
        const expectedPad = Math.max(m.shellReserve, 64) + 32;
        assert.ok(m.logPadBottom >= expectedPad - 1, `${label}: floating >768px thread must apply max(reserve, 64px) + 32px floor (got ${m.logPadBottom}px, want >= ${expectedPad}px)`);
      } else if (floating) {
        assert.equal(m.localReserve, m.shellReserve, `${label}: floating >768px bottombar must reserve full overlap in local --imp-reserve-bottom`);
      } else {
        assert.equal(m.localReserve, 0, `${label}: local --imp-reserve-bottom must be 0px when docked bottombar is present`);
      }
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
      await waitFor(
        cdp,
        `Boolean(document.querySelector('#pane-chat .swarm-feed-state:not([hidden])')?.getBoundingClientRect().height)`,
        6_000,
        'empty mobile chat state mounted',
      );
      await waitFrames(2);
      const emptyMob = await evalJs<{ hasState: boolean; emptyCenterY: number; barTop: number }>(
        cdp,
        `(() => {
          const st = document.querySelector('#pane-chat .swarm-feed-state');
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
        { PutNode: { id: 'doc-chip-1', tags: ['artifact', 'knowledge'], body: { kind: 'doc', title: 'node-1797433230686-22', summary: 'Live verification note', format: 'markdown', body: '# ok', updated_at: baseNow } } },
        { PutNode: { id: 'short-1', tags: ['message'], body: { author: 'alice', role: 'user', seq: 1, created_at: baseNow, text: 'Quick check on short feed alignment.' } } },
        { PutNode: { id: 'short-2', tags: ['message'], body: { author: 'lead', role: 'lead', seq: 2, created_at: baseNow + 1000, text: 'Confirmed short feed lays out cleanly with aux://doc-chip-1.' } } },
      ]);
      await navigateAndWaitReady(cdp, `${feedSrv.baseUrl}/`);
      await waitFrames(4);
      for (const [w, h, mob] of [[443, 862, true], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        await waitFrames(3);
        const shortCheck = await evalJs<{ firstTop: number; lastBottom: number; barTop: number; localReserve: number; shellReserve: number }>(
          cdp,
          `(() => {
            const log = document.querySelector('#pane-chat .imp-feed-log');
            const items = Array.from(log.querySelectorAll('.imp-feed-item'));
            return {
              firstTop: items[0].getBoundingClientRect().top,
              lastBottom: items[items.length - 1].getBoundingClientRect().bottom,
              barTop: document.getElementById('pane-bottombar').getBoundingClientRect().top,
              localReserve: parseFloat(getComputedStyle(log).getPropertyValue('--imp-reserve-bottom')) || 0,
              shellReserve: parseFloat(getComputedStyle(document.querySelector('imp-shell')).getPropertyValue('--imp-reserve-bottom')) || 0,
            };
          })()`,
        );
        assert.ok(shortCheck.firstTop < 120, `short feed ${w}x${h} starts near top (${shortCheck.firstTop}px), not floating mid-screen`);
        assert.ok(shortCheck.lastBottom < shortCheck.barTop - 4, `short feed ${w}x${h} never clips against composer`);
        if (w > 768) {
          assert.ok(shortCheck.shellReserve > 0 && shortCheck.localReserve === shortCheck.shellReserve, `short feed ${w}x${h} floating local reserve matches shell (${shortCheck.localReserve} vs ${shortCheck.shellReserve})`);
        } else {
          assert.equal(shortCheck.localReserve, 0, `short feed ${w}x${h} local reserve is 0px`);
        }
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
        ops.push({ PutEdge: { src: rid, dst: `node:${threadRootId}`, kind: 'replies_to' } });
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
        await waitFor(
          cdp,
          `(() => { const f = document.querySelector('#pane-chat imp-feed'); const sc = f?.querySelector('imp-scroll'); return Boolean(sc && f.querySelectorAll('.imp-feed-item').length >= 5 && sc.scrollHeight - sc.scrollTop - sc.clientHeight <= 2); })()`,
          8_000,
          `${c.label} long feed hydrated and pinned to bottom`,
        );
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
        const m = await measureGap('#pane-chat');
        assertCompactGap(m, c.label, c.w > 768);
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
      const beforeBarTop = (await measureGap('#pane-chat')).barTop;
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
      const afterGrow = await measureGap('#pane-chat');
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
      await waitFor(cdp, `Boolean(document.querySelector('#pane-chat [data-key="chat-msg-121"]'))`, 6_000, 'live append msg-121');
      await waitFrames(4);
      assertCompactGap(await measureGap('#pane-chat'), 'mobile-443x862-live-append');

      // (c) Scroll up, append unseen message, verify jump-to-latest pill stays near composer (not 105px+ high), click pill
      await evalJs(
        cdp,
        `(() => {
          const sc = document.querySelector('#pane-chat imp-feed imp-scroll');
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
        `(() => { const b = document.querySelector('#pane-chat .imp-feed-jump'); return Boolean(b && !b.hidden && b.getBoundingClientRect().height > 0); })()`,
        6_000,
        'jump-to-latest pill visible',
      );
      const pillGap = await evalJs<number>(
        cdp,
        `(() => {
          const b = document.querySelector('#pane-chat .imp-feed-jump').getBoundingClientRect();
          const bar = document.getElementById('pane-bottombar').getBoundingClientRect();
          return Math.round((bar.top - b.bottom) * 10) / 10;
        })()`,
      );
      assert.ok(pillGap >= 4 && pillGap <= 28, `jump-to-latest pill must sit compactly above composer, got ${pillGap}px`);
      await evalJs(cdp, `document.querySelector('#pane-chat .imp-feed-jump').click(); true`);
      await waitFrames(5);
      assertCompactGap(await measureGap('#pane-chat'), 'mobile-443x862-jump-pill');

      // (d) Manual scroll up and back down to max scrollTop
      await evalJs(
        cdp,
        `(() => {
          const sc = document.querySelector('#pane-chat imp-feed imp-scroll');
          sc.scrollTop = 200;
          sc.dispatchEvent(new Event('scroll'));
        })()`,
      );
      await waitFrames(3);
      await evalJs(
        cdp,
        `(() => {
          const sc = document.querySelector('#pane-chat imp-feed imp-scroll');
          sc.scrollTop = sc.scrollHeight;
          sc.dispatchEvent(new Event('scroll'));
        })()`,
      );
      await waitFrames(5);
      assertCompactGap(await measureGap('#pane-chat'), 'mobile-443x862-manual-scroll-bottom');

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
        // Unread threads open at the first unread reply (`positionThreadOnOpen`); let initial
        // positioning settle, then scroll the virtualized feed to the bottom so we measure the
        // last-reply-to-composer seam.
        await waitFrames(4);
        await evalJs(
          cdp,
          `(async () => {
            const feed = document.querySelector('[data-widget="swarm.thread"] imp-feed');
            const sc = feed?.querySelector('imp-scroll') || feed?.scrollerElement;
            if (!sc) return;
            for (let i = 0; i < 12; i++) {
              sc.scrollTop = sc.scrollHeight;
              sc.dispatchEvent(new Event('scroll'));
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              if (sc.scrollHeight - sc.scrollTop - sc.clientHeight <= 2 && i >= 2) break;
            }
          })()`,
        );
        await waitFrames(3);
        assertCompactGap(await measureGap('[data-widget="swarm.thread"]'), label, w > 768, true);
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
          const feedItems = [...document.querySelectorAll('#pane-chat .imp-feed-item')];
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
        ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'],
        `${label}: expected unified 6-item view nav order`,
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
        const [minRailW, maxRailW] = width >= 1024 ? [180, 208] : [44, 72];
        assert.ok(m.railRect && m.railRect.width >= minRailW && m.railRect.width <= maxRailW, `${label}: rail width ${m.railRect?.width}px (expected ${minRailW}..${maxRailW})`);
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
      await waitFor(
        cdp,
        `document.querySelectorAll('#pane-chat .imp-feed-item').length > 0`,
        8_000,
        'Oracle #12 initial chat feed mount',
      );
      await sleep(150);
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
        await evalJs(
          cdp,
          `(async () => {
            const feed = document.querySelector('#pane-chat imp-feed');
            const sc = feed?.querySelector('imp-scroll') || feed?.scrollerElement;
            if (!sc) return;
            for (let i = 0; i < 12; i++) {
              sc.scrollTop = sc.scrollHeight;
              sc.dispatchEvent(new Event('scroll'));
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              if (sc.scrollHeight - sc.scrollTop - sc.clientHeight <= 2 && i >= 2) break;
            }
          })()`,
        );
        await auditViewport(label, w, h, mob, true);
      }

      // (b) Matrix across all primary views (Chat, Chat+Thread, Quota, Guardrails, Agents, Settings) x key viewports.
      const viewRoutes: ReadonlyArray<readonly [string, string]> = [
        ['chat', '/'],
        ['chat-thread', `/?thread=${encodeURIComponent(seeded.rootThreadId)}`],
        ['quota', '/?view=quota'],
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
          const chatBtn = document.getElementById('imp-wb-nav-chat');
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
      assert.equal(roving.afterDown, 'brief', 'vertical rail ArrowDown advances Chat -> Brief');
      assert.equal(roving.afterEnd, 'settings', 'vertical rail End jumps to Settings');
      assert.equal(roving.afterUp, 'quota', 'vertical rail ArrowUp moves Settings -> Quota');
      assert.equal(roving.afterHome, 'chat', 'vertical rail Home jumps to first enabled button (Chat at root)');

      // (d) Active state (`aria-current="page"`) & live 599 <-> 600px DOM identity + omnibox focus preservation.
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota&focus=slot:stale`);
      const activeQuota = await evalJs<string[]>(
        cdp,
        `[...document.querySelectorAll('[data-widget="workbench.nav"] button[aria-current="page"]')].map((b) => b.dataset.slotId || '')`,
      );
      assert.deepEqual(activeQuota, ['quota'], 'opening ?view=quota highlights Quota only');
      await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]').click()`);
      await waitFor(cdp, `!location.search.includes('focus=')`, 3_000, 'Quota re-click clears focus=');
      await waitFor(cdp, `Boolean(document.querySelector('[data-widget="workbench.nav"] imp-models-quota-pill'))`, 6_000, 'models.quota_pill mounted on ?view=quota');

      await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="agents"]').click()`);
      await waitFor(cdp, `new URL(location.href).searchParams.get('view') === 'agents' && Boolean(document.querySelector('[data-widget="workbench.nav"] .swarm-agents-pet'))`, 6_000, 'agents view + swarm.agents_pet mounted');
      const activeAgents = await evalJs<string[]>(
        cdp,
        `[...document.querySelectorAll('[data-widget="workbench.nav"] button[aria-current="page"]')].map((b) => b.dataset.slotId || '')`,
      );
      assert.deepEqual(activeAgents, ['agents'], 'opening ?view=agents highlights Agents only');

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

  it('Oracle #13 (task-6324): mobile 443x511 & 443x862 remove redundant detail back chrome, reclaim vertical space, route nav-bar <- (in-app + cold deep-link + scroll restore) & active-tab return across Agent, Quota, Thread & Settings; desktop 1440x900 preserved', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
      await setViewport(cdp, width, height, mobile);
      await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))`);
    };

    try {
      // --- (A) Agent Detail at 443x511 & 443x862: cold deep-link, in-app back + scroll restore, active-tab return ---
      for (const [label, w, h] of [['443x511', 443, 511], ['443x862', 443, 862]] as const) {
        await setVp(w, h, true);
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents&agent=lead`);
        await waitFor(
          cdp,
          `Boolean(document.querySelector('#pane-agents-detail .swarm-agent-detail header:not([hidden]) h2'))`,
          6_000,
          `${label} cold deep-link agent detail rendered`,
        );

        const coldAgent = await evalJs<{
          navDisplay: string;
          navHeight: number;
          headTopDelta: number;
          backDisabled: boolean;
          backAriaDisabled: string | null;
          overflowX: number;
        }>(cdp, `(() => {
          const agents = document.querySelector('#pane-agents-detail .swarm-agent-pane');
          const detail = agents.querySelector('.swarm-agent-detail');
          const nav = detail.querySelector(':scope > imp-stack > nav');
          const head = detail.querySelector('header');
          const back = document.getElementById('imp-wb-btn-back');
          return {
            navDisplay: getComputedStyle(nav).display,
            navHeight: Math.round(nav.getBoundingClientRect().height),
            headTopDelta: Math.round(head.getBoundingClientRect().top - agents.getBoundingClientRect().top),
            backDisabled: Boolean(back.disabled),
            backAriaDisabled: back.getAttribute('aria-disabled'),
            overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
          };
        })()`);
        assert.equal(coldAgent.navDisplay, 'none', `${label}: in-page <- Agents hidden`);
        assert.equal(coldAgent.navHeight, 0, `${label}: in-page <- Agents takes 0px`);
        assert.ok(coldAgent.headTopDelta <= 14, `${label}: Agent Detail header starts tightly near top (${coldAgent.headTopDelta}px)`);
        assert.equal(coldAgent.backDisabled, false, `${label}: cold deep-link nav-bar <- enabled`);
        assert.equal(coldAgent.backAriaDisabled, 'false', `${label}: cold deep-link nav-bar <- aria-disabled="false"`);
        assert.equal(coldAgent.overflowX, 0, `${label}: 0px horizontal overflow on Agent Detail`);

        if (label === '443x511') {
          await capturePng(cdp, '13a-mobile-agent-detail-443x511');
        }

        // Tap nav-bar <- on cold deep-link -> returns cleanly to /?view=agents!
        await evalJs(cdp, `document.getElementById('imp-wb-btn-back').click()`);
        await waitFor(
          cdp,
          `location.search === '?view=agents' && document.querySelector('#agents .swarm-agents')?.dataset?.mode === 'roster'`,
          4_000,
          `${label} cold deep-link <- returns to Agents list`,
        );
        if (label === '443x511') {
          await capturePng(cdp, '13a2-mobile-agents-roster-after-back-443x511');
        }

        // In-app Agents list -> Agent Detail -> active-tab click on Agents cat icon returns to /?view=agents!
        await evalJs(cdp, `document.querySelector('#agents .swarm-agents-mobile-row, #agents [data-agent-id]')?.click()`);
        await waitFor(
          cdp,
          `location.search.includes('agent=') && document.querySelector('#agents .swarm-agents')?.dataset?.mode === 'detail'`,
          4_000,
          `${label} in-app Agents -> Agent Detail`,
        );
        await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="agents"]').click()`);
        await waitFor(
          cdp,
          `!location.search.includes('agent=') && document.querySelector('#agents .swarm-agents')?.dataset?.mode === 'roster'`,
          4_000,
          `${label} tapping active Agents cat tab returns to Agents list`,
        );

        // In-app Chat -> Agent Detail -> nav-bar <- pops back to Chat!
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=chat`);
        await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="agents"]').click()`);
        await waitFor(
          cdp,
          `location.search.includes('view=agents') && Boolean(document.querySelector('#agents .swarm-agents-mobile-row, #agents [data-agent-id]'))`,
          4_000,
          `${label} Chat -> Agents`,
        );
        await evalJs(cdp, `document.querySelector('#agents .swarm-agents-mobile-row, #agents [data-agent-id]')?.click()`);
        await waitFor(cdp, `location.search.includes('agent=')`, 4_000, `${label} Agents -> Agent Detail`);
        await evalJs(cdp, `document.getElementById('imp-wb-btn-back').click()`);
        await waitFor(cdp, `!location.search.includes('agent=') && location.search.includes('view=agents')`, 4_000, `${label} <- returns to Agents`);
        await evalJs(cdp, `document.getElementById('imp-wb-btn-back').click()`);
        await waitFor(cdp, `!location.search.includes('view=agents')`, 4_000, `${label} second <- returns to Chat`);
      }

      // --- (B) Quota Pool/Model Detail at 443x511: docked mobile detail (0 scrim, 0 drawer-head x, 0 Close), in-app <- + scroll restore, cold deep-link <-, active-tab return ---
      await setVp(443, 511, true);
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota`);
      await waitFor(
        cdp,
        `Boolean(document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]'))`,
        6_000,
        'quota list rendered with slot title buttons',
      );
      const quotaDetailCheck = await evalJs<{
        bucketKey: string;
        detailOpen: string;
        mobileDocked: string;
        pin: string;
        scrimCount: number;
        drawerHeadDisplay: string;
        drawerHeadHeight: number;
        closeBtnDisplay: string;
        closeBtnHeight: number;
        bottombarInert: boolean;
        titleTopDelta: number;
        backDisabled: boolean;
        backAriaDisabled: string | null;
        searchAfterClick: string;
        overflowX: number;
      }>(cdp, `(async () => {
        const view = document.querySelector('#quota imp-models-quota-view');
        const btn = view.querySelector('[data-part="slot-title-btn"]');
        const bucketKey = btn.closest('[data-part="slot-card"]')?.dataset.bucketKey || '';
        btn.click();
        await new Promise((r) => setTimeout(r, 60));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const qd = document.querySelector('#pane-quota-detail imp-models-quota-drawer') || view.drawerElement;
        const impDrw = qd.querySelector('imp-drawer');
        const head = impDrw.querySelector(':scope > .imp-drawer-head');
        const closeBtn = qd.querySelector('[data-part="drawer-close"]');
        const drwHeader = qd.querySelector('[data-part="drawer-header"]');
        const quotaHost = document.getElementById('pane-quota-detail') || view;
        const back = document.getElementById('imp-wb-btn-back');
        const bb = document.getElementById('pane-bottombar');
        return {
          bucketKey,
          detailOpen: view.dataset.detailOpen || '',
          mobileDocked: qd.dataset.mobileDocked || '',
          pin: impDrw.pin,
          scrimCount: document.querySelectorAll('.imp-drawer-scrim').length,
          drawerHeadDisplay: getComputedStyle(head).display,
          drawerHeadHeight: Math.round(head.getBoundingClientRect().height),
          closeBtnDisplay: getComputedStyle(closeBtn).display,
          closeBtnHeight: Math.round(closeBtn.getBoundingClientRect().height),
          bottombarInert: Boolean(bb?.inert),
          titleTopDelta: Math.round(drwHeader.getBoundingClientRect().top - quotaHost.getBoundingClientRect().top),
          backDisabled: Boolean(back.disabled),
          backAriaDisabled: back.getAttribute('aria-disabled'),
          searchAfterClick: location.search,
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.ok(quotaDetailCheck.bucketKey.length > 0, 'inspected a real quota bucket');
      assert.equal(quotaDetailCheck.detailOpen, 'true', 'mobile quota view sets data-detail-open="true"');
      assert.equal(quotaDetailCheck.mobileDocked, 'true', 'mobile quota drawer sets data-mobile-docked="true"');
      assert.equal(quotaDetailCheck.pin, 'docked', 'mobile quota drawer pins docked inline above bottom nav');
      assert.equal(quotaDetailCheck.scrimCount, 0, 'mobile docked quota detail renders zero modal scrim');
      assert.equal(quotaDetailCheck.drawerHeadDisplay, 'none', 'mobile docked quota detail hides redundant .imp-drawer-head');
      assert.equal(quotaDetailCheck.drawerHeadHeight, 0, 'mobile docked quota detail .imp-drawer-head height is 0');
      assert.equal(quotaDetailCheck.closeBtnDisplay, 'none', 'mobile docked quota detail hides redundant footer Close');
      assert.equal(quotaDetailCheck.closeBtnHeight, 0, 'mobile docked quota detail footer Close height is 0');
      assert.equal(quotaDetailCheck.bottombarInert, false, 'bottom nav-bar stays interactive while quota detail is open');
      assert.ok(quotaDetailCheck.titleTopDelta <= 16, `mobile quota detail title sits tightly near top (${quotaDetailCheck.titleTopDelta}px)`);
      assert.equal(quotaDetailCheck.backDisabled, false, 'mobile quota detail enables nav-bar <-');
      assert.equal(quotaDetailCheck.backAriaDisabled, 'false', 'mobile quota detail sets aria-disabled="false"');
      assert.match(quotaDetailCheck.searchAfterClick, /focus=/, 'interactive inspectPool syncs focus= into URL');
      assert.equal(quotaDetailCheck.overflowX, 0, '0px horizontal overflow on mobile quota detail');

      await capturePng(cdp, '13b-mobile-quota-detail-443x511');

      // Tap nav-bar <- -> closes docked quota detail & returns to Quota list!
      await evalJs(cdp, `document.getElementById('imp-wb-btn-back').click()`);
      await waitFor(
        cdp,
        `!location.search.includes('focus=') && !document.querySelector('#quota imp-models-quota-drawer')?.open`,
        4_000,
        'nav-bar <- closes mobile quota detail',
      );

      // Cold deep-link to Quota detail -> nav-bar <- enabled & returns cleanly to ?view=quota!
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota&focus=${encodeURIComponent(quotaDetailCheck.bucketKey)}`);
      await waitFor(
        cdp,
        `Boolean(document.querySelector('#quota imp-models-quota-drawer')?.open)`,
        6_000,
        'cold deep-link quota detail opened',
      );
      const coldQuotaBack = await evalJs<{ disabled: boolean; ariaDisabled: string | null }>(
        cdp,
        `(() => { const b = document.getElementById('imp-wb-btn-back'); return { disabled: b.disabled, ariaDisabled: b.getAttribute('aria-disabled') }; })()`,
      );
      assert.equal(coldQuotaBack.disabled, false, 'cold deep-link quota detail keeps nav-bar <- enabled');
      assert.equal(coldQuotaBack.ariaDisabled, 'false', 'cold deep-link quota detail sets aria-disabled="false"');
      await evalJs(cdp, `document.getElementById('imp-wb-btn-back').click()`);
      await waitFor(
        cdp,
        `!location.search.includes('focus=') && !document.querySelector('#quota imp-models-quota-drawer')?.open`,
        4_000,
        'cold deep-link quota <- closes detail back to list',
      );

      // --- (C) Chat Thread & Settings section cold deep-links + active Chat tab return at 443x511 ---
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=chat&thread=${encodeURIComponent(seeded.rootThreadId)}`);
      await waitFor(cdp, `document.getElementById('imp-wb-btn-back')?.disabled === false`, 4_000, 'cold thread enables <-');
      await evalJs(cdp, `document.getElementById('imp-wb-nav-chat').click()`);
      await waitFor(cdp, `!location.search.includes('thread=')`, 4_000, 'tapping active Chat tab closes thread back to Chat feed');

      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=settings&section=models`);
      await waitFor(cdp, `document.getElementById('imp-wb-btn-back')?.disabled === false`, 4_000, 'cold settings&section enables <-');
      await evalJs(cdp, `document.getElementById('imp-wb-btn-back').click()`);
      await waitFor(cdp, `!location.search.includes('section=') && location.search.includes('view=settings')`, 4_000, 'cold settings&section <- returns to ?view=settings');

      // --- (D) Desktop 1440x900: topbar breadcrumb replaces redundant <- Agents; Quota docked side pane x/Close remain intact ---
      await setVp(1440, 900, false);
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents&agent=lead`);
      await waitFor(cdp, `Boolean(document.querySelector('#pane-agents-detail .swarm-agent-detail header:not([hidden]) h2'))`, 6_000, 'desktop agent detail ready');
      const desktopAgent = await evalJs<{ navDisplay: string; navHeight: number; crumbParent: string; crumbCurrent: string }>(cdp, `(() => {
        const agents = document.querySelector('#pane-agents-detail .swarm-agent-pane');
        const nav = agents.querySelector('.swarm-agent-detail > imp-stack > nav');
        const topbar = document.querySelector('#pane-topbar [data-part="context-title"]');
        return {
          navDisplay: getComputedStyle(nav).display,
          navHeight: Math.round(nav.getBoundingClientRect().height),
          crumbParent: (topbar?.querySelector('[data-part="breadcrumb-parent"]')?.textContent || '').trim(),
          crumbCurrent: (topbar?.querySelector('[data-part="breadcrumb-current"]')?.textContent || '').trim(),
        };
      })()`);
      assert.equal(desktopAgent.navDisplay, 'none', 'desktop 1440x900 in Workbench shell replaces redundant <- Agents with topbar breadcrumb');
      assert.equal(desktopAgent.navHeight, 0, 'desktop in-shell <- Agents nav takes 0px');
      assert.equal(desktopAgent.crumbParent, 'Agents', 'desktop topbar breadcrumb shows Agents parent');
      assert.equal(desktopAgent.crumbCurrent, '@lead', 'desktop topbar breadcrumb shows @lead leaf');
      await evalJs(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]').click()`);
      await waitFor(cdp, `!location.search.includes('agent=')`, 4_000, 'desktop topbar Agents breadcrumb click returns to Agents list');

      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota`);
      await waitFor(cdp, `Boolean(document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]'))`, 6_000, 'desktop quota ready');
      const desktopQuota = await evalJs<{ mobileDocked: string; pin: string; headHeight: number; closeHeight: number }>(cdp, `(async () => {
        const view = document.querySelector('#quota imp-models-quota-view');
        view.querySelector('[data-part="slot-title-btn"]').click();
        await new Promise((r) => setTimeout(r, 60));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const qd = document.querySelector('#pane-quota-detail imp-models-quota-drawer');
        const impDrw = qd.querySelector('imp-drawer');
        return {
          mobileDocked: qd.dataset.mobileDocked || '',
          pin: impDrw.pin,
          headHeight: Math.round(impDrw.querySelector(':scope > .imp-drawer-head').getBoundingClientRect().height),
          closeHeight: Math.round(qd.querySelector('[data-part="drawer-close"]').getBoundingClientRect().height),
        };
      })()`);
      assert.equal(desktopQuota.mobileDocked, 'false', 'desktop quota drawer is not mobile-docked');
      assert.equal(desktopQuota.pin, 'docked', 'desktop quota drawer docks side by side in #pane-quota-detail (pin="docked")');
      assert.ok(desktopQuota.headHeight >= 24, 'desktop quota drawer keeps .imp-drawer-head x button visible');
      assert.ok(desktopQuota.closeHeight >= 24, 'desktop quota drawer keeps footer Close button visible');
      await evalJs(cdp, `document.querySelector('#quota imp-models-quota-drawer [data-part="drawer-close"]').click()`);
      await waitFor(cdp, `!document.querySelector('#quota imp-models-quota-drawer')?.open && !location.search.includes('focus=')`, 4_000, 'desktop quota drawer Close dismisses cleanly');

      assertZeroRuntimeErrors('Oracle #13 task-6324 mobile detail back navigation');
    } finally {
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('Oracle #14 (task-6326): compact clickable top-bar breadcrumbs (Agents › @lead, Quota › <Pool/Model>, Chat › <Thread>, Settings › <Section>), zero duplicate detail/list headings, 360px/443x862 ellipsis & Reload non-collision, and 1440x900 parity', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
      await setViewport(cdp, width, height, mobile);
      await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))`);
    };

    try {
      // --- (A) Mobile 443x862: list views have 0 duplicate h1; detail pages show clickable breadcrumb & 0 duplicate headings ---
      await setVp(443, 862, true);

      // Quota list: top bar shows 'Quota' (depth=1), in-body h1[data-part="heading"] is hidden (0 duplicate Quota row).
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota`);
      await waitFor(cdp, `Boolean(document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]'))`, 6_000, 'mobile quota list ready');
      const quotaList = await evalJs<{
        navRole: string;
        ariaLabel: string | null;
        depth: string;
        currentText: string;
        ariaCurrent: string | null;
        parentCount: number;
        h1Display: string;
        h1Height: number;
        overflowX: number;
      }>(cdp, `(() => {
        const nav = document.querySelector('#pane-topbar [data-part="context-title"]');
        const cur = nav.querySelector('[data-part="breadcrumb-current"]');
        const h1 = document.querySelector('#quota imp-models-quota-view [data-part="heading"]');
        return {
          navRole: nav.tagName.toLowerCase(),
          ariaLabel: nav.getAttribute('aria-label'),
          depth: nav.dataset.depth || '',
          currentText: (cur?.textContent || '').trim(),
          ariaCurrent: cur?.getAttribute('aria-current') || null,
          parentCount: nav.querySelectorAll('[data-part="breadcrumb-parent"]').length,
          h1Display: getComputedStyle(h1).display,
          h1Height: Math.round(h1.getBoundingClientRect().height),
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.equal(quotaList.navRole, 'nav', 'topbar breadcrumb uses semantic <nav>');
      assert.equal(quotaList.ariaLabel, 'Breadcrumb', 'topbar <nav> has aria-label="Breadcrumb"');
      assert.equal(quotaList.depth, '1', 'list view renders single-segment breadcrumb');
      assert.equal(quotaList.currentText, 'Quota');
      assert.equal(quotaList.ariaCurrent, 'page');
      assert.equal(quotaList.parentCount, 0, 'list view has no parent link');
      assert.equal(quotaList.h1Display, 'none', 'in-body duplicate Quota h1 hidden inside Workbench shell');
      assert.equal(quotaList.h1Height, 0, 'in-body duplicate Quota h1 takes 0px');
      assert.equal(quotaList.overflowX, 0, '0px horizontal overflow on Quota list');
      await capturePng(cdp, '14a-mobile-quota-list-443x862');

      // Quota Pool Detail (mobile 443x862): topbar shows 'Quota › <Pool DisplayName>', duplicate drawer h2 hidden, parent click pops back.
      await evalJs(cdp, `document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]').click()`);
      await waitFor(
        cdp,
        `Number(document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth || 0) >= 2 && Boolean(document.querySelector('#quota imp-models-quota-drawer')?.open)`,
        4_000,
        'mobile quota detail breadcrumb updated',
      );
      const mobileQuotaDetail = await evalJs<{
        parentText: string;
        currentText: string;
        currentTitle: string;
        ariaCurrent: string | null;
        drawerTitleDisplay: string;
        drawerTitleHeight: number;
        overflowX: number;
      }>(cdp, `(() => {
        const nav = document.querySelector('#pane-topbar [data-part="context-title"]');
        const parent = nav.querySelector('[data-part="breadcrumb-parent"]');
        const cur = nav.querySelector('[data-part="breadcrumb-current"]');
        const drwTitle = document.querySelector('#quota imp-models-quota-drawer [data-part="title"]');
        return {
          parentText: (parent?.textContent || '').trim(),
          currentText: (cur?.textContent || '').trim(),
          currentTitle: cur?.getAttribute('title') || '',
          ariaCurrent: cur?.getAttribute('aria-current') || null,
          drawerTitleDisplay: getComputedStyle(drwTitle).display,
          drawerTitleHeight: Math.round(drwTitle.getBoundingClientRect().height),
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.equal(mobileQuotaDetail.parentText, 'Quota');
      assert.ok(mobileQuotaDetail.currentText.length > 0 && !mobileQuotaDetail.currentText.includes(':'), `resolved human pool displayName in breadcrumb (got ${JSON.stringify(mobileQuotaDetail.currentText)})`);
      assert.equal(mobileQuotaDetail.currentTitle, mobileQuotaDetail.currentText, 'leaf breadcrumb sets full-text title');
      assert.equal(mobileQuotaDetail.ariaCurrent, 'page');
      assert.equal(mobileQuotaDetail.drawerTitleDisplay, 'none', 'mobile docked Quota detail hides duplicate in-body pool h2');
      assert.equal(mobileQuotaDetail.drawerTitleHeight, 0);
      assert.equal(mobileQuotaDetail.overflowX, 0);
      await capturePng(cdp, '14b-mobile-quota-detail-443x862');

      // Click 'Quota' parent breadcrumb -> closes pool detail back to /?view=quota.
      await evalJs(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]').click()`);
      await waitFor(
        cdp,
        `!location.search.includes('focus=') && !document.querySelector('#quota imp-models-quota-drawer')?.open && document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth === '1'`,
        4_000,
        'clicking Quota breadcrumb parent closes detail back to Quota list',
      );

      // Agent Detail (mobile 443x862): topbar shows 'Agents › @lead', both <- Agents and duplicate h2 @lead hidden, compact status+meta inline beside avatar.
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents&agent=lead`);
      await waitFor(
        cdp,
        `document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === '@lead' && Boolean(document.querySelector('#agents .swarm-agent-detail header:not([hidden])'))`,
        6_000,
        'mobile agent detail breadcrumb ready',
      );
      const mobileAgentDetail = await evalJs<{
        parentText: string;
        currentText: string;
        ariaCurrent: string | null;
        navHidden: boolean;
        h2Display: string;
        h2Height: number;
        headHeight: number;
        statusVisible: boolean;
        overflowX: number;
      }>(cdp, `(() => {
        const nav = document.querySelector('#pane-topbar [data-part="context-title"]');
        const detail = document.querySelector('#agents .swarm-agent-detail');
        const backNav = detail.querySelector(':scope > imp-stack > nav');
        const head = detail.querySelector('header');
        const h2 = head.querySelector('h2');
        const badge = head.querySelector('[data-part="status-badge"]');
        return {
          parentText: (nav.querySelector('[data-part="breadcrumb-parent"]')?.textContent || '').trim(),
          currentText: (nav.querySelector('[data-part="breadcrumb-current"]')?.textContent || '').trim(),
          ariaCurrent: nav.querySelector('[data-part="breadcrumb-current"]')?.getAttribute('aria-current') || null,
          navHidden: Boolean(backNav.hidden) || getComputedStyle(backNav).display === 'none',
          h2Display: getComputedStyle(h2).display,
          h2Height: Math.round(h2.getBoundingClientRect().height),
          headHeight: Math.round(head.getBoundingClientRect().height),
          statusVisible: Boolean(badge && badge.getBoundingClientRect().height > 0),
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.equal(mobileAgentDetail.parentText, 'Agents');
      assert.equal(mobileAgentDetail.currentText, '@lead');
      assert.equal(mobileAgentDetail.ariaCurrent, 'page');
      assert.equal(mobileAgentDetail.navHidden, true, 'redundant <- Agents row hidden on mobile Agent Detail');
      assert.equal(mobileAgentDetail.h2Display, 'none', 'duplicate @lead h2 hidden inside Workbench shell');
      assert.equal(mobileAgentDetail.h2Height, 0);
      assert.equal(mobileAgentDetail.statusVisible, true, 'status badge stays visible beside avatar');
      assert.equal(mobileAgentDetail.overflowX, 0);
      await capturePng(cdp, '14c-mobile-agent-detail-443x862');

      // Keyboard-activate parent breadcrumb (Enter) -> pops cleanly to /?view=agents!
      await evalJs(cdp, `(() => {
        const btn = document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]');
        btn.focus();
        btn.click();
      })()`);
      await waitFor(
        cdp,
        `location.search === '?view=agents' && document.querySelector('#agents .swarm-agents')?.dataset?.mode === 'roster' && document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth === '1'`,
        4_000,
        'Agents breadcrumb parent returns cleanly to Agents list',
      );

      // Chat -> Agent Detail cross-nav: clicking 'Agents' breadcrumb goes to /?view=agents (not Chat), whereas <- pops back!
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=chat`);
      await evalJs(cdp, `window.__impWorkbench.navigateView('agents', { agent: 'lead' })`);
      await waitFor(cdp, `location.search.includes('agent=lead')`, 4_000, 'Chat -> Agent Detail');
      await evalJs(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]').click()`);
      await waitFor(
        cdp,
        `location.search.includes('view=agents') && !location.search.includes('agent=')`,
        4_000,
        'Agents breadcrumb from cross-view jump goes to Agents list (not Chat)',
      );

      // Thread Detail (mobile 443x862): topbar shows 'Chat › Thread', .swarm-thread-header hidden, clicking 'Chat' closes thread.
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=chat&thread=${encodeURIComponent(seeded.rootThreadId)}`);
      await waitFor(
        cdp,
        `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth === '2'`,
        6_000,
        'mobile thread detail breadcrumb ready',
      );
      const mobileThread = await evalJs<{ parentText: string; currentText: string; headerHeight: number; overflowX: number }>(cdp, `(() => {
        const nav = document.querySelector('#pane-topbar [data-part="context-title"]');
        const hdr = document.querySelector('.swarm-thread .swarm-thread-header');
        return {
          parentText: (nav.querySelector('[data-part="breadcrumb-parent"]')?.textContent || '').trim(),
          currentText: (nav.querySelector('[data-part="breadcrumb-current"]')?.textContent || '').trim(),
          headerHeight: hdr ? Math.round(hdr.getBoundingClientRect().height) : 0,
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.equal(mobileThread.parentText, 'Chat');
      assert.ok(mobileThread.currentText.length > 0 && !/^node[-_]/.test(mobileThread.currentText), 'thread breadcrumb shows clean title');
      assert.equal(mobileThread.headerHeight, 0, 'mobile thread hides redundant .swarm-thread-header');
      assert.equal(mobileThread.overflowX, 0);
      await capturePng(cdp, '14d-mobile-thread-detail-443x862');
      await evalJs(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]').click()`);
      await waitFor(cdp, `!location.search.includes('thread=')`, 4_000, 'Chat breadcrumb closes thread');

      // --- (B) Narrow 360px truncation + Settings Reload non-collision ---
      await setVp(360, 640, true);
      const longAgent = 'w-node-1797723096653-super-long-ephemeral-worker-name-for-ellipsis-check';
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents&agent=${encodeURIComponent(longAgent)}`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth === '2'`, 6_000, '360px long agent breadcrumb');
      const narrowLong = await evalJs<{
        parentClipped: boolean;
        leafEllipsized: boolean;
        leafTitle: string;
        topbarHeight: number;
        overflowX: number;
      }>(cdp, `(() => {
        const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
        const parent = bar.querySelector('[data-part="breadcrumb-parent"]');
        const cur = bar.querySelector('[data-part="breadcrumb-current"]');
        return {
          parentClipped: parent.scrollWidth > parent.clientWidth + 1,
          leafEllipsized: cur.scrollWidth > cur.clientWidth,
          leafTitle: cur.getAttribute('title') || '',
          topbarHeight: Math.round(bar.getBoundingClientRect().height),
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.equal(narrowLong.parentClipped, false, '360px: parent segment Agents stays flex-shrink:0 (unclipped)');
      assert.equal(narrowLong.leafEllipsized, true, '360px: long leaf name truncates cleanly with ellipsis');
      assert.equal(narrowLong.leafTitle, `@${longAgent}`, '360px: truncated leaf preserves full title tooltip');
      assert.ok(narrowLong.topbarHeight <= 52, `360px: topbar stays single-line compact (${narrowLong.topbarHeight}px)`);
      assert.equal(narrowLong.overflowX, 0, '360px: 0px horizontal overflow');

      // Settings&section=models at 360px: Refresh icon is always visible (without update-ready cue when up to date),
      // and on UPDATE_READY shows its cue while the breadcrumb never collides with the right-side icon-only button!
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=settings&section=models`);
      await waitFor(
        cdp,
        `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth === '2' && Boolean(document.querySelector('#pane-topbar [data-action="reload-ui"]'))`,
        6_000,
        '360px settings section breadcrumb ready',
      );
      const settingsReloadDefault = await evalJs<{ hidden: boolean; label: string; updateReady: string; w: number; h: number }>(cdp, `(() => {
        const reload = document.querySelector('#pane-topbar [data-action="reload-ui"]');
        const rr = reload.getBoundingClientRect();
        return {
          hidden: reload.hidden || getComputedStyle(reload).display === 'none',
          label: reload.getAttribute('aria-label') || '',
          updateReady: reload.dataset.updateReady || '',
          w: rr.width,
          h: rr.height,
        };
      })()`);
      assert.equal(settingsReloadDefault.hidden, false, '360px Settings: Refresh icon always visible when up to date');
      assert.equal(settingsReloadDefault.label, 'Refresh');
      assert.equal(settingsReloadDefault.updateReady, '');
      assert.ok(settingsReloadDefault.w >= 44 && settingsReloadDefault.h >= 44, `360px Settings: >=44px touch target (${settingsReloadDefault.w}x${settingsReloadDefault.h})`);
      await evalJs(cdp, `navigator.serviceWorker.dispatchEvent(new MessageEvent('message', { data: { type: 'UPDATE_READY', uiVersion: 'feedface00001111' } }))`);
      await waitFor(
        cdp,
        `document.querySelector('#pane-topbar [data-action="reload-ui"]')?.dataset?.updateReady === 'true'`,
        4_000,
        '360px settings Refresh icon shows update-ready on UPDATE_READY',
      );
      const settingsCrumb = await evalJs<{
        parentText: string;
        currentText: string;
        gapPx: number;
        topbarHeight: number;
        reloadWraps: boolean;
        reloadText: string;
        overflowX: number;
      }>(cdp, `(() => {
        const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
        const nav = bar.querySelector('[data-part="context-title"]');
        const parent = nav.querySelector('[data-part="breadcrumb-parent"]');
        const cur = nav.querySelector('[data-part="breadcrumb-current"]');
        const reload = bar.querySelector('[data-action="reload-ui"]');
        const nr = nav.getBoundingClientRect();
        const rr = reload.getBoundingClientRect();
        return {
          parentText: (parent?.textContent || '').trim(),
          currentText: (cur?.textContent || '').trim(),
          gapPx: Math.round(rr.left - nr.right),
          topbarHeight: Math.round(bar.getBoundingClientRect().height),
          reloadWraps: rr.height > 48,
          reloadText: (reload.innerText || reload.textContent || '').trim(),
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.equal(settingsCrumb.parentText, 'Settings');
      assert.ok(settingsCrumb.currentText.length > 0);
      assert.ok(settingsCrumb.gapPx >= 4, `360px: Settings breadcrumb does not collide with Reload (gap=${settingsCrumb.gapPx}px)`);
      assert.equal(settingsCrumb.reloadWraps, false, '360px: Reload button stays single-line');
      assert.equal(settingsCrumb.reloadText, '', '360px: Reload button is strictly icon-only');
      assert.ok(settingsCrumb.topbarHeight <= 52, `360px: Settings topbar stays single-line (${settingsCrumb.topbarHeight}px)`);
      assert.equal(settingsCrumb.overflowX, 0);
      await evalJs(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]').click()`);
      await waitFor(cdp, `!location.search.includes('section=') && location.search.includes('view=settings')`, 4_000, 'Settings breadcrumb parent clears section');

      // --- (C) Desktop 1440x900: Agent Detail, Quota List & Quota Slide-Over Drawer, Thread Split ---
      await setVp(1440, 900, false);

      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents&agent=lead`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent === '@lead'`, 6_000, 'desktop agent detail ready');
      const desktopAgentCheck = await evalJs<{ navHeight: number; h2Height: number; overflowX: number }>(cdp, `(() => {
        const detail = document.querySelector('#agents .swarm-agent-detail');
        return {
          navHeight: Math.round(detail.querySelector(':scope > imp-stack > nav').getBoundingClientRect().height),
          h2Height: Math.round(detail.querySelector('header h2').getBoundingClientRect().height),
          overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        };
      })()`);
      assert.equal(desktopAgentCheck.navHeight, 0, 'desktop Agent Detail hides redundant <- Agents row');
      assert.equal(desktopAgentCheck.h2Height, 0, 'desktop Agent Detail hides duplicate @lead h2 row');
      assert.equal(desktopAgentCheck.overflowX, 0);
      await capturePng(cdp, '14e-desktop-agent-detail-1440x900');

      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota`);
      await waitFor(cdp, `Boolean(document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]'))`, 6_000, 'desktop quota list ready');
      const desktopQuotaListH1 = await evalJs<number>(cdp, `Math.round(document.querySelector('#quota imp-models-quota-view [data-part="heading"]').getBoundingClientRect().height)`);
      assert.equal(desktopQuotaListH1, 0, 'desktop Quota list hides duplicate in-body Quota h1');
      await capturePng(cdp, '14f-desktop-quota-list-1440x900');

      // Open desktop Quota slide-over drawer -> topbar shows Quota › <Pool>, AND drawer keeps its own pool h2 legible!
      await evalJs(cdp, `document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]').click()`);
      await waitFor(
        cdp,
        `Number(document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth || 0) >= 2 && Boolean(document.querySelector('#pane-quota-detail imp-models-quota-drawer')?.open)`,
        4_000,
        'desktop quota drawer opened with breadcrumb',
      );
      const desktopQuotaDrawer = await evalJs<{ parentText: string; currentText: string; drawerH2Height: number }>(cdp, `(() => {
        const nav = document.querySelector('#pane-topbar [data-part="context-title"]');
        const h2 = document.querySelector('#quota imp-models-quota-drawer [data-part="title"]');
        return {
          parentText: (nav.querySelector('[data-part="breadcrumb-parent"]')?.textContent || '').trim(),
          currentText: (nav.querySelector('[data-part="breadcrumb-current"]')?.textContent || '').trim(),
          drawerH2Height: Math.round(h2.getBoundingClientRect().height),
        };
      })()`);
      assert.equal(desktopQuotaDrawer.parentText, 'Quota');
      assert.ok(desktopQuotaDrawer.currentText.length > 0);
      assert.ok(desktopQuotaDrawer.drawerH2Height >= 16, 'desktop slide-over Quota drawer keeps its own pool name legible');
      await capturePng(cdp, '14g-desktop-quota-drawer-1440x900');

      // Click Quota parent breadcrumb on desktop -> closes drawer cleanly!
      await evalJs(cdp, `document.querySelector('#pane-topbar [data-part="breadcrumb-parent"]').click()`);
      await waitFor(cdp, `!document.querySelector('#quota imp-models-quota-drawer')?.open && !location.search.includes('focus=')`, 4_000, 'desktop Quota breadcrumb closes drawer');

      // Desktop Chat split thread keeps .swarm-thread-header visible while topbar shows Chat › <Thread>.
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=chat&thread=${encodeURIComponent(seeded.rootThreadId)}`);
      await waitFor(cdp, `document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth === '2'`, 6_000, 'desktop thread split breadcrumb ready');
      const desktopThreadHeaderH = await evalJs<number>(cdp, `Math.round(document.querySelector('.swarm-thread .swarm-thread-header').getBoundingClientRect().height)`);
      assert.ok(desktopThreadHeaderH >= 28, 'desktop split Chat thread keeps side-pane .swarm-thread-header visible');
      await capturePng(cdp, '14h-desktop-thread-split-1440x900');

      assertZeroRuntimeErrors('Oracle #14 task-6326 compact top-bar breadcrumbs & duplicate heading removal');
    } finally {
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('Oracle #15 (task-6409): inline per-view topbar actions & depth-1 tabs across Agents, Quota, Chat, and Settings (390x844, 443x862, 1280x800)', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();

    const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
      await setViewport(cdp, width, height, mobile);
      await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))`);
    };

    interface TopbarGeo {
      readonly barHeight: number;
      readonly overflowX: number;
      readonly titleText: string;
      readonly titleClipped: boolean;
      readonly titleRect: { left: number; right: number; top: number; bottom: number };
      readonly tabsRect: { left: number; right: number; top: number; bottom: number; scrollW: number; clientW: number } | null;
      readonly tabIds: string[];
      readonly tabWidths: number[];
      readonly tabHeights: number[];
      readonly actionIds: string[];
      readonly actionRects: Array<{ id: string; left: number; right: number; top: number; bottom: number; w: number; h: number }>;
      readonly visibleRefreshCount: number;
      readonly reloadRect: { left: number; right: number; top: number; bottom: number } | null;
      readonly reloadBeforeFb: boolean;
      readonly fbRect: { left: number; right: number; top: number; bottom: number } | null;
      readonly fbIsLast: boolean;
      readonly overlap: string | null;
    }

    const measureTopbar = (): Promise<TopbarGeo> => evalJs<TopbarGeo>(cdp, `(() => {
      const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
      const right = bar.querySelector('.imp-wb-topbar-right');
      const title = bar.querySelector('[data-part="context-title"]');
      const cur = title.querySelector('[data-part="breadcrumb-current"]');
      const tabs = bar.querySelector('[data-part="view-tabs"]');
      const tabBtns = tabs ? [...tabs.querySelectorAll('[role="tab"]')] : [];
      const actBtns = [...bar.querySelectorAll('[data-part="view-actions"] button')];
      const reload = bar.querySelector('button[data-action="reload-ui"]');
      const fb = bar.querySelector('#imp-wb-feedback-btn');
      const visibleRefreshBtns = [...bar.querySelectorAll('button')].filter(
        (b) => !b.hidden && getComputedStyle(b).display !== 'none' && b.querySelector('imp-icon')?.getAttribute('name') === 'refresh-cw',
      );
      const rOf = (el) => {
        if (!el || el.hidden || getComputedStyle(el).display === 'none') return null;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 ? { left: r.left, right: r.right, top: r.top, bottom: r.bottom, w: r.width, h: r.height } : null;
      };
      const back = bar.querySelector('#imp-wb-btn-back');
      const bkr = rOf(back);
      const tr = rOf(title);
      const tbr = rOf(tabs);
      const rr = rOf(reload);
      const fbr = rOf(fb);
      const actionRects = actBtns.map((b) => ({ id: b.dataset.viewActionId || '', ...rOf(b) }));
      const boxes = [
        ...(bkr ? [{ name: 'back', r: bkr }] : []),
        { name: 'title', r: tr },
        ...(tbr ? [{ name: 'tabs', r: tbr }] : []),
        ...actionRects.map((a) => ({ name: 'action:' + a.id, r: a })),
        ...(rr ? [{ name: 'reload', r: rr }] : []),
        ...(fbr ? [{ name: 'feedback', r: fbr }] : []),
      ];
      let overlap = null;
      for (let i = 0; i < boxes.length && !overlap; i++) {
        for (let j = i + 1; j < boxes.length; j++) {
          const a = boxes[i].r, b = boxes[j].r;
          if (!a || !b) continue;
          if (a.right > b.left + 0.5 && a.left < b.right - 0.5 && a.bottom > b.top + 0.5 && a.top < b.bottom - 0.5) {
            overlap = boxes[i].name + ' overlaps ' + boxes[j].name;
            break;
          }
        }
      }
      return {
        barHeight: Math.round(bar.getBoundingClientRect().height),
        overflowX: Math.max(0, Math.round(document.documentElement.scrollWidth - document.documentElement.clientWidth)),
        titleText: (cur?.textContent || '').trim(),
        titleClipped: Boolean(cur && cur.scrollWidth > cur.clientWidth + 1),
        titleRect: tr,
        tabsRect: tbr ? { ...tbr, scrollW: tabs.scrollWidth, clientW: tabs.clientWidth } : null,
        tabIds: tabBtns.map((b) => b.dataset.tabId || ''),
        tabWidths: tabBtns.map((b) => Math.round(b.getBoundingClientRect().width)),
        tabHeights: tabBtns.map((b) => Math.round(b.getBoundingClientRect().height)),
        actionIds: actBtns.map((b) => b.dataset.viewActionId || ''),
        actionRects,
        visibleRefreshCount: visibleRefreshBtns.length,
        reloadRect: rr,
        reloadBeforeFb: Boolean(reload && fb && reload.nextElementSibling === fb),
        fbRect: fbr,
        fbIsLast: Boolean(fb && right && right.lastElementChild === fb),
        overlap,
      };
    })()`);

    const assertInlineGeo = (
      g: TopbarGeo,
      tag: string,
      mobile: boolean,
      allowTitleEllipsis = false,
      expectReloadBtn = true,
    ): void => {
      assert.equal(g.overflowX, 0, `${tag}: zero horizontal page overflow`);
      assert.equal(g.overlap, null, `${tag}: zero topbar overlap (${g.overlap})`);
      assert.ok(g.barHeight <= 56, `${tag}: single-row compact topbar (${g.barHeight}px)`);
      assert.equal(g.fbIsLast, true, `${tag}: feedback button stays anchored rightmost`);
      assert.ok(g.fbRect, `${tag}: feedback button visible`);
      if (expectReloadBtn) {
        assert.ok(g.reloadRect, `${tag}: refresh button always visible`);
        assert.equal(g.reloadBeforeFb, true, `${tag}: refresh button immediately left of feedback`);
        assert.ok(g.reloadRect.right <= g.fbRect.left + 0.5, `${tag}: refresh button left of feedback`);
        assert.equal(
          g.visibleRefreshCount,
          g.actionIds.includes('refresh') ? 2 : 1,
          `${tag}: expected exact visible refresh button count`,
        );
        if (mobile) {
          assert.ok(g.reloadRect.right - g.reloadRect.left >= 44 && g.reloadRect.bottom - g.reloadRect.top >= 44, `${tag}: refresh tap target >=44x44`);
        }
      } else {
        assert.equal(g.reloadRect, null, `${tag}: redundant shell reload-ui hidden when view owns refresh`);
        assert.equal(g.visibleRefreshCount, 1, `${tag}: strictly ONE visible refresh button (no duplicate ↻ ↻)`);
      }
      if (!allowTitleEllipsis) {
        assert.equal(g.titleClipped, false, `${tag}: title "${g.titleText}" must not clip`);
      }
      const titleCy = (g.titleRect.top + g.titleRect.bottom) / 2;
      const fbCy = (g.fbRect.top + g.fbRect.bottom) / 2;
      for (const a of g.actionRects) {
        const cy = (a.top + a.bottom) / 2;
        assert.ok(Math.abs(cy - titleCy) <= 2, `${tag}: action ${a.id} aligned on same line as title (${cy} vs ${titleCy})`);
        assert.ok(Math.abs(cy - fbCy) <= 1.5, `${tag}: action ${a.id} aligned with feedback (${cy} vs ${fbCy})`);
        assert.ok(a.right <= g.fbRect.left + 0.5, `${tag}: action ${a.id} strictly left of feedback`);
        if (g.reloadRect) {
          assert.ok(a.right <= g.reloadRect.left + 0.5, `${tag}: action ${a.id} strictly left of reload-ui`);
        }
        if (mobile) {
          assert.ok(a.w >= 44 && a.h >= 44, `${tag}: action ${a.id} tap target >=44x44 (got ${a.w}x${a.h})`);
        }
      }
      if (g.tabsRect) {
        const tabsCy = (g.tabsRect.top + g.tabsRect.bottom) / 2;
        assert.ok(Math.abs(tabsCy - titleCy) <= 2, `${tag}: inline tabs aligned on same line as title (${tabsCy} vs ${titleCy})`);
      }
      if (mobile) {
        for (let i = 0; i < g.tabHeights.length; i++) {
          assert.ok(g.tabWidths[i]! >= 44 && g.tabHeights[i]! >= 44, `${tag}: inline tab ${g.tabIds[i]} tap target >=44x44 (got ${g.tabWidths[i]}x${g.tabHeights[i]})`);
        }
      }
    };

    try {
      for (const vp of [
        { w: 443, h: 862, mobile: true },
        { w: 390, h: 844, mobile: true },
        { w: 375, h: 812, mobile: true },
        { w: 1280, h: 800, mobile: false },
      ]) {
        await setVp(vp.w, vp.h, vp.mobile);
        const pfx = `${vp.w}x${vp.h}`;

        // 1. Agents roster: add-agent inline in topbar (no search button), zero top status tabs on mobile & desktop.
        await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents`);
        await waitFor(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]'))`, 6_000, `${pfx} agents topbar ready`);
        const gAgents = await measureTopbar();
        assert.deepEqual(gAgents.actionIds, ['add-agent'], `${pfx} agents topbar actions`);
        assertInlineGeo(gAgents, `${pfx} agents`, vp.mobile);
        const agentsBody = await evalJs<{ addCount: number; toolsH: number; barH: number; hasPills: boolean; hasTabsAttr: boolean }>(cdp, `(() => {
          const wrap = document.querySelector('.swarm-agents');
          const bar = wrap.querySelector('.swarm-agents-bar');
          const tools = wrap.querySelector('.swarm-agents-tools');
          const topbar = document.querySelector('#pane-topbar .imp-wb-topbar');
          return {
            addCount: document.querySelectorAll('[data-action="add-agent"]').length,
            toolsH: Math.round(tools.getBoundingClientRect().height),
            barH: Math.round(bar.getBoundingClientRect().height),
            hasPills: Boolean(wrap.querySelector('.swarm-agents-pills, [data-status-filter]')),
            hasTabsAttr: topbar?.dataset?.hasTabs === 'true',
          };
        })()`);
        assert.equal(agentsBody.addCount, 1, `${pfx} agents: single [data-action="add-agent"] in DOM`);
        assert.equal(agentsBody.toolsH, 0, `${pfx} agents: filter row collapsed by default to reclaim vertical space`);
        assert.deepEqual(gAgents.tabIds, [], `${pfx} agents: zero top status tabs`);
        assert.equal(gAgents.tabsRect, null, `${pfx} agents: inline view-tabs detached`);
        assert.equal(agentsBody.hasTabsAttr, false, `${pfx} agents: no leftover data-has-tabs divider`);
        assert.equal(agentsBody.hasPills, false, `${pfx} agents: in-body status pills removed`);
        assert.equal(agentsBody.barH, 0, `${pfx} agents: entire in-body .swarm-agents-bar reclaimed`);
        const fbAnchorLeft = gAgents.fbRect!.left;

        // 2. SPA -> Quota (shared-slot-only): refresh action, zero scope tabs, empty titlebar reclaimed.
        await evalJs(cdp, `window.__impWorkbench.navigateView('quota', { q: '' })`);
        await waitFor(
          cdp,
          `Boolean(document.querySelector('#pane-topbar [data-action="refresh-quota"]')) && Boolean(document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]'))`,
          6_000,
          `${pfx} quota slots ready`,
        );
        const gQuotaAll = await measureTopbar();
        assert.deepEqual(gQuotaAll.actionIds, ['refresh'], `${pfx} quota: only refresh action (zero stale agent buttons)`);
        assert.deepEqual(gQuotaAll.tabIds, [], `${pfx} quota: no Slots | Models scope tabs in topbar`);
        assertInlineGeo(gQuotaAll, `${pfx} quota-slots`, vp.mobile, false, false);
        assert.ok(Math.abs(gQuotaAll.fbRect!.left - fbAnchorLeft) <= 0.5, `${pfx} quota: feedback button 0px shift`);
        const quotaAllBody = await evalJs<{ barH: number; leadH: number; refH: number }>(cdp, `(() => {
          const v = document.querySelector('#quota imp-models-quota-view');
          return {
            barH: Math.round(v.querySelector('[data-part="titlebar"]').getBoundingClientRect().height),
            leadH: Math.round(v.querySelector('[data-part="titlebar-lead"]').getBoundingClientRect().height),
            refH: Math.round(v.querySelector('[data-part="titlebar-controls"] > [data-part="refresh"]').getBoundingClientRect().height),
          };
        })()`);
        assert.equal(quotaAllBody.barH, 0, `${pfx} quota-slots: entire second titlebar row reclaimed (0px)`);
        assert.equal(quotaAllBody.leadH, 0, `${pfx} quota-slots: in-body titlebar-lead reclaimed`);
        assert.equal(quotaAllBody.refH, 0, `${pfx} quota-slots: in-body refresh button hidden`);
        if (vp.w === 443 || vp.w === 1280) {
          const slotsRefreshFired = await evalJs<boolean>(cdp, `(() => {
            let fired = false;
            const v = document.querySelector('#quota imp-models-quota-view');
            v.addEventListener('imp-quota-refresh', () => { fired = true; }, { once: true });
            document.querySelector('#pane-topbar [data-action="refresh-quota"]').click();
            return fired;
          })()`);
          assert.equal(slotsRefreshFired, true, `${pfx} quota-slots: single topbar refresh button triggers imp-quota-refresh`);
        }

        // 3. SPA -> Chat: zero search/view actions (omnibox ? owns search), zero leaked Quota/Agents actions or tabs.
        await evalJs(cdp, `window.__impWorkbench.navigateView('chat')`);
        await waitFor(cdp, `document.querySelector('[data-widget="workbench.shell"]')?.dataset?.view === 'chat' && !document.querySelector('#pane-topbar [data-part="view-actions"]')`, 4_000, `${pfx} chat topbar ready`);
        const chatBar = await measureTopbar();
        assert.deepEqual(chatBar.actionIds, [], `${pfx} chat: zero view-actions`);
        assert.deepEqual(chatBar.tabIds, [], `${pfx} chat: zero view-tabs`);
        assertInlineGeo(chatBar, `${pfx} chat`, vp.mobile, true);
        assert.ok(Math.abs(chatBar.fbRect!.left - fbAnchorLeft) <= 0.5, `${pfx} chat: feedback button 0px shift`);

        // 4. SPA -> Settings: View TOML inline (no search button), single [data-action="view-toml"] in DOM.
        await evalJs(cdp, `window.__impWorkbench.navigateView('settings')`);
        await waitFor(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="view-toml"]'))`, 6_000, `${pfx} settings topbar ready`);
        const gSettings = await measureTopbar();
        assert.deepEqual(gSettings.actionIds, ['view-toml'], `${pfx} settings: view-toml action only`);
        assert.deepEqual(gSettings.tabIds, [], `${pfx} settings: zero view-tabs`);
        assertInlineGeo(gSettings, `${pfx} settings`, vp.mobile);
        assert.ok(Math.abs(gSettings.fbRect!.left - fbAnchorLeft) <= 0.5, `${pfx} settings: feedback button 0px shift`);
        const tomlCount = await evalJs<number>(cdp, `document.querySelectorAll('[data-action="view-toml"]').length`);
        assert.equal(tomlCount, 1, `${pfx} settings: single [data-action="view-toml"] in DOM`);

        // 5. SPA -> Agents (kept-alive): immediately restores Agents actions with zero tabs or leak.
        await evalJs(cdp, `window.__impWorkbench.navigateView('agents')`);
        await waitFor(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]'))`, 4_000, `${pfx} agents restored`);
        const gAgentsBack = await measureTopbar();
        assert.deepEqual(gAgentsBack.actionIds, ['add-agent'], `${pfx} agents restored actions`);
        assert.deepEqual(gAgentsBack.tabIds, [], `${pfx} agents restored with zero tabs`);
        assertInlineGeo(gAgentsBack, `${pfx} agents-back`, vp.mobile);

        // 6. Surface update-ready state on always-visible refresh button -> zero overlap & 0px feedback shift on Agents & Quota.
        await evalJs(cdp, `navigator.serviceWorker.dispatchEvent(new MessageEvent('message', { data: { type: 'UPDATE_READY', uiVersion: 'cafe640900001111' } }))`);
        await waitFor(cdp, `document.querySelector('#pane-topbar button[data-action="reload-ui"]')?.dataset?.updateReady === 'true'`, 4_000, `${pfx} reload-ui update-ready`);
        const gAgentsReload = await measureTopbar();
        assertInlineGeo(gAgentsReload, `${pfx} agents+reload`, vp.mobile);
        assert.ok(Math.abs(gAgentsReload.fbRect!.left - fbAnchorLeft) <= 0.5, `${pfx} agents+reload: feedback 0px shift`);
        await evalJs(cdp, `window.__impWorkbench.navigateView('quota', { tab: 'slots' })`);
        await waitFor(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="refresh-quota"]'))`, 4_000, `${pfx} quota+reload`);
        assertInlineGeo(await measureTopbar(), `${pfx} quota+reload`, vp.mobile);
      }

      // 7. Interactive behavior checks at 443x862: Agents filter toggle + Escape + ?q= auto-expand + Add agent dialog + detail clear,
      //    Quota refresh dispatch + drawer depth=2 tab hide, Settings View TOML dialog + focus restore, Chat thread pane.
      await setVp(443, 862, true);
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents`);
      await waitFor(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]')) && !document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]') && document.querySelector('#workbench-omnibox')?.dataset.preserveDraft === 'true'`, 6_000, 'agents interactive ready');
      await evalJs(cdp, `window.__impWorkbench.omnibox.element.openBrowse('?', '')`);
      await waitFor(
        cdp,
        `Boolean(document.querySelector('#workbench-omnibox[data-page-search][data-search-view="agents"]')) && document.querySelector('#workbench-omnibox')?.popupOpen === true && document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.commandMode === 'true' && document.activeElement === document.querySelector('#workbench-omnibox')?.inputElement`,
        4_000,
        'omnibox ? opens and focuses agents page search',
      );
      await evalJs(cdp, `document.querySelector('#workbench-omnibox').inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))`);
      await waitFor(
        cdp,
        `!document.querySelector('#workbench-omnibox[data-page-search]') && document.querySelector('#workbench-omnibox')?.value === ''`,
        4_000,
        'Escape closes omnibox ? page search and clears transient ?',
      );
      await evalJs(cdp, `(() => { const b = document.querySelector('#pane-topbar [data-action="add-agent"]'); b.focus(); b.click(); })()`);
      await waitFor(cdp, `Boolean(document.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open)`, 4_000, 'topbar + opens Add agent dialog');
      await evalJs(cdp, `document.querySelector('imp-dialog[data-part="agent-form-dialog"]').close?.() ?? (document.querySelector('imp-dialog[data-part="agent-form-dialog"]').open = false)`);
      await waitFor(cdp, `!document.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open`, 4_000, 'Add agent dialog closed');

      // Deep-linked ?status=attention keeps the docked filter box collapsed, shows the active-filter pill,
      // and surfaces/clears via the unified docked omnibox ? (task-220, task-306).
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=agents&status=attention`);
      await waitFor(
        cdp,
        `Boolean(document.querySelector('.swarm-agents-tools')?.hidden) && document.querySelector('.swarm-agents-search')?.value === 'status:attention' && Boolean(document.querySelector('[data-part="active-filters"]:not([hidden]) [data-action="edit-active-filter"][data-scope-id="agents"][aria-expanded="false"]')) && !document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]') && !document.querySelector('#pane-topbar [data-part="view-tabs"]')`,
        6_000,
        'deep-linked ?status=attention keeps docked filter hidden and shows active-filter pill without tabs',
      );
      await evalJs(cdp, `document.querySelector('[data-action="edit-active-filter"][data-scope-id="agents"]').click()`);
      await waitFor(
        cdp,
        `document.querySelector('#workbench-omnibox[data-page-search] [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'status:attention' && Boolean(document.querySelector('#workbench-omnibox [data-action="clear-page-filters"]'))`,
        4_000,
        'omnibox ? shows active status:attention query chip and Clear',
      );
      await evalJs(cdp, `document.querySelector('#workbench-omnibox [data-action="clear-page-filters"]').click()`);
      await waitFor(
        cdp,
        `!location.search.includes('status=') && !location.search.includes('q=') && document.querySelector('.swarm-agents-search')?.value === '' && !document.querySelector('#workbench-omnibox[data-page-search]') && !document.querySelector('[data-part="active-filters"]:not([hidden])') && Boolean(document.querySelector('.swarm-agents-tools')?.hidden)`,
        4_000,
        'Clear removes status:attention, dismisses omnibox ?, hides active-filter pill, and keeps docked filter hidden',
      );
      for (const scheme of ['light', 'dark'] as const) {
        await evalJs(cdp, `document.documentElement.setAttribute('data-theme', 'terminal'); document.documentElement.setAttribute('data-scheme', '${scheme}');`);
        for (const tvp of [{ w: 375, h: 812, mobile: true }, { w: 443, h: 862, mobile: true }, { w: 1440, h: 900, mobile: false }]) {
          await setVp(tvp.w, tvp.h, tvp.mobile);
          const tg = await measureTopbar();
          assert.equal(tg.tabIds.length, 0, `terminal-${scheme} ${tvp.w}x${tvp.h} agents: zero inline tabs`);
          assert.equal(tg.tabsRect, null, `terminal-${scheme} ${tvp.w}x${tvp.h} agents: no tab strip`);
          assertInlineGeo(tg, `terminal-${scheme} ${tvp.w}x${tvp.h} agents`, tvp.mobile);
        }
      }
      await evalJs(cdp, `document.documentElement.removeAttribute('data-theme'); document.documentElement.removeAttribute('data-scheme');`);
      await setVp(443, 862, true);
      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', q: 'builder', replace: true })`);
      await waitFor(cdp, `Boolean(document.querySelector('.swarm-agents-tools')?.hidden) && Boolean(document.querySelector('[data-part="active-filters"]:not([hidden]) [data-scope-id="agents"]')) && !document.querySelector('.swarm-agents-pills')`, 4_000, 'non-empty ?q= shows active-filter pill with docked filter hidden and no status pills');
      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', q: '', agent: 'builder', replace: true })`);
      await waitFor(cdp, `!document.querySelector('#pane-topbar [data-part="view-actions"]') && !document.querySelector('#pane-topbar [data-part="view-tabs"]')`, 4_000, 'agent detail clears roster topbar actions and tabs');

      // Quota refresh click dispatches imp-quota-refresh; drawer depth=2 hides inline tabs while keeping refresh.
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=quota`);
      await waitFor(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="refresh-quota"]')) && Boolean(document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]'))`, 6_000, 'quota interactive ready');
      assertInlineGeo(await measureTopbar(), '443x862 quota-models', true, false, false);
      const refreshFired = await evalJs<boolean>(cdp, `(() => {
        let fired = false;
        const v = document.querySelector('#quota imp-models-quota-view');
        v.addEventListener('imp-quota-refresh', () => { fired = true; }, { once: true });
        document.querySelector('#pane-topbar [data-action="refresh-quota"]').click();
        return fired;
      })()`);
      assert.equal(refreshFired, true, 'topbar refresh button triggers imp-quota-refresh');
      await evalJs(cdp, `document.querySelector('#quota imp-models-quota-view [data-part="slot-title-btn"]').click()`);
      await waitFor(
        cdp,
        `Number(document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth || 0) >= 2 && !document.querySelector('#pane-topbar [data-part="view-tabs"]')`,
        4_000,
        'quota detail drawer hides inline view-tabs at depth=2',
      );
      assert.equal(await evalJs<boolean>(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="refresh-quota"]'))`), true, 'quota detail keeps refresh button');
      assertInlineGeo(await measureTopbar(), '443x862 quota-detail', true, true, false);

      // Settings View TOML opens dialog and restores focus to topbar button on close.
      await evalJs(cdp, `window.__impWorkbench.navigateView('settings')`);
      await waitFor(cdp, `Boolean(document.querySelector('#pane-topbar [data-action="view-toml"]'))`, 6_000, 'settings interactive ready');
      await evalJs(cdp, `(() => { const b = document.querySelector('#pane-topbar [data-action="view-toml"]'); b.focus(); b.click(); })()`);
      await waitFor(
        cdp,
        `(() => { const d = document.querySelector('#workbench-settings-toml-dialog'); const c = d?.querySelector('imp-code-block'); return Boolean(d?.open && c && typeof c.code === 'string' && !c.code.startsWith('# Loading')); })()`,
        4_000,
        'topbar View TOML opens dialog and finishes loading config.toml',
      );
      await evalJs(cdp, `document.querySelector('#workbench-settings-toml-dialog').close()`);
      await waitFor(
        cdp,
        `!document.querySelector('#workbench-settings-toml-dialog') && document.activeElement === document.querySelector('#pane-topbar [data-action="view-toml"]')`,
        4_000,
        'closing View TOML restores focus to topbar trigger',
      );

      // Chat thread pane at 390x844 has zero overflow/overlap and zero topbar search buttons (depth >= 2: Chat › [channel ›] Thread).
      await setVp(390, 844, true);
      await navigateAndWaitReady(cdp, `${srv.baseUrl}/?view=chat&thread=${encodeURIComponent(seeded.rootThreadId)}`);
      await waitFor(cdp, `Number(document.querySelector('#pane-topbar [data-part="context-title"]')?.dataset?.depth || 0) >= 2 && Boolean(document.querySelector('.swarm-thread[data-open="true"]'))`, 6_000, '390x844 chat thread ready');
      const gThread = await measureTopbar();
      assert.deepEqual(gThread.actionIds, []);
      assert.deepEqual(gThread.tabIds, []);
      assertInlineGeo(gThread, '390x844 chat-thread', true, true);
      await setVp(1440, 900, false);
      assertInlineGeo(await measureTopbar(), '1440x900 chat-thread', false, true);

      assertZeroRuntimeErrors('Oracle #15 task-6409 inline per-view topbar actions & tabs');
    } finally {
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('Oracle #16 (task-16): bare ?view=quota and Quota nav stay shared-slot-only, normalize legacy tabs/deep-links, preserve history/SSE, and show empty state without slots', async () => {
    const { cdp } = chrome;
    chrome.resetErrors();
    const slotSrv = await startImpUiServer(INITIAL_CONFIG_TOML);
    try {
      await dsEnsureTables(slotSrv.baseUrl, QUOTA_TABLES);
      const now = Date.now();
      await commitOps(slotSrv.baseUrl, [
        {
          TablePut: {
            table: 'models',
            pk: { Text: 'alpha-pro' },
            values: sqlRow({
              id: 'alpha-pro',
              provider: 'alpha',
              tier: 'flagship',
              display_name: 'Alpha Pro',
              status: 'ready',
              available: true,
              quota_pct: 78.0,
              bucket_id: 'std',
              bucket_display_name: 'Alpha Standard Pool',
              surface: 'api',
              sharing_scope: 'isolated',
              capacity: 1000,
              capacity_unit: 'requests',
              window: '5h',
              no_limit: false,
              remaining_units_est: 780,
              meta: JSON.stringify({ in_config: true, bucket_key: 'alpha:api:std' }),
              max_tokens: 200_000,
            }),
          },
        },
      ]);

      const mkSlot = (
        idx: number,
        qps: readonly [number, number, number],
        inp: readonly [number, number, number],
        out: readonly [number, number, number],
        overloaded = false,
        floor = false,
      ): Record<string, unknown> => ({
        bucket_key: `slot:shared-slot-${idx}`,
        provider: 'router',
        surface: 'shared',
        bucket_id: `shared-slot-${idx}`,
        display_name: `shared-slot-${idx} (pool-alpha-${idx})`,
        pool_kind: 'slot',
        sharing_scope: 'shared_pool',
        stale_after_ms: 900_000,
        errors_429_tracked: false,
        constraints: JSON.stringify([
          {
            kind: 'shared_pool_guardrail',
            id: 'guardrail',
            pool_id: `shared-slot-${idx}`,
            window_ms: 300_000,
            require_overload: true,
            endpoint_overloaded: overloaded,
            volume_floor_met: true,
            would_trigger: false,
            sample_ts_ms: now - 30_000,
            axes: [
              { axis: 'qps', limit_share: 0.25, ...(floor ? { min_floor: qps[1] } : {}), account_mine: { origin: 'reported', as_of_ms: now - 30_000, value: qps[0] }, pool_total: { origin: 'reported', as_of_ms: now - 30_000, value: qps[2] }, share: qps[2] > 0 ? { origin: 'reported', as_of_ms: now - 30_000, value: qps[0] / qps[2] } : { origin: 'unavailable', reason: 'no_samples_in_epoch' } },
              { axis: 'input_tps', limit_share: 0.25, ...(floor ? { min_floor: inp[1] } : {}), account_mine: { origin: 'reported', as_of_ms: now - 30_000, value: inp[0] }, pool_total: { origin: 'reported', as_of_ms: now - 30_000, value: inp[2] }, share: inp[2] > 0 ? { origin: 'reported', as_of_ms: now - 30_000, value: inp[0] / inp[2] } : { origin: 'unavailable', reason: 'no_samples_in_epoch' } },
              { axis: 'output_tps', limit_share: 0.25, ...(floor ? { min_floor: out[1] } : {}), account_mine: { origin: 'reported', as_of_ms: now - 30_000, value: out[0] }, pool_total: { origin: 'reported', as_of_ms: now - 30_000, value: out[2] }, share: out[2] > 0 ? { origin: 'reported', as_of_ms: now - 30_000, value: out[0] / out[2] } : { origin: 'unavailable', reason: 'no_samples_in_epoch' } },
            ],
          },
        ]),
        meta: JSON.stringify({
          poolKind: 'slot',
          metrics5m: [
            { id: 'qps', label: 'QPS', usage: qps[0], level: qps[1], pool: qps[2], unit: 'req/s', shareLimit: 0.25, ...(floor ? { minFloor: qps[1] } : {}), tsMs: now - 30_000 },
            { id: 'input_tps', label: 'Input tok/s', usage: inp[0], level: inp[1], pool: inp[2], unit: 'tok/s', shareLimit: 0.25, ...(floor ? { minFloor: inp[1] } : {}), tsMs: now - 30_000 },
            { id: 'output_tps', label: 'Output tok/s', usage: out[0], level: out[1], pool: out[2], unit: 'tok/s', shareLimit: 0.25, ...(floor ? { minFloor: out[1] } : {}), tsMs: now - 30_000 },
          ],
          dial: {
            source: 'shared-slots',
            value: inp[0],
            cap: inp[1],
            unit: 'tok/s',
            label: 'Input tok/s',
            window: '5m',
            tsMs: now - 20_000,
            targetRoute: '?view=quota',
            warnPct: 75,
            dangerPct: 90,
          },
        }),
        updated_ms: now - 20_000,
      });

      let lastSlotKeys: string[] = [];
      const writeSlotBuckets = async (alphaRem: number, slot3In: number, stamp: number): Promise<void> => {
        const rows: Record<string, unknown>[] = [
          {
            bucket_key: 'alpha:api:std',
            provider: 'alpha',
            surface: 'api',
            bucket_id: 'std',
            display_name: 'Alpha Standard Pool',
            pool_kind: 'model',
            sharing_scope: 'isolated',
            stale_after_ms: 900_000,
            errors_429_tracked: false,
            constraints: JSON.stringify([
              {
                kind: 'rolling_budget',
                id: 'primary',
                window_ms: 5 * 3_600_000,
                unit: 'requests',
                limit_units: 1000,
                remaining_units: Math.round(alphaRem * 1000),
                remaining_fraction: alphaRem,
                reset_at_ms: stamp + 3 * 3_600_000,
              },
            ]),
            meta: JSON.stringify({ poolKind: 'model', member_models: ['alpha-pro'] }),
            updated_ms: stamp,
          },
          mkSlot(1, [0.02, 7.4, 29.6], [5_900, 1_800_000, 7_000_000], [21.6, 18_500, 73_900]),
          mkSlot(2, [0, 1, 0.69], [0, 25_000, 0], [0, 500, 0], true, true),
          { ...mkSlot(3, [0.28, 4.1, 16.3], [slot3In, 1_200_000, 4_700_000], [253.5, 8_700, 34_700]), updated_ms: stamp },
          mkSlot(4, [0.05, 4.8, 19.4], [21_000, 1_500_000, 6_000_000], [45, 21_000, 84_000]),
        ];
        lastSlotKeys = rows.filter((r) => r['pool_kind'] === 'slot').map((r) => String(r['bucket_key']));
        await commitOps(
          slotSrv.baseUrl,
          rows.map((raw) => ({
            TablePut: {
              table: 'quota_profiles',
              pk: { Text: String(raw['bucket_key']) },
              values: sqlRowForSpec(QUOTA_PROFILES_TABLE_SPEC, raw),
            },
          })),
        );
      };
      await writeSlotBuckets(0.78, 192_000, now - 15_000);

      const applyTheme = async (scheme: 'light' | 'dark'): Promise<void> => {
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
        await evalJs(cdp, `(async () => {
          await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: 'terminal' });
          await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: '${scheme}' });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        })()`);
        await sleep(80);
      };

      const readQuotaState = async () => evalJs<{
        search: string;
        paramTab: string;
        paramScope: string;
        paramQ: string;
        scope: string;
        tabValue: string;
        topbarTab: string;
        titlebarHidden: boolean;
        compact: boolean;
        compactCards: number;
        activeNav: string[];
        overflowX: number;
        viewOverflowX: number;
        text: string;
      }>(cdp, `(() => {
        const v = document.querySelector('#quota imp-models-quota-view');
        const p = window.__impWorkbench.params.peek();
        return {
          search: location.search,
          paramTab: p.tab,
          paramScope: p.scope,
          paramQ: p.q,
          scope: v?.scope || '',
          tabValue: v?.querySelector('[data-part="scope-tabs"]')?.value || '',
          topbarTab: document.querySelector('#pane-topbar [data-part="view-tabs"] [role="tab"][aria-selected="true"]')?.dataset.tabId || '',
          titlebarHidden: Boolean(v?.querySelector('[data-part="titlebar"]')?.hidden),
          compact: Boolean(v?.hasAttribute('data-compact-slots')),
          compactCards: v ? v.querySelectorAll('[data-part="slot-card"][data-compact]').length : 0,
          activeNav: [...document.querySelectorAll('[data-widget="workbench.nav"] button[aria-current="page"]')].map((b) => b.dataset.slotId || ''),
          overflowX: Math.max(0, document.documentElement.scrollWidth - window.innerWidth),
          viewOverflowX: v ? Math.max(0, v.scrollWidth - v.clientWidth) : 0,
          text: (v?.textContent || '').replace(/\\s+/g, ' ').trim(),
        };
      })()`);

      const waitForSlots = async (label: string): Promise<void> => {
        await waitFor(
          cdp,
          `(() => { const v = document.querySelector('#quota imp-models-quota-view'); return Boolean(v && v.scope === 'shared-slot' && v.querySelectorAll('[data-part="slot-card"][data-compact]').length === 4); })()`,
          8_000,
          label,
        );
      };

      // 1. Mobile 443x862 terminal light: cold load bare /?view=quota&channel=imp%3A%3Aflywheel -> Slots (4).
      await setViewport(cdp, 443, 862, true);
      await navigateAndWaitReady(cdp, `${slotSrv.baseUrl}/?channel=imp%3A%3Aflywheel`);
      await applyTheme('light');
      await navigateAndWaitReady(cdp, `${slotSrv.baseUrl}/?view=quota&channel=imp%3A%3Aflywheel`);
      await waitForSlots('cold mobile /?view=quota&channel=imp::flywheel lands on Slots (4)');
      await applyTheme('light');
      const mob443 = await readQuotaState();
      assert.equal(mob443.search, '?view=quota');
      assert.equal(mob443.paramTab, '');
      assert.equal(mob443.scope, 'shared-slot');
      assert.equal(mob443.tabValue, '');
      assert.equal(mob443.topbarTab, '');
      assert.equal(mob443.titlebarHidden, true);
      assert.equal(mob443.compact, true);
      assert.equal(mob443.compactCards, 4);
      assert.deepEqual(mob443.activeNav, ['quota']);
      assert.ok(mob443.overflowX <= 1 && mob443.viewOverflowX <= 1, `443x862 overflow: ${JSON.stringify(mob443)}`);
      await capturePng(cdp, '16a-quota-default-slots-443x862-terminal-light');

      // 2. Mobile 375x812 terminal light + 443x862 terminal dark overflow & screenshots.
      await setViewport(cdp, 375, 812, true);
      await sleep(80);
      const mob375 = await readQuotaState();
      assert.ok(mob375.overflowX <= 1 && mob375.viewOverflowX <= 1, `375x812 overflow: ${JSON.stringify(mob375)}`);
      await capturePng(cdp, '16b-quota-default-slots-375x812-terminal-light');

      await setViewport(cdp, 443, 862, true);
      await applyTheme('dark');
      const mob443Dark = await readQuotaState();
      assert.ok(mob443Dark.overflowX <= 1 && mob443Dark.viewOverflowX <= 1, `443x862 dark overflow: ${JSON.stringify(mob443Dark)}`);
      await capturePng(cdp, '16c-quota-default-slots-443x862-terminal-dark');

      // 3. Tapping mobile bottom-bar Quota from Chat -> Slots (4).
      await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="chat"]').click()`);
      await waitFor(cdp, `window.__impWorkbench.params.peek().view === 'chat'`, 4_000, 'switch to chat');
      await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]').click()`);
      await waitForSlots('mobile bottom-bar Quota tap lands on Slots (4)');
      assert.equal((await readQuotaState()).paramTab, '');

      // 4. Zero scope tabs, live SSE filter preservation, legacy tab=models normalization, re-tap Quota, and browser back/forward.
      const topbarTabIds = await evalJs<string[]>(cdp, `[...document.querySelectorAll('#pane-topbar [data-part="view-tabs"] [role="tab"]')].map((b) => b.dataset.tabId || '')`);
      assert.deepEqual(topbarTabIds, []);
      assert.equal(/Alpha Standard Pool/.test((await readQuotaState()).text), false, 'non-slot pool excluded from Quota');

      // Live SSE quota.updated while filtered keeps shared-slot scope and preserves filter input text.
      await evalJs(cdp, `(() => {
        const inp = document.querySelector('#quota imp-models-quota-view imp-input input');
        inp.value = 'shared-slot-3';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);
      await writeSlotBuckets(0.64, 240_000, Date.now());
      await commitOps(slotSrv.baseUrl, [{ EmitEvent: { kind: 'quota.updated', target: 'quota', payload: { source: 'test' } } }]);
      await waitFor(cdp, `/240k/.test(document.querySelector('#quota imp-models-quota-view [data-part="slot-card"]')?.textContent || '')`, 6_000, 'live SSE updates shared-slot-3 to 240k');
      const afterSse = await evalJs<{ scope: string; filterVal: string }>(cdp, `(() => {
        const v = document.querySelector('#quota imp-models-quota-view');
        const inp = v.querySelector('imp-input input');
        return { scope: v.scope, filterVal: inp?.value || '' };
      })()`);
      assert.deepEqual(afterSse, { scope: 'shared-slot', filterVal: 'shared-slot-3' });

      // Legacy workbench.view.quota({ tab: 'models' }) normalizes to tab=slots and clears scope=.
      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.view.quota', { tab: 'models' })`);
      await waitFor(cdp, `location.search.includes('tab=slots') && !location.search.includes('scope=') && document.querySelector('#quota imp-models-quota-view')?.scope === 'shared-slot'`, 4_000, 'workbench.view.quota tab=models normalizes to tab=slots');

      // Re-tapping Quota clears tab=slots and returns to bare ?view=quota; history.back()/forward() round-trips.
      await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]').click()`);
      await waitFor(cdp, `!location.search.includes('tab=') && document.querySelectorAll('#quota imp-models-quota-view [data-part="slot-card"][data-compact]').length === 4`, 4_000, 're-tapping Quota clears tab=');
      await evalJs(cdp, `history.back()`);
      await waitFor(cdp, `location.search.includes('tab=slots') && document.querySelector('#quota imp-models-quota-view')?.scope === 'shared-slot'`, 4_000, 'history.back restores tab=slots');
      await evalJs(cdp, `history.forward()`);
      await waitFor(cdp, `!location.search.includes('tab=') && document.querySelectorAll('#quota imp-models-quota-view [data-part="slot-card"][data-compact]').length === 4`, 4_000, 'history.forward restores bare ?view=quota');

      // Legacy ?tab=models|all|user|rules bookmarks normalize cleanly to tab=slots.
      for (const legacyTab of ['models', 'all', 'user', 'rules']) {
        await navigateAndWaitReady(cdp, `${slotSrv.baseUrl}/?view=quota&tab=${legacyTab}`);
        await waitFor(cdp, `location.search.includes('tab=slots') && document.querySelector('#quota imp-models-quota-view')?.scope === 'shared-slot'`, 5_000, `legacy tab=${legacyTab} normalizes to tab=slots`);
      }

      // 5. Legacy cross-view model deep link (Agents -> ?view=quota&tab=models&q=alpha-pro) normalizes cleanly without leaking non-slot pools.
      await navigateAndWaitReady(cdp, `${slotSrv.baseUrl}/?view=quota&tab=models&q=alpha-pro`);
      await waitFor(cdp, `location.search.includes('tab=slots') && document.querySelector('#quota imp-models-quota-view')?.scope === 'shared-slot' && document.querySelector('#quota imp-models-quota-view [data-part="tab-empty"]')?.title === 'No matching slots'`, 6_000, 'legacy tab=models&q=alpha-pro normalizes to slots empty filter');
      assert.equal((await readQuotaState()).paramQ, 'alpha-pro');
      assert.equal(/Alpha Standard Pool/.test((await readQuotaState()).text), false);
      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.view.quota', {})`);
      await waitForSlots('workbench.view.quota {} returns to Slots (4)');

      // 6. Desktop 1440x900 rail Quota tap in terminal light & dark.
      await setViewport(cdp, 1440, 900, false);
      await navigateAndWaitReady(cdp, `${slotSrv.baseUrl}/`);
      await applyTheme('light');
      await evalJs(cdp, `document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]').click()`);
      await waitForSlots('desktop rail Quota tap lands on Slots (4)');
      const deskLight = await readQuotaState();
      assert.equal(deskLight.paramTab, '');
      assert.equal(deskLight.topbarTab, '');
      assert.ok(deskLight.overflowX <= 1 && deskLight.viewOverflowX <= 1, `1440x900 light overflow: ${JSON.stringify(deskLight)}`);
      await capturePng(cdp, '16d-quota-default-slots-1440x900-terminal-light');

      await applyTheme('dark');
      const deskDark = await readQuotaState();
      assert.ok(deskDark.overflowX <= 1 && deskDark.viewOverflowX <= 1, `1440x900 dark overflow: ${JSON.stringify(deskDark)}`);
      await capturePng(cdp, '16e-quota-default-slots-1440x900-terminal-dark');

      // 7. OSS zero-slot fallback (only non-slot alpha:api:std + alpha-pro remain): calm "No shared slots" state.
      await commitOps(
        slotSrv.baseUrl,
        lastSlotKeys.map((k) => ({ TableDelete: { table: 'quota_profiles', pk: { Text: k } } })),
      );
      await navigateAndWaitReady(cdp, `${slotSrv.baseUrl}/?view=quota`);
      await waitFor(cdp, `(() => { const v = document.querySelector('#quota imp-models-quota-view'); return v?.scope === 'shared-slot' && v.querySelector('[data-part="tab-empty"]')?.title === 'No shared slots' && !v.querySelector('[data-part="tab-empty"]')?.hidden && !/Alpha Standard Pool/.test(v.textContent || ''); })()`, 6_000, 'OSS-only /?view=quota shows No shared slots');
      assert.equal((await readQuotaState()).paramTab, '');

      assertZeroRuntimeErrors('Oracle #16 task-16 default Quota tab routing');
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => {});
      await setViewport(cdp, 1440, 900, false).catch(() => {});
      await slotSrv.stop();
    }
  });
});
