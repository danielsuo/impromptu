// Reusable headless Chrome CDP Tier-A craft auditor (clients/web/SPEC.md).
// Verifies across any <imp-*> component:
//   1. 0px (< 0.5px) 9-state bounding-box stability (zero layout shift)
//   2. 3 themes (default, warm-paper, terminal) x light/dark WCAG AA + data-contrast="more" AAA
//   3. Unclipped :focus-visible ring (real keyboard Tab, >= 2px outline, non-transparent, unclipped)
//   4. >= 44x44px coarse-pointer hit targets (CDP Emulation.setEmulatedMedia any-pointer: coarse)
//   5. RTL logical mirror (dir="rtl")
//   6. Reduced-motion (prefers-reduced-motion: reduce + data-motion="reduce") & forced-colors: active
//   7. 0 listener / MutationObserver / ResizeObserver / IntersectionObserver / rAF / timer / drivable leak across 50x mount/unmount

import { spawn, type ChildProcess } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { stripTypeScriptTypes } from 'node:module';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
export const UI_ROOT = resolve(HERE, '..');

export const TIER_A_THEMES = ['default', 'warm-paper', 'terminal'] as const;
export const TIER_A_MODES = ['light', 'dark'] as const;
export const TIER_A_CONTRASTS = ['normal', 'more'] as const;
export type TierATheme = (typeof TIER_A_THEMES)[number];
export type TierAMode = (typeof TIER_A_MODES)[number];
export type TierAContrast = (typeof TIER_A_CONTRASTS)[number];

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

export interface CdpClient {
  send<T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T>;
  eval<T>(expression: string): Promise<T>;
  setMedia(features: ReadonlyArray<{ readonly name: string; readonly value: string }>): Promise<void>;
  close(): void;
}

export interface CdpHarness {
  readonly cdp: CdpClient;
  readonly baseUrl: string;
  readonly tmpDir: string;
  readonly pageErrors: string[];
  close(): Promise<void>;
}

export interface TierAComponentSpec {
  readonly tag: string;
  /** JS expression creating and returning a fresh element to mount inside `stage`. */
  readonly mountExpr: string;
  /** JS expressions mutating `el` across states whose width/height must shift by < 0.5px. */
  readonly zeroShiftSteps: readonly string[];
  /** Selector (relative to `el`, or `':scope'`) for primary text contrast (AA >= 4.5, AAA >= 7.0). */
  readonly textSelector?: string;
  /** Selector for graphical/border contrast (AA >= 3.0, AAA >= 4.5); checks border or bg vs ancestor. */
  readonly uiSelector?: string;
  readonly uiChannel?: 'border' | 'bg';
  /** Selector for focusable target (':scope' or inner control). */
  readonly focusSelector?: string;
  /** Selector whose outline carries the `:focus-visible` ring (defaults to `focusSelector`). */
  readonly focusRingSelector?: string;
  /** Selector for coarse-pointer >= 44x44px hit box (':scope' or inner control; checks >= 44 on both axes, or pseudo/control). */
  readonly coarseSelector?: string;
  /** Optional RTL assertion expression `(el, ltrInfo, rtlInfo) => boolean`; default checks direction === 'rtl' and inline flip. */
  readonly rtlCheckExpr?: string;
  /** Number of mount/unmount cycles for leak audit (default 50). */
  readonly leakCycles?: number;
}

export interface TierAComponentReport {
  readonly tag: string;
  readonly maxWidthShiftPx: number;
  readonly maxHeightShiftPx: number;
  readonly contrastCellsChecked: number;
  readonly minNormalTextRatio: number;
  readonly minMoreTextRatio: number;
  readonly minNormalUiRatio: number;
  readonly minMoreUiRatio: number;
  readonly focusOutlinePx: number;
  readonly focusUnclipped: boolean;
  readonly coarseWidthPx: number;
  readonly coarseHeightPx: number;
  readonly rtlVerified: boolean;
  readonly reducedMotionInstant: boolean;
  readonly forcedColorsVerified: boolean;
  readonly leakCycles: number;
  readonly leakedListeners: number;
  readonly leakedObservers: number;
  readonly leakedTimers: number;
  readonly leakedRafs: number;
  readonly leakedDrivables: number;
  readonly failures: readonly string[];
}

export function findChromeBin(): string | null {
  const candidates = [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ].filter((v): v is string => Boolean(v));
  return candidates.find((p) => existsSync(p)) ?? null;
}

export function resolveTmpParent(): string {
  const root = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
  return existsSync(root) ? root : tmpdir();
}

/**
 * Stops a headless Chrome child process (SIGTERM -> 3s SIGKILL -> bounded 5s
 * exit wait with cleared, unref'd timers) and removes its temporary profile
 * directory with async `fs/promises` `rm`.
 *
 * Async `rm` re-reads directories on `ENOTEMPTY` (unlike Node 22's `rmSync`,
 * which only retries `rmdirSync`) when an exiting Chrome helper flushes a late
 * file such as `Default/TransportSecurity`.
 */
