#!/usr/bin/env node
// Zero-dependency headless Chrome/Chromium CDP capture and error-assertion runner for `ui-fast`.
// Requires Node >= 22 (built-in `fetch`, `WebSocket`, and `--experimental-strip-types`).

import { spawn, spawnSync } from 'node:child_process';
import type { ChildProcess } from 'node:child_process';
import {
  accessSync,
  constants,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

interface Viewport {
  width: number;
  height: number;
  label: string;
  mobile: boolean;
}

interface CaptureEntry {
  path: string;
  url: string;
  viewport: string;
  width: number;
  height: number;
  mobile: boolean;
  screenshot: string;
  screenshot_bytes: number;
  elapsed_ms: number;
  scroll_width: number;
  client_width: number;
  overflow_px: number;
  console_errors: string[];
  page_errors: string[];
  http_errors: string[];
  network_failures: string[];
  passed: boolean;
  failures: string[];
}

interface ReqMeta {
  url: string;
  type: string;
  gen: number;
  streaming: boolean;
}

interface CliArgs {
  baseUrl: string;
  paths: string[];
  viewports: Viewport[];
  outDir: string;
  chrome: string | null;
  timeoutMs: number;
}

function parseArgs(argv: string[]): CliArgs {
  let baseUrl = '';
  let pathsRaw = '/';
  let viewportsRaw = '1440x900,390x844';
  let outDir = '';
  let chrome: string | null = null;
  let timeoutMs = 60_000;

  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    const next = (): string => {
      const v = argv[i + 1];
      if (v === undefined) throw new Error(`${a} requires a value`);
      i += 1;
      return v;
    };
    if (a === '--url') baseUrl = next().replace(/\/+$/, '');
    else if (a === '--paths') pathsRaw = next();
    else if (a === '--viewports') viewportsRaw = next();
    else if (a === '--out') outDir = resolve(next());
    else if (a === '--chrome') chrome = next();
    else if (a === '--timeout-ms') {
      const parsed = Number.parseInt(next(), 10);
      if (!Number.isFinite(parsed) || parsed < 500) {
        throw new Error('invalid --timeout-ms');
      }
      timeoutMs = parsed;
    } else {
      throw new Error(`unknown option: ${a}`);
    }
  }
  if (!/^https?:\/\//.test(baseUrl)) {
    throw new Error('--url must start with http:// or https://');
  }
  if (!outDir) throw new Error('--out is required');
  const paths = pathsRaw
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
  if (paths.length === 0) throw new Error('--paths must not be empty');
  for (const p of paths) {
    if (!p.startsWith('/') || p.startsWith('//')) {
      throw new Error(`invalid path: ${p}`);
    }
  }
  const viewports: Viewport[] = viewportsRaw
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
    .map((tok) => {
      const m = /^(\d+)[xX](\d+)$/.exec(tok);
      if (!m) throw new Error(`invalid viewport: ${tok}`);
      const width = Number.parseInt(m[1], 10);
      const height = Number.parseInt(m[2], 10);
      return { width, height, label: `${width}x${height}`, mobile: width <= 600 };
    });
  if (viewports.length === 0) throw new Error('--viewports must not be empty');
  return { baseUrl, paths, viewports, outDir, chrome, timeoutMs };
}