export async function stopChromeAndCleanProfile(
  chrome: ChildProcess | null | undefined,
  profileDir: string | null | undefined,
): Promise<void> {
  if (chrome && chrome.exitCode === null && chrome.signalCode === null) {
    let onExit: (() => void) | undefined;
    const exited = new Promise<void>((res) => {
      onExit = () => res();
      chrome.once('exit', onExit);
    });
    try { chrome.kill('SIGTERM'); } catch { /* already exited */ }
    const killTimer = setTimeout(() => {
      try { chrome.kill('SIGKILL'); } catch { /* already exited */ }
    }, 3_000);
    killTimer.unref();
    let giveUp: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      exited,
      new Promise<void>((res) => {
        giveUp = setTimeout(res, 5_000);
        giveUp.unref();
      }),
    ]);
    clearTimeout(killTimer);
    clearTimeout(giveUp);
    if (onExit) chrome.off('exit', onExit);
  }
  if (profileDir) {
    await rm(profileDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
}

export async function connectCdp(wsUrl: string): Promise<CdpClient> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WebSocket error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void; timer: ReturnType<typeof setTimeout> }>();
  const failAll = (reason: string): void => {
    for (const [, slot] of pending) { clearTimeout(slot.timer); slot.rej(new Error(reason)); }
    pending.clear();
  };
  ws.addEventListener('close', () => failAll('CDP WebSocket closed'));
  ws.addEventListener('error', (e) => failAll(`CDP WebSocket error: ${String(e)}`));
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
    if (msg.id === undefined) return;
    const slot = pending.get(msg.id);
    if (!slot) return;
    pending.delete(msg.id);
    clearTimeout(slot.timer);
    if (msg.error) slot.rej(new Error(msg.error.message));
    else slot.res(msg.result ?? {});
  });
  const send = <T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}): Promise<T> =>
    new Promise<T>((res, rej) => {
      if (ws.readyState !== WebSocket.OPEN) { rej(new Error(`CDP WebSocket not open for ${method}`)); return; }
      const id = ++seq;
      const timer = setTimeout(() => { if (pending.delete(id)) rej(new Error(`CDP timeout on ${method}`)); }, 15_000);
      pending.set(id, { res: res as (v: Record<string, unknown>) => void, rej, timer });
      ws.send(JSON.stringify({ id, method, params }));
    });
  const evalJs = async <T>(expression: string): Promise<T> => {
    const out = await send<{
      result?: { value?: T; description?: string };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    }>('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (out.exceptionDetails) {
      throw new Error(out.exceptionDetails.exception?.description ?? out.exceptionDetails.text ?? 'Runtime.evaluate threw');
    }
    return out.result?.value as T;
  };
  return {
    send,
    eval: evalJs,
    async setMedia(features): Promise<void> {
      await send('Emulation.setEmulatedMedia', { media: 'screen', features: [...features] });
    },
    close(): void {
      for (const [, p] of pending) p.rej(new Error('CDP closed'));
      pending.clear();
      try { ws.close(); } catch { /* noop */ }
    },
  };
}