function isExecutable(p: string): boolean {
  try {
    accessSync(p, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function resolveChrome(explicit: string | null): string {
  const candidates: string[] = [];
  if (explicit) candidates.push(explicit);
  if (process.env.IMP_CHROME_BIN) candidates.push(process.env.IMP_CHROME_BIN);
  if (process.env.CHROME_BIN) candidates.push(process.env.CHROME_BIN);
  if (explicit) {
    if (isExecutable(explicit)) return explicit;
    throw new Error(`--chrome is not executable: ${explicit}`);
  }
  for (const c of candidates) {
    if (isExecutable(c)) return c;
  }
  for (const name of ['chromium', 'chromium-browser', 'google-chrome', 'google-chrome-stable']) {
    const res = spawnSync('which', [name], { encoding: 'utf8' });
    const found = res.status === 0 ? res.stdout.trim().split('\n')[0] : '';
    if (found && isExecutable(found)) return found;
  }
  for (const abs of [
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
  ]) {
    if (isExecutable(abs)) return abs;
  }
  throw new Error('no Chrome/Chromium binary found (set IMP_CHROME_BIN or pass --chrome)');
}

function makeTempDir(prefix: string): string {
  const base =
    [process.env.SWARM_TMP_ROOT, process.env.TEST_TMPDIR].find((d) => d && existsSync(d)) ??
    tmpdir();
  return mkdtempSync(join(base, prefix));
}

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

function isFaviconUrl(url: string): boolean {
  return (url.split('?')[0] ?? url).endsWith('/favicon.ico');
}

function isStreamingRequest(url: string, type: string): boolean {
  if (type === 'EventSource' || type === 'WebSocket') return true;
  if (url.startsWith('data:') || url.startsWith('blob:')) return true;
  const pathname = url.split('?')[0] ?? url;
  return (
    pathname.endsWith('/api/events') ||
    pathname.endsWith('/events') ||
    pathname.endsWith('/api/dev/rebuild/stream')
  );
}

function slugifyPath(p: string): string {
  if (p === '/') return 'root';
  const cleaned = p
    .replace(/^\/+/, '')
    .replace(/[^A-Za-z0-9._-]+/g, '_')
    .replace(/^_+|_+$/g, '');
  return (cleaned || 'page').slice(0, 64);
}

function formatConsoleArgs(args: unknown): string {
  if (!Array.isArray(args) || args.length === 0) return 'console.error';
  return args
    .map((item) => {
      if (!item || typeof item !== 'object') return String(item);
      const rec = item as Record<string, unknown>;
      if (typeof rec.value === 'string') return rec.value;
      if (typeof rec.description === 'string') return rec.description;
      if (rec.value !== undefined) return JSON.stringify(rec.value);
      if (typeof rec.unserializableValue === 'string') return rec.unserializableValue;
      return typeof rec.type === 'string' ? rec.type : 'unknown';
    })
    .join(' ');
}

function killProcessGroup(child: ChildProcess | null, sig: NodeJS.Signals): void {
  if (!child || !child.pid) return;
  try {
    process.kill(-child.pid, sig);
  } catch {
    try {
      child.kill(sig);
    } catch {
      // already exited
    }
  }
}

async function waitForPageWsUrl(
  userDataDir: string,
  child: ChildProcess,
  getStderr: () => string,
  deadline: number,
): Promise<string> {
  const portFile = join(userDataDir, 'DevToolsActivePort');
  let port = 0;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`Chrome exited early (${child.exitCode}): ${getStderr().slice(-1000)}`);
    }
    if (existsSync(portFile)) {
      const first = readFileSync(portFile, 'utf8').split(/\r?\n/)[0]?.trim() ?? '';
      const parsed = Number.parseInt(first, 10);
      if (parsed > 0) {
        port = parsed;
        break;
      }
    }
    const m = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//.exec(getStderr());
    if (m) {
      port = Number.parseInt(m[1], 10);
      break;
    }
    await sleep(25);
  }
  if (!port) {
    throw new Error(`timed out waiting for Chrome DevTools port: ${getStderr().slice(-1000)}`);
  }
  while (Date.now() < deadline) {
    try {
      const resp = await fetch(`http://127.0.0.1:${port}/json/list`);
      if (resp.ok) {
        const list = (await resp.json()) as Array<Record<string, unknown>>;
        const page = list.find(
          (t) => t.type === 'page' && typeof t.webSocketDebuggerUrl === 'string',
        );
        if (page && typeof page.webSocketDebuggerUrl === 'string') {
          return page.webSocketDebuggerUrl;
        }
      }
    } catch {
      // retry until ready
    }
    await sleep(25);
  }
  throw new Error('timed out waiting for Chrome page target');
}

class CdpSession {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<
    number,
    { resolve: (v: Record<string, unknown>) => void; reject: (e: Error) => void }
  >();
  private onEvent: (method: string, params: Record<string, unknown>) => void;

  private constructor(
    ws: WebSocket,
    onEvent: (method: string, params: Record<string, unknown>) => void,
  ) {
    this.ws = ws;
    this.onEvent = onEvent;
    ws.addEventListener('message', (ev) => {
      const text = typeof ev.data === 'string' ? ev.data : String(ev.data);
      const msg = JSON.parse(text) as Record<string, unknown>;
      if (typeof msg.id === 'number') {
        const slot = this.pending.get(msg.id);
        if (!slot) return;
        this.pending.delete(msg.id);
        if (msg.error && typeof msg.error === 'object') {
          const errMsg = (msg.error as Record<string, unknown>).message ?? 'CDP error';
          slot.reject(new Error(String(errMsg)));
        } else {
          slot.resolve((msg.result as Record<string, unknown>) ?? {});
        }
      } else if (typeof msg.method === 'string') {
        this.onEvent(msg.method, (msg.params as Record<string, unknown>) ?? {});
      }
    });
    const failAll = (reason: string): void => {
      for (const slot of this.pending.values()) slot.reject(new Error(reason));
      this.pending.clear();
    };
    ws.addEventListener('close', () => failAll('CDP WebSocket closed'));
    ws.addEventListener('error', () => failAll('CDP WebSocket error'));
  }