// Browser-side leak tracker installed BEFORE any component module loads, plus sRGB/OKLCH contrast solver.
const PAGE_PRELUDE_JS = `(() => {
  const tracker = {
    listeners: 0, mo: 0, ro: 0, io: 0,
    timers: new Set(), intervals: new Set(), rafs: new Set(),
    liveListeners: new Map(),
  };
  const origAdd = EventTarget.prototype.addEventListener;
  const origRem = EventTarget.prototype.removeEventListener;
  const keyOf = (type, fn, opts) => {
    const cap = typeof opts === 'boolean' ? opts : Boolean(opts && opts.capture);
    return type + (cap ? ':1' : ':0');
  };
  const onceMap = new WeakMap();
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (!fn) return origAdd.call(this, type, fn, opts);
    let byKey = tracker.liveListeners.get(this);
    if (!byKey) { byKey = new Map(); tracker.liveListeners.set(this, byKey); }
    const k = keyOf(type, fn, opts);
    let set = byKey.get(k);
    if (!set) { set = new Set(); byKey.set(k, set); }
    const isNew = !set.has(fn);
    if (isNew) {
      set.add(fn);
      tracker.listeners++;
      const sig = opts && typeof opts === 'object' ? opts.signal : null;
      if (sig && !sig.aborted) {
        origAdd.call(sig, 'abort', () => { if (set.delete(fn)) tracker.listeners--; }, { once: true });
      } else if (sig && sig.aborted) {
        set.delete(fn); tracker.listeners--;
      }
    }
    if (opts && typeof opts === 'object' && opts.once) {
      if (!isNew) return;
      let wm = onceMap.get(this);
      if (!wm) { wm = new Map(); onceMap.set(this, wm); }
      let km = wm.get(k);
      if (!km) { km = new WeakMap(); wm.set(k, km); }
      const wrapped = function(...a) { km.delete(fn); if (set.delete(fn)) tracker.listeners--; return typeof fn === 'function' ? fn.apply(this, a) : fn.handleEvent(...a); };
      km.set(fn, wrapped);
      return origAdd.call(this, type, wrapped, opts);
    }
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    const k = keyOf(type, fn, opts);
    const set = tracker.liveListeners.get(this)?.get(k);
    if (set && set.delete(fn)) tracker.listeners--;
    const km = fn ? onceMap.get(this)?.get(k) : null;
    const wrapped = km?.get(fn);
    if (wrapped) { km.delete(fn); return origRem.call(this, type, wrapped, opts); }
    return origRem.call(this, type, fn, opts);
  };
  for (const [name, key] of [['MutationObserver', 'mo'], ['ResizeObserver', 'ro'], ['IntersectionObserver', 'io']]) {
    const Orig = window[name];
    if (!Orig) continue;
    const active = new WeakSet();
    const origObs = Orig.prototype.observe;
    const origDis = Orig.prototype.disconnect;
    Orig.prototype.observe = function(...a) { if (!active.has(this)) { active.add(this); tracker[key]++; } return origObs.apply(this, a); };
    Orig.prototype.disconnect = function(...a) { if (active.delete(this)) tracker[key]--; return origDis.apply(this, a); };
  }
  const oST = window.setTimeout, oCT = window.clearTimeout;
  window.setTimeout = function(fn, ms, ...a) {
    const id = oST(function(...x) { tracker.timers.delete(id); return fn(...x); }, ms, ...a);
    tracker.timers.add(id); return id;
  };
  window.clearTimeout = function(id) { tracker.timers.delete(id); return oCT(id); };
  const oSI = window.setInterval, oCI = window.clearInterval;
  window.setInterval = function(fn, ms, ...a) { const id = oSI(fn, ms, ...a); tracker.intervals.add(id); return id; };
  window.clearInterval = function(id) { tracker.intervals.delete(id); return oCI(id); };
  const oRAF = window.requestAnimationFrame, oCAF = window.cancelAnimationFrame;
  window.requestAnimationFrame = function(fn) {
    const id = oRAF(function(t) { tracker.rafs.delete(id); return fn(t); });
    tracker.rafs.add(id); return id;
  };
  window.cancelAnimationFrame = function(id) { tracker.rafs.delete(id); return oCAF(id); };

  // Canvas 1x1 pixel color parser converting ANY CSS Color 4 (oklch, oklab, color-mix, color(srgb)) to sRGB [0..1, a].
  const cv = document.createElement('canvas'); cv.width = 1; cv.height = 1;
  const ctx = cv.getContext('2d', { willReadFrequently: true });
  const parseRgba = (css) => {
    if (!css || css === 'transparent' || css === 'rgba(0, 0, 0, 0)') return [0, 0, 0, 0];
    const srgb = css.match(/^color\\(srgb\\s+([\\d.eE+-]+)\\s+([\\d.eE+-]+)\\s+([\\d.eE+-]+)(?:\\s*\\/\\s*([\\d.eE+-]+))?\\)$/);
    if (srgb) return [Math.min(1, Math.max(0, +srgb[1])), Math.min(1, Math.max(0, +srgb[2])), Math.min(1, Math.max(0, +srgb[3])), srgb[4] !== undefined ? +srgb[4] : 1];
    const rgb = css.match(/^rgba?\\(\\s*([\\d.]+)[,\\s]+([\\d.]+)[,\\s]+([\\d.]+)(?:[,\\/\\s]+([\\d.]+))?\\s*\\)$/);
    if (rgb) return [+rgb[1] / 255, +rgb[2] / 255, +rgb[3] / 255, rgb[4] !== undefined ? +rgb[4] : 1];
    ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = 'rgba(0,0,0,0)'; ctx.fillStyle = css; ctx.fillRect(0, 0, 1, 1);
    const d = ctx.getImageData(0, 0, 1, 1).data;
    return [d[0] / 255, d[1] / 255, d[2] / 255, d[3] / 255];
  };
  const blend = (fg, bg) => {
    const a = fg[3] + bg[3] * (1 - fg[3]);
    if (a <= 0) return [1, 1, 1, 1];
    return [(fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a, (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a, (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a, a];
  };
  const effectiveBg = (el, skipSelf = false) => {
    const stack = [];
    let cur = skipSelf ? el.parentElement : el;
    while (cur) {
      const c = parseRgba(getComputedStyle(cur).backgroundColor);
      if (c[3] > 0) { stack.push(c); if (c[3] >= 0.999) break; }
      cur = cur.parentElement;
    }
    let out = [1, 1, 1, 1];
    for (let i = stack.length - 1; i >= 0; i--) out = blend(stack[i], out);
    return out;
  };
  const lin = (c) => (c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4));
  const lum = (c) => 0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2]);
  const contrast = (fgCss, bgRgba) => {
    const fg = blend(parseRgba(fgCss), bgRgba);
    const l1 = lum(fg), l2 = lum(bgRgba);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  };
  window.__tierA = { tracker, parseRgba, blend, effectiveBg, contrast };
})();`;

export interface LaunchTierAOptions {
  readonly componentCss: readonly string[];
  readonly componentModules: readonly string[];
  readonly extraHeadHtml?: string;
}