  static async connect(
    wsUrl: string,
    onEvent: (method: string, params: Record<string, unknown>) => void,
    timeoutMs: number,
  ): Promise<CdpSession> {
    const ws = new WebSocket(wsUrl);
    await new Promise<void>((res, rej) => {
      const timer = setTimeout(() => {
        ws.close();
        rej(new Error(`CDP WebSocket connect timed out: ${wsUrl}`));
      }, timeoutMs);
      ws.addEventListener(
        'open',
        () => {
          clearTimeout(timer);
          res();
        },
        { once: true },
      );
      ws.addEventListener(
        'error',
        () => {
          clearTimeout(timer);
          rej(new Error(`CDP WebSocket connect failed: ${wsUrl}`));
        },
        { once: true },
      );
    });
    return new CdpSession(ws, onEvent);
  }

  send(
    method: string,
    params: Record<string, unknown> = {},
    timeoutMs = 15_000,
  ): Promise<Record<string, unknown>> {
    const id = this.nextId;
    this.nextId += 1;
    return new Promise((res, rej) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rej(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(timer);
          res(v);
        },
        reject: (e) => {
          clearTimeout(timer);
          rej(e);
        },
      });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  close(): void {
    try {
      this.ws.close();
    } catch {
      // ignore
    }
  }
}

async function main(): Promise<void> {
  const args = parseArgs(process.argv.slice(2));
  const deadline = Date.now() + args.timeoutMs;
  const chromeBin = resolveChrome(args.chrome);
  mkdirSync(args.outDir, { recursive: true });
  const userDataDir = makeTempDir('imp-cdp-');

  let child: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let stderrBuf = '';

  const onSig = (): void => {
    killProcessGroup(child, 'SIGKILL');
    rmSync(userDataDir, { recursive: true, force: true });
    process.exit(130);
  };
  process.once('SIGTERM', onSig);
  process.once('SIGINT', onSig);

  try {
    const launchT0 = Date.now();
    child = spawn(
      chromeBin,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-setuid-sandbox',
        '--disable-dev-shm-usage',
        '--disable-gpu',
        '--no-first-run',
        '--no-default-browser-check',
        '--disable-background-networking',
        '--disable-extensions',
        '--disable-sync',
        '--mute-audio',
        '--remote-debugging-address=127.0.0.1',
        '--remote-debugging-port=0',
        `--user-data-dir=${userDataDir}`,
        'about:blank',
      ],
      { detached: true, stdio: ['ignore', 'ignore', 'pipe'] },
    );
    child.stderr?.on('data', (chunk: Buffer) => {
      stderrBuf = (stderrBuf + chunk.toString('utf8')).slice(-8192);
    });

    const wsUrl = await waitForPageWsUrl(
      userDataDir,
      child,
      () => stderrBuf,
      Math.min(deadline, Date.now() + 15_000),
    );
    const chromeLaunchMs = Date.now() - launchT0;

    let gen = 0;
    let active = false;
    let loadSeq = 0;
    let lastNetActivity = Date.now();
    const requests = new Map<string, ReqMeta>();
    const inflight = new Set<string>();
    let consoleErrors: string[] = [];
    let pageErrors: string[] = [];
    let httpErrors: string[] = [];
    let networkFailures: string[] = [];

    cdp = await CdpSession.connect(
      wsUrl,
      (method, params) => {
        if (method === 'Page.loadEventFired') {
          loadSeq += 1;
          return;
        }
        if (!active) return;
        if (method === 'Runtime.exceptionThrown') {
          const details = (params.exceptionDetails ?? {}) as Record<string, unknown>;
          const exc = (details.exception ?? {}) as Record<string, unknown>;
          const desc =
            (typeof exc.description === 'string' && exc.description) ||
            (typeof details.text === 'string' && details.text) ||
            'runtime exception';
          pageErrors.push(`Exception: ${desc}`);
        } else if (method === 'Runtime.consoleAPICalled') {
          if (params.type === 'error') {
            consoleErrors.push(`Console: ${formatConsoleArgs(params.args)}`);
          }
        } else if (method === 'Log.entryAdded') {
          const entry = (params.entry ?? {}) as Record<string, unknown>;
          if (entry.level === 'error') {
            const text = typeof entry.text === 'string' ? entry.text : 'log error';
            const url = typeof entry.url === 'string' ? entry.url : '';
            const isFav = isFaviconUrl(url) || text.includes('/favicon.ico');
            const isHttpDup =
              entry.source === 'network' &&
              (text.includes('status of 4') || text.includes('status of 5'));
            if (!isFav && !isHttpDup) {
              consoleErrors.push(url ? `Log: ${text} (${url})` : `Log: ${text}`);
            }
          }
        } else if (method === 'Network.requestWillBeSent') {
          const rid = typeof params.requestId === 'string' ? params.requestId : '';
          const req = (params.request ?? {}) as Record<string, unknown>;
          const url = typeof req.url === 'string' ? req.url : '';
          const type = typeof params.type === 'string' ? params.type : '';
          if (rid && url) {
            const streaming = isStreamingRequest(url, type);
            requests.set(rid, { url, type, gen, streaming });
            if (!isFaviconUrl(url) && !streaming) {
              inflight.add(rid);
              lastNetActivity = Date.now();
            }
          }
        } else if (method === 'Network.responseReceived') {
          const rid = typeof params.requestId === 'string' ? params.requestId : '';
          const meta = requests.get(rid);
          if (meta && meta.gen !== gen) return;
          const resp = (params.response ?? {}) as Record<string, unknown>;
          const url = typeof resp.url === 'string' ? resp.url : (meta?.url ?? '');
          const status = typeof resp.status === 'number' ? resp.status : 0;
          const mime = typeof resp.mimeType === 'string' ? resp.mimeType : '';
          if (mime.toLowerCase().startsWith('text/event-stream')) {
            if (meta) meta.streaming = true;
            if (rid) inflight.delete(rid);
          }
          if (status >= 400 && !isFaviconUrl(url)) {
            httpErrors.push(`HTTP ${status} ${url}`);
          }
        } else if (method === 'Network.loadingFinished') {
          const rid = typeof params.requestId === 'string' ? params.requestId : '';
          if (inflight.delete(rid)) lastNetActivity = Date.now();
        } else if (method === 'Network.loadingFailed') {
          const rid = typeof params.requestId === 'string' ? params.requestId : '';
          if (inflight.delete(rid)) lastNetActivity = Date.now();
          const meta = requests.get(rid);
          if (!meta || meta.gen !== gen) return;
          const type = typeof params.type === 'string' ? params.type : meta.type;
          const errorText =
            typeof params.errorText === 'string' ? params.errorText : 'network failure';
          const canceled = params.canceled === true;
          if (isFaviconUrl(meta.url)) return;
          if (
            (canceled || errorText === 'net::ERR_ABORTED') &&
            (meta.streaming || isStreamingRequest(meta.url, type))
          ) {
            return;
          }
          networkFailures.push(`${errorText} ${meta.url}`);
        }
      },
      Math.max(1000, Math.min(10_000, deadline - Date.now())),
    );

    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable');
    await cdp.send('Network.enable');

    const captures: CaptureEntry[] = [];
    let lastUrl = '';
    let idx = 0;

    for (const route of args.paths) {
      const url = `${args.baseUrl}${route}`;
      for (const vp of args.viewports) {
        idx += 1;
        const capT0 = Date.now();
        const rem = (): number => Math.max(500, deadline - Date.now());
        if (Date.now() >= deadline) {
          throw new Error('CDP capture exceeded overall timeout');
        }

        active = false;
        await cdp.send(
          'Emulation.setDeviceMetricsOverride',
          {
            width: vp.width,
            height: vp.height,
            deviceScaleFactor: 1,
            mobile: vp.mobile,
          },
          Math.min(5000, rem()),
        );

        gen += 1;
        inflight.clear();
        consoleErrors = [];
        pageErrors = [];
        httpErrors = [];
        networkFailures = [];
        const prevLoadSeq = loadSeq;
        lastNetActivity = Date.now();
        active = true;

        const sameDocHashOnly =
          lastUrl !== '' &&
          lastUrl !== url &&
          lastUrl.split('#')[0] === url.split('#')[0] &&
          url.includes('#');
        if (url === lastUrl) {
          await cdp.send('Page.reload', { ignoreCache: false }, Math.min(10_000, rem()));
        } else {
          const nav = await cdp.send('Page.navigate', { url }, Math.min(10_000, rem()));
          if (typeof nav.errorText === 'string' && nav.errorText.length > 0) {
            networkFailures.push(`${nav.errorText} ${url}`);
          }
        }
        lastUrl = url;

        if (!sameDocHashOnly) {
          const loadDeadline = Math.min(deadline, Date.now() + 10_000);
          while (loadSeq === prevLoadSeq && Date.now() < loadDeadline) {
            await sleep(20);
          }
        }

        const idleDeadline = Math.min(deadline, Date.now() + 2500);
        while (Date.now() < idleDeadline) {
          if (inflight.size === 0 && Date.now() - lastNetActivity >= 120) break;
          await sleep(20);
        }

        const evalRes = await cdp.send(
          'Runtime.evaluate',
          {
            expression: `new Promise((resolve) => {
              let done = false;
              const finish = () => {
                if (done) return;
                done = true;
                const de = document.documentElement;
                resolve({
                  scrollWidth: de ? de.scrollWidth : 0,
                  clientWidth: de ? de.clientWidth : (window.innerWidth || 0),
                });
              };
              const t = setTimeout(finish, 200);
              if (typeof requestAnimationFrame === 'function') {
                requestAnimationFrame(() => requestAnimationFrame(() => { clearTimeout(t); finish(); }));
              } else {
                clearTimeout(t);
                finish();
              }
            })`,
            awaitPromise: true,
            returnByValue: true,
          },
          Math.min(5000, rem()),
        );
        const val = ((evalRes.result as Record<string, unknown> | undefined)?.value ??
          {}) as Record<string, unknown>;
        const scrollWidth = typeof val.scrollWidth === 'number' ? Math.round(val.scrollWidth) : 0;
        const clientWidth = typeof val.clientWidth === 'number' ? Math.round(val.clientWidth) : 0;

        const shot = await cdp.send(
          'Page.captureScreenshot',
          { format: 'png' },
          Math.min(10_000, rem()),
        );
        active = false;
        const dataB64 = typeof shot.data === 'string' ? shot.data : '';
        const png = Buffer.from(dataB64, 'base64');
        const fileName = `${String(idx).padStart(2, '0')}_${slugifyPath(route)}_${vp.label}.png`;
        const screenshot = join(args.outDir, fileName);
        writeFileSync(screenshot, png);

        const baseline = clientWidth > 0 ? Math.min(clientWidth, vp.width) : vp.width;
        const overflowPx = Math.max(0, scrollWidth - baseline);
        const failures: string[] = [];
        if (png.length === 0) failures.push('empty screenshot');
        if (consoleErrors.length > 0) failures.push(`${consoleErrors.length} console error(s)`);
        if (pageErrors.length > 0) failures.push(`${pageErrors.length} page error(s)`);
        if (httpErrors.length > 0) failures.push(`${httpErrors.length} HTTP>=400 error(s)`);
        if (networkFailures.length > 0) {
          failures.push(`${networkFailures.length} network failure(s)`);
        }
        if (overflowPx > 0) failures.push(`horizontal overflow ${overflowPx}px`);

        captures.push({
          path: route,
          url,
          viewport: vp.label,
          width: vp.width,
          height: vp.height,
          mobile: vp.mobile,
          screenshot,
          screenshot_bytes: png.length,
          elapsed_ms: Date.now() - capT0,
          scroll_width: scrollWidth,
          client_width: clientWidth,
          overflow_px: overflowPx,
          console_errors: consoleErrors,
          page_errors: pageErrors,
          http_errors: httpErrors,
          network_failures: networkFailures,
          passed: failures.length === 0,
          failures,
        });
      }
    }

    const totals = {
      captures: captures.length,
      console_errors: captures.reduce((n, c) => n + c.console_errors.length, 0),
      page_errors: captures.reduce((n, c) => n + c.page_errors.length, 0),
      http_errors: captures.reduce((n, c) => n + c.http_errors.length, 0),
      network_failures: captures.reduce((n, c) => n + c.network_failures.length, 0),
      overflow_violations: captures.reduce((n, c) => n + (c.overflow_px > 0 ? 1 : 0), 0),
    };
    const allPassed = captures.every((c) => c.passed);
    process.stdout.write(
      `${JSON.stringify({ captures, totals, chrome_launch_ms: chromeLaunchMs })}\n`,
    );
    if (!allPassed) process.exitCode = 1;
  } finally {
    process.removeListener('SIGTERM', onSig);
    process.removeListener('SIGINT', onSig);
    cdp?.close();
    if (child && child.exitCode === null) {
      killProcessGroup(child, 'SIGTERM');
      const stopBy = Date.now() + 250;
      while (child.exitCode === null && Date.now() < stopBy) {
        await sleep(20);
      }
      if (child.exitCode === null) killProcessGroup(child, 'SIGKILL');
    }
    rmSync(userDataDir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  const msg = err instanceof Error ? err.message : String(err);
  process.stderr.write(`cdp_capture: ${msg}\n`);
  process.exit(1);
});