export async function launchTierAHarness(opts: LaunchTierAOptions): Promise<CdpHarness> {
  const chromeBin = findChromeBin();
  if (!chromeBin) throw new Error('Headless Chrome binary not found (set IMP_CHROME_BIN).');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-tier-a-'));
  const cssLinks = opts.componentCss.map((c) => `<link rel="stylesheet" href="${c}">`).join('\n');
  const modImports = opts.componentModules.map((m) => `import '${m}';`).join('\n');
  const indexHtml = `<!doctype html>
<html lang="en" data-theme="default" data-contrast="normal" data-motion="full" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="/dist/theme.css">
<link rel="stylesheet" href="/theme/themes/warm-paper.css">
<link rel="stylesheet" href="/theme/themes/terminal.css">
<link rel="stylesheet" href="/dist/boot.css">
${cssLinks}
${opts.extraHeadHtml ?? ''}
<style>
  body { margin: 0; padding: 24px; background: var(--imp-bg); color: var(--imp-fg); font-family: var(--imp-font-sans); }
  #stage { display: flex; flex-wrap: wrap; align-items: flex-start; gap: 16px; padding: 16px; min-inline-size: 320px; }
</style>
<script>${PAGE_PRELUDE_JS}</script>
</head>
<body>
<button id="focus-sentinel" type="button" style="position:fixed;inset-block-start:0;inset-inline-start:0;inline-size:1px;block-size:1px;opacity:0;padding:0;border:0">s</button>
<main id="stage"></main>
<script type="module">
import * as drivable from '/core/drivable.js';
import * as doors from '/core/doors.js';
${modImports}
window.__impDrivable = drivable;
window.__impDoors = doors;
window.__inspectDrivable = (ref) => drivable.defaultDrivableRegistry.inspectRef(ref);
window.__actDrivable = async (ref, command, args = {}, source = 'keyboard') => {
  const snap = drivable.defaultDrivableRegistry.inspectRef(ref);
  const res = await drivable.actOnDrivable(
    { ref, command, args, expectEpoch: snap ? snap.stateEpoch : 0 },
    { source, manifest: doors.FIRST_PARTY_MANIFEST },
  );
  if (!res.ok) throw new Error('actOnDrivable(' + command + ') failed: ' + res.code + ' ' + res.message);
  return res.value;
};
window.__tierAReady = true;
</script>
</body>
</html>`;

  const resolveAsset = (rel: string): string => {
    const direct = resolve(UI_ROOT, rel);
    if (existsSync(direct)) return direct;
    const m = rel.match(/^(components|core|theme|sdk)\/([a-z0-9_.-]+\.js)$/);
    return m ? resolve(UI_ROOT, m[1]!, 'dist', m[2]!) : direct;
  };

  const server: Server = createServer((req, res) => {
    const rawUrl = (req.url ?? '/').split('?')[0] ?? '/';
    if (rawUrl === '/' || rawUrl === '/index.html') {
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
      res.end(indexHtml);
      return;
    }
    const rel = normalize(decodeURIComponent(rawUrl)).replace(/^\/+/, '');
    const full = resolveAsset(rel);
    if (!full.startsWith(UI_ROOT + sep) || !existsSync(full)) {
      res.writeHead(404); res.end('not found'); return;
    }
    try {
      if (extname(full) === '.ts') {
        const js = stripTypeScriptTypes(readFileSync(full, 'utf8')).replace(
          /(from\s+['"]|import\s+['"]|\bimport\s*\(\s*['"])(\.[^'"]*?\/(?:components|core|theme)\/[a-z0-9_.-]+?)(?:\.(?:ts|js))?(['"])/g,
          '$1$2.js$3',
        );
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-store' });
        res.end(js);
        return;
      }
      const body = readFileSync(full);
      res.writeHead(200, { 'content-type': MIME[extname(full)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
      res.end(body);
    } catch {
      res.writeHead(500); res.end('error');
    }
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
  const baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

  let proc: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  const pageErrors: string[] = [];
  const cleanup = async (): Promise<void> => {
    try { cdp?.close(); } catch { /* noop */ }
    try {
      await stopChromeAndCleanProfile(proc, tmpDir);
    } finally {
      await new Promise<void>((r) => server.close(() => r()));
    }
  };

  try {
    proc = spawn(chromeBin, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--disable-background-networking',
      '--disable-extensions', '--window-size=1280,900',
      `--user-data-dir=${tmpDir}`, '--remote-debugging-port=0', 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Timed out waiting for Chrome DevTools WS: ${buf}`)), 20_000);
      proc!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(timer); res(m[1]); }
      });
      proc!.once('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited ${code}: ${buf}`)); });
    });

    const portMatch = /:(\d+)\//.exec(browserWs);
    const listResp = await fetch(`http://127.0.0.1:${portMatch![1]}/json/list`);
    const targets = (await listResp.json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
    const pageWs = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl)?.webSocketDebuggerUrl;
    if (!pageWs) throw new Error('No CDP page target found');

    cdp = await connectCdp(pageWs);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('DOM.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Browser.grantPermissions', { origin: baseUrl, permissions: ['clipboardReadWrite', 'clipboardSanitizedWrite'] }).catch(() => {});
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });

    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      const ok = await cdp.eval<boolean>('Boolean(window.__tierAReady)').catch(() => false);
      if (ok) break;
      await new Promise((r) => setTimeout(r, 25));
    }
    const ready = await cdp.eval<boolean>('Boolean(window.__tierAReady)');
    if (!ready) throw new Error('Tier-A page failed to initialize __tierAReady');
    await cdp.eval<void>(`window.addEventListener('error', (e) => { (window.__tierAErrs ??= []).push(String(e.message)); });
      window.addEventListener('unhandledrejection', (e) => { (window.__tierAErrs ??= []).push(String(e.reason)); });`);

    return {
      cdp, baseUrl, tmpDir, pageErrors,
      async close(): Promise<void> {
        const errs = await cdp!.eval<string[]>('window.__tierAErrs ?? []').catch(() => []);
        pageErrors.push(...errs);
        await cleanup();
      },
    };
  } catch (err) {
    await cleanup();
    throw err;
  }
}

export async function pressKey(cdp: CdpClient, key: string, code: string, vk: number): Promise<void> {
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
}

export async function auditTierAComponent(cdp: CdpClient, spec: TierAComponentSpec): Promise<TierAComponentReport> {
  const failures: string[] = [];
  const cycles = spec.leakCycles ?? 50;

  // Reset clean environment.
  await cdp.setMedia([
    { name: 'prefers-color-scheme', value: 'light' },
    { name: 'prefers-reduced-motion', value: 'no-preference' },
    { name: 'prefers-contrast', value: 'no-preference' },
    { name: 'forced-colors', value: 'none' },
    { name: 'pointer', value: 'fine' },
    { name: 'any-pointer', value: 'fine' },
    { name: 'hover', value: 'hover' },
  ]);

  // 1. 0px (< 0.5px) 9-state shift check.
  const shift = await cdp.eval<{ maxW: number; maxH: number; detail: string }>(`(async () => {
    const html = document.documentElement;
    html.setAttribute('data-theme', 'default'); html.setAttribute('data-contrast', 'normal');
    html.setAttribute('data-motion', 'reduce'); html.setAttribute('dir', 'ltr'); html.style.colorScheme = 'light';
    const stage = document.getElementById('stage'); stage.replaceChildren();
    const el = (${spec.mountExpr});
    if (!el.isConnected) stage.appendChild(el);
    await new Promise(r => requestAnimationFrame(r));
    const base = el.getBoundingClientRect();
    let maxW = 0, maxH = 0, detail = '';
    const steps = ${JSON.stringify(spec.zeroShiftSteps)};
    for (const step of steps) {
      const fn = new Function('el', step);
      await fn(el);
      await new Promise(r => requestAnimationFrame(r));
      const r = el.getBoundingClientRect();
      const dw = Math.abs(r.width - base.width), dh = Math.abs(r.height - base.height);
      if (dw > maxW) { maxW = dw; detail = step + ' dw=' + dw.toFixed(3); }
      if (dh > maxH) { maxH = dh; detail = step + ' dh=' + dh.toFixed(3); }
    }
    stage.replaceChildren();
    html.setAttribute('data-motion', 'full');
    return { maxW, maxH, detail };
  })()`);
  if (shift.maxW >= 0.5 || shift.maxH >= 0.5) {
    failures.push(`${spec.tag}: 9-state layout shift >= 0.5px (dw=${shift.maxW.toFixed(2)}, dh=${shift.maxH.toFixed(2)}: ${shift.detail})`);
  }

  // 2. 3 themes x light/dark AA + data-contrast="more" AAA contrast audit (plus distinct-theme proof).
  const distinctThemeBgs = await cdp.eval<number>(`(() => {
    const html = document.documentElement, seen = new Set();
    html.setAttribute('data-contrast', 'normal'); html.style.colorScheme = 'light';
    for (const t of ${JSON.stringify(TIER_A_THEMES)}) {
      html.setAttribute('data-theme', t);
      seen.add(getComputedStyle(html).getPropertyValue('--imp-bg').trim());
    }
    html.setAttribute('data-theme', 'default');
    return seen.size;
  })()`);
  if (distinctThemeBgs !== TIER_A_THEMES.length) {
    failures.push(`${spec.tag}: expected ${TIER_A_THEMES.length} distinct --imp-bg theme tokens, got ${distinctThemeBgs}`);
  }
  let contrastCellsChecked = 0;
  let minNormalTextRatio = Infinity, minMoreTextRatio = Infinity;
  let minNormalUiRatio = Infinity, minMoreUiRatio = Infinity;
  for (const theme of TIER_A_THEMES) {
    for (const mode of TIER_A_MODES) {
      await cdp.setMedia([{ name: 'prefers-color-scheme', value: mode }]);
      for (const contrast of TIER_A_CONTRASTS) {
        const cell = await cdp.eval<{ textRatio: number | null; uiRatio: number | null }>(`(async () => {
          const { effectiveBg, contrast } = window.__tierA;
          const html = document.documentElement;
          html.setAttribute('data-theme', ${JSON.stringify(theme)});
          html.setAttribute('data-contrast', ${JSON.stringify(contrast)});
          html.style.colorScheme = ${JSON.stringify(mode)};
          const stage = document.getElementById('stage'); stage.replaceChildren();
          const el = (${spec.mountExpr});
          if (!el.isConnected) stage.appendChild(el);
          await new Promise(r => requestAnimationFrame(r));
          const pick = (sel) => !sel || sel === ':scope' ? el : el.querySelector(sel);
          let textRatio = null, uiRatio = null;
          const tEl = ${JSON.stringify(spec.textSelector ?? null)} ? pick(${JSON.stringify(spec.textSelector ?? null)}) : null;
          if (tEl) textRatio = contrast(getComputedStyle(tEl).color, effectiveBg(tEl, false));
          const uEl = ${JSON.stringify(spec.uiSelector ?? null)} ? pick(${JSON.stringify(spec.uiSelector ?? null)}) : null;
          if (uEl) {
            const cs = getComputedStyle(uEl);
            const col = ${JSON.stringify(spec.uiChannel ?? 'border')} === 'bg' ? cs.backgroundColor : cs.borderTopColor;
            uiRatio = contrast(col, effectiveBg(uEl, true));
          }
          stage.replaceChildren();
          return { textRatio, uiRatio };
        })()`);
        contrastCellsChecked++;
        const minTxt = contrast === 'more' ? 7.0 : 4.5;
        const minUi = contrast === 'more' ? 4.5 : 3.0;
        if (spec.textSelector && cell.textRatio === null) {
          failures.push(`${spec.tag}: textSelector '${spec.textSelector}' matched null (${theme}/${mode}/${contrast})`);
        } else if (cell.textRatio !== null) {
          if (contrast === 'more') minMoreTextRatio = Math.min(minMoreTextRatio, cell.textRatio);
          else minNormalTextRatio = Math.min(minNormalTextRatio, cell.textRatio);
          if (cell.textRatio + 0.02 < minTxt) {
            failures.push(`${spec.tag}: text contrast ${cell.textRatio.toFixed(2)} < ${minTxt} (${theme}/${mode}/${contrast})`);
          }
        }
        if (spec.uiSelector && cell.uiRatio === null) {
          failures.push(`${spec.tag}: uiSelector '${spec.uiSelector}' matched null (${theme}/${mode}/${contrast})`);
        } else if (cell.uiRatio !== null) {
          if (contrast === 'more') minMoreUiRatio = Math.min(minMoreUiRatio, cell.uiRatio);
          else minNormalUiRatio = Math.min(minNormalUiRatio, cell.uiRatio);
          if (cell.uiRatio + 0.02 < minUi) {
            failures.push(`${spec.tag}: UI contrast ${cell.uiRatio.toFixed(2)} < ${minUi} (${theme}/${mode}/${contrast})`);
          }
        }
      }
    }
  }

  // 3. Unclipped :focus-visible ring via real keyboard Tab.
  await cdp.setMedia([{ name: 'prefers-color-scheme', value: 'light' }]);
  await cdp.eval<void>(`(() => {
    const html = document.documentElement;
    html.setAttribute('data-theme', 'default'); html.setAttribute('data-contrast', 'normal'); html.style.colorScheme = 'light';
    const stage = document.getElementById('stage'); stage.replaceChildren();
    const el = (${spec.mountExpr});
    if (!el.isConnected) stage.appendChild(el);
    window.__focusTarget = el;
    document.getElementById('focus-sentinel').focus();
  })()`);
  await pressKey(cdp, 'Tab', 'Tab', 9);
  const focus = await cdp.eval<{ outlinePx: number; unclipped: boolean; matched: boolean; minRingRatio: number; ringFail: string }>(`(() => {
    const el = window.__focusTarget, html = document.documentElement, A = window.__tierA;
    const ringSel = ${JSON.stringify(spec.focusRingSelector ?? spec.focusSelector ?? ':scope')};
    const focSel = ${JSON.stringify(spec.focusSelector ?? ':scope')};
    const pick = (s) => s === ':scope' ? el : el.querySelector(s);
    const fEl = pick(focSel), rEl = pick(ringSel);
    const matched = Boolean(fEl && (document.activeElement === fEl || fEl.contains(document.activeElement)));
    const cs = rEl ? getComputedStyle(rEl) : null;
    const ow = cs && cs.outlineStyle !== 'none' ? parseFloat(cs.outlineWidth || '0') : 0;
    const off = cs ? parseFloat(cs.outlineOffset || '0') : 0;
    const alpha = cs ? A.parseRgba(cs.outlineColor)[3] : 0;
    let unclipped = Boolean(rEl && ow >= 1.5 && alpha > 0.5);
    if (unclipped && rEl) {
      const rr = rEl.getBoundingClientRect(), pad = ow + Math.max(0, off);
      let anc = rEl.parentElement;
      while (anc && anc !== document.body) {
        const acs = getComputedStyle(anc);
        if (/(hidden|clip|scroll|auto)/.test(acs.overflowX + ' ' + acs.overflowY)) {
          const ar = anc.getBoundingClientRect();
          if (rr.left - pad < ar.left - 0.5 || rr.right + pad > ar.right + 0.5 || rr.top - pad < ar.top - 0.5 || rr.bottom + pad > ar.bottom + 0.5) {
            unclipped = false; break;
          }
        }
        anc = anc.parentElement;
      }
    }
    let minRingRatio = Infinity, ringFail = '';
    if (rEl && matched) {
      for (const theme of ${JSON.stringify(TIER_A_THEMES)}) {
        for (const mode of ${JSON.stringify(TIER_A_MODES)}) {
          for (const contrast of ${JSON.stringify(TIER_A_CONTRASTS)}) {
            html.setAttribute('data-theme', theme); html.setAttribute('data-contrast', contrast); html.style.colorScheme = mode;
            const rcs = getComputedStyle(rEl);
            const bg = A.effectiveBg(rEl, true);
            const ratio = A.contrast(rcs.outlineColor, bg);
            minRingRatio = Math.min(minRingRatio, ratio);
            const req = contrast === 'more' ? 4.5 : 3.0;
            if (!ringFail && ratio + 0.02 < req) ringFail = theme + '/' + mode + '/' + contrast + '=' + ratio.toFixed(2) + '<' + req;
          }
        }
      }
    }
    html.setAttribute('data-theme', 'default'); html.setAttribute('data-contrast', 'normal'); html.style.colorScheme = 'light';
    delete window.__focusTarget;
    document.getElementById('stage').replaceChildren();
    return { outlinePx: ow, unclipped, matched, minRingRatio: Number.isFinite(minRingRatio) ? minRingRatio : 0, ringFail };
  })()`);
  if (!focus.matched || focus.outlinePx < 1.5 || !focus.unclipped || Boolean(focus.ringFail)) {
    failures.push(`${spec.tag}: :focus-visible ring failed (matched=${focus.matched}, outline=${focus.outlinePx}px, unclipped=${focus.unclipped}, minRatio=${focus.minRingRatio.toFixed(2)}, fail=${focus.ringFail || 'none'})`);
  }

  // 4. Coarse pointer >= 44x44px hit target.
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: true });
  await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  const coarse = await cdp.eval<{ w: number; h: number; matched: boolean }>(`(async () => {
    const stage = document.getElementById('stage'); stage.replaceChildren();
    const el = (${spec.mountExpr});
    if (!el.isConnected) stage.appendChild(el);
    await new Promise(r => requestAnimationFrame(r));
    const matched = matchMedia('(any-pointer: coarse)').matches;
    const sel = ${JSON.stringify(spec.coarseSelector ?? ':scope')};
    const t = sel === ':scope' ? el : el.querySelector(sel);
    const r = t.getBoundingClientRect();
    stage.replaceChildren();
    return { w: r.width, h: r.height, matched };
  })()`);
  await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
  await cdp.send('Emulation.clearDeviceMetricsOverride');
  if (!coarse.matched || coarse.w + 0.5 < 44 || coarse.h + 0.5 < 44) {
    failures.push(`${spec.tag}: coarse hit target ${coarse.w.toFixed(1)}x${coarse.h.toFixed(1)} < 44x44px (matched=${coarse.matched})`);
  }

  // 5. RTL logical mirror.
  const rtlVerified = await cdp.eval<boolean>(`(async () => {
    const html = document.documentElement, stage = document.getElementById('stage');
    html.setAttribute('dir', 'ltr'); stage.replaceChildren();
    const a = (${spec.mountExpr}); if (!a.isConnected) stage.appendChild(a);
    await new Promise(r => requestAnimationFrame(r));
    const ltrRect = a.getBoundingClientRect(), sr = stage.getBoundingClientRect();
    const ltrStart = ltrRect.left - sr.left;
    html.setAttribute('dir', 'rtl');
    await new Promise(r => requestAnimationFrame(r));
    const rtlRect = a.getBoundingClientRect(), sr2 = stage.getBoundingClientRect();
    const rtlStart = sr2.right - rtlRect.right;
    const dirOk = getComputedStyle(a).direction === 'rtl' && Math.abs(ltrStart - rtlStart) < 1.5;
    const custom = ${spec.rtlCheckExpr ? `await (${spec.rtlCheckExpr})(a)` : 'true'};
    stage.replaceChildren(); html.setAttribute('dir', 'ltr');
    return Boolean(dirOk && custom);
  })()`);
  if (!rtlVerified) failures.push(`${spec.tag}: RTL logical mirror failed`);

  // 6. Reduced-motion (tested independently: OS media query with no data-motion attr, AND data-motion="reduce" with no-preference) & forced-colors.
  const checkInstantTransitions = (dataMotion: 'reduce' | null): Promise<boolean> =>
    cdp.eval<boolean>(`(async () => {
      const html = document.documentElement, stage = document.getElementById('stage');
      if (${JSON.stringify(dataMotion)}) html.setAttribute('data-motion', ${JSON.stringify(dataMotion)});
      else html.removeAttribute('data-motion');
      stage.replaceChildren();
      const el = (${spec.mountExpr}); if (!el.isConnected) stage.appendChild(el);
      await new Promise(r => requestAnimationFrame(r));
      const ok = [el, ...el.querySelectorAll('*')].every((n) => {
        const durs = getComputedStyle(n).transitionDuration.split(',').map((s) => s.trim().endsWith('ms') ? parseFloat(s) : parseFloat(s) * 1000);
        return durs.every((d) => !Number.isFinite(d) || d <= 1);
      });
      stage.replaceChildren(); html.setAttribute('data-motion', 'full');
      return ok;
    })()`);
  await cdp.setMedia([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
  const mediaReducedOk = await checkInstantTransitions(null);
  await cdp.setMedia([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
  const attrReducedOk = await checkInstantTransitions('reduce');
  const reducedMotionInstant = mediaReducedOk && attrReducedOk;
  if (!reducedMotionInstant) {
    failures.push(`${spec.tag}: non-zero transition-duration under reduced motion (media=${mediaReducedOk}, data-motion=${attrReducedOk})`);
  }

  await cdp.setMedia([{ name: 'prefers-reduced-motion', value: 'no-preference' }, { name: 'forced-colors', value: 'active' }]);
  const forcedColorsVerified = await cdp.eval<boolean>(`(async () => {
    const stage = document.getElementById('stage'); stage.replaceChildren();
    const el = (${spec.mountExpr}); if (!el.isConnected) stage.appendChild(el);
    await new Promise(r => requestAnimationFrame(r));
    const matched = matchMedia('(forced-colors: active)').matches;
    const r = el.getBoundingClientRect();
    const uiSel = ${JSON.stringify(spec.uiSelector ?? ':scope')};
    const uEl = uiSel === ':scope' ? el : (el.querySelector(uiSel) || el);
    const ucs = getComputedStyle(uEl);
    const noShadows = [el, ...el.querySelectorAll('*')].every((n) => getComputedStyle(n).boxShadow === 'none');
    const visInk = window.__tierA.parseRgba(ucs.color)[3] > 0.5 || (parseFloat(ucs.borderTopWidth || '0') >= 1 && window.__tierA.parseRgba(ucs.borderTopColor)[3] > 0.5);
    const ok = matched && r.width > 0 && r.height > 0 && noShadows && visInk;
    stage.replaceChildren();
    return ok;
  })()`);
  await cdp.setMedia([{ name: 'forced-colors', value: 'none' }]);
  if (!forcedColorsVerified) failures.push(`${spec.tag}: forced-colors: active verification failed`);

  // 7. 50x mount/unmount leak audit (listeners, MO/RO/IO, timers, intervals, rAFs, drivables).
  const leaks = await cdp.eval<{ listeners: number; observers: number; timers: number; rafs: number; drivables: number }>(`(async () => {
    const t = window.__tierA.tracker, stage = document.getElementById('stage');
    stage.replaceChildren();
    // Warm up one cycle so one-time document singleton (e.g. a11y live region) is settled before baseline.
    const warm = (${spec.mountExpr}); if (!warm.isConnected) stage.appendChild(warm);
    stage.replaceChildren();
    await new Promise(r => requestAnimationFrame(r));
    const countDrv = () => window.__impDrivable.enumerateDrivables().length;
    const bL = t.listeners, bO = t.mo + t.ro + t.io, bT = t.timers.size + t.intervals.size, bR = t.rafs.size, bD = countDrv();
    for (let i = 0; i < ${cycles}; i++) {
      const el = (${spec.mountExpr});
      if (!el.isConnected) stage.appendChild(el);
      el.remove();
    }
    await new Promise(r => requestAnimationFrame(r));
    return {
      listeners: Math.max(0, t.listeners - bL),
      observers: Math.max(0, (t.mo + t.ro + t.io) - bO),
      timers: Math.max(0, (t.timers.size + t.intervals.size) - bT),
      rafs: Math.max(0, t.rafs.size - bR),
      drivables: Math.max(0, countDrv() - bD),
    };
  })()`);
  if (leaks.listeners || leaks.observers || leaks.timers || leaks.rafs || leaks.drivables) {
    failures.push(`${spec.tag}: leaked after ${cycles}x mount/unmount ${JSON.stringify(leaks)}`);
  }

  const norm = (v: number): number => (Number.isFinite(v) ? Number(v.toFixed(2)) : 0);
  return {
    tag: spec.tag,
    maxWidthShiftPx: Number(shift.maxW.toFixed(3)),
    maxHeightShiftPx: Number(shift.maxH.toFixed(3)),
    contrastCellsChecked,
    minNormalTextRatio: norm(minNormalTextRatio),
    minMoreTextRatio: norm(minMoreTextRatio),
    minNormalUiRatio: norm(minNormalUiRatio),
    minMoreUiRatio: norm(minMoreUiRatio),
    focusOutlinePx: focus.outlinePx,
    focusUnclipped: focus.unclipped && focus.matched,
    coarseWidthPx: Number(coarse.w.toFixed(1)),
    coarseHeightPx: Number(coarse.h.toFixed(1)),
    rtlVerified,
    reducedMotionInstant,
    forcedColorsVerified,
    leakCycles: cycles,
    leakedListeners: leaks.listeners,
    leakedObservers: leaks.observers,
    leakedTimers: leaks.timers,
    leakedRafs: leaks.rafs,
    leakedDrivables: leaks.drivables,
    failures,
  };
}
