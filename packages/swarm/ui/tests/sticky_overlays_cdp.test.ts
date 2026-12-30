/**
 * Headless Chrome CDP verification for sticky single-level section headers across
 * secondary Swarm scrollable drawers and popovers:
 *  - Chat Channels drawer (`.swarm-channel-list` + `.swarm-channel-group-label`)
 *  - Activity preview (`.swarm-activity-details` + `.swarm-activity-section-head`)
 *  - Provenance popover list & detail views (`.swarm-prov-pop-body` + `<section>` + `.swarm-prov-pop-head`)
 *
 * Verifies opaque theme surface backing, `0` top-padding bleed-through (`elementFromPoint`),
 * clean push-off between consecutive sections, hidden/empty section = `0` gap + `preserveDom`,
 * `:focus-visible` non-clipping, `forced-colors: active`, dark/light themes, and LTR/RTL
 * across `1440x900`, `443x862`, and `375x812`.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const SWARM_DIST_DIR = join(SWARM_UI_DIR, 'dist');
const REPO_ROOT = resolve(SWARM_UI_DIR, '../../..');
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
<html lang="en" data-theme="default" data-scheme="light" data-contrast="normal" data-motion="reduce" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Swarm Secondary Sticky Overlays CDP</title>
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${swCss}
  <style>
    html, body { margin: 0; padding: 0; block-size: 100%; background: var(--imp-surface-1); color: var(--imp-fg); font-family: var(--imp-font-sans); overflow: hidden; }
    #stage { position: relative; display: flex; flex-direction: column; gap: 12px; padding: 12px; inline-size: 100%; block-size: 100%; box-sizing: border-box; overflow: hidden; }
  </style>
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <div id="stage"></div>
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

describe('Swarm secondary scrollable drawers & popovers sticky section headers CDP', { skip: SKIP }, () => {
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

  const setVp = async (width: number, height: number, mobile: boolean, dir: 'ltr' | 'rtl', scheme: 'light' | 'dark' = 'light'): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await ev(`
      const h = document.documentElement;
      h.dir = ${JSON.stringify(dir)};
      h.dataset.scheme = ${JSON.stringify(scheme)};
      h.style.colorScheme = ${JSON.stringify(scheme)};
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOTS_DIR, `sticky_overlays_${name}.png`), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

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
        const dir = rel.endsWith('.css') ? SWARM_UI_DIR : SWARM_DIST_DIR;
        const cand = resolve(dir, rel);
        if (cand.startsWith(`${dir}/`) && existsSync(cand)) fp = cand;
      }
      if (fp && existsSync(fp)) {
        res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
        res.end(readFileSync(fp));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => srv!.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-sw-sticky-cdp-'));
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
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });

    await cdp.send('Page.navigate', { url: `${origin}/` });
    await ev(`
      const end = Date.now() + 8000;
      while (Date.now() < end && !document.getElementById('stage')) await new Promise((r) => setTimeout(r, 20));
    `);
  });

  after(async () => {
    cdp?.close();
    if (chr && chr.exitCode === null) {
      chr.kill('SIGTERM');
      await Promise.race([new Promise((r) => chr!.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
      if (chr.exitCode === null) chr.kill('SIGKILL');
    }
    if (srv) await new Promise<void>((r) => srv!.close(() => r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
  });

  it('1. pins .swarm-channel-group-label inside .swarm-channel-list with 0 bleed-through, forced-colors & focus safety (1440/443/375, LTR/RTL)', async () => {
    await ev(`
      await Promise.all([
        import('@imp/components/drawer.js'),
        import('@imp/components/row.js'),
        import('@imp/components/stack.js'),
        import('@imp/components/icon.js'),
        import('@imp/components/button.js'),
        import('@imp/components/badge.js'),
      ]);
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const drw = document.createElement('imp-drawer');
      drw.className = 'swarm-channel-drawer';
      drw.side = 'start';
      drw.title = 'Channels';
      drw.style.maxBlockSize = '260px';
      drw.style.blockSize = '260px';
      const list = document.createElement('nav');
      list.className = 'swarm-channel-list';
      const mkGrp = (heading, count, pfx) => {
        const g = document.createElement('imp-stack');
        g.className = 'swarm-channel-group';
        g.gap = '0h';
        if (heading) {
          const lbl = document.createElement('div');
          lbl.className = 'swarm-channel-group-label';
          lbl.textContent = heading;
          g.appendChild(lbl);
        }
        const items = document.createElement('imp-stack');
        items.className = 'swarm-channel-group';
        items.gap = '0h';
        for (let i = 0; i < count; i++) {
          const item = document.createElement('div');
          item.className = 'swarm-channel-item';
          const row = document.createElement('imp-row');
          row.className = 'swarm-channel-row';
          row.title = pfx + '-' + i;
          row.interactive = true;
          item.appendChild(row);
          items.appendChild(item);
        }
        g.appendChild(items);
        return g;
      };
      list.append(mkGrp(null, 4, 'main'), mkGrp('Plugins', 12, 'imp::plugin'));
      drw.appendChild(list);
      stage.appendChild(drw);
      drw.open = true;
      window.__chTest = { drw, list };
    `);

    for (const [w, h, mobile, dir, scheme] of [
      [1440, 900, false, 'ltr', 'light'],
      [443, 862, true, 'ltr', 'dark'],
      [375, 812, true, 'rtl', 'light'],
    ] as const) {
      await setVp(w, h, mobile, dir, scheme);
      const res = await ev<{
        pos: string;
        delta: number;
        hitSelf: boolean;
        topEdgeHitSelf: boolean;
        bgOpaque: boolean;
        focusInset: boolean;
        overflow: number;
      }>(`
        const { list } = window.__chTest;
        const lbl = list.querySelector('.swarm-channel-group-label');
        const grp = lbl.closest('.swarm-channel-group');
        list.scrollTop = grp.offsetTop + 100;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const lr = list.getBoundingClientRect();
        const hr = lbl.getBoundingClientRect();
        const midX = lr.left + lr.width / 2;
        const hit = document.elementFromPoint(midX, hr.top + hr.height / 2);
        const hitTop = document.elementFromPoint(midX, lr.top + 1);
        const cs = getComputedStyle(lbl);
        const row = grp.querySelector('imp-row');
        row.focus({ preventScroll: true });
        return {
          pos: cs.position,
          delta: Math.abs(hr.top - lr.top),
          hitSelf: Boolean(hit && lbl.contains(hit)),
          topEdgeHitSelf: Boolean(hitTop && lbl.contains(hitTop)),
          bgOpaque: Boolean(cs.backgroundColor && cs.backgroundColor !== 'transparent' && cs.backgroundColor !== 'rgba(0, 0, 0, 0)'),
          focusInset: parseFloat(getComputedStyle(row).outlineOffset || '0') <= 0,
          overflow: list.scrollWidth - list.clientWidth,
        };
      `);
      const tag = `channels ${w}x${h}/${dir}/${scheme}`;
      assert.equal(res.pos, 'sticky', `${tag}: position:sticky`);
      assert.ok(res.delta <= 1.5, `${tag}: flush at scrollport top (delta=${res.delta}px)`);
      assert.equal(res.hitSelf, true, `${tag}: label wins elementFromPoint`);
      assert.equal(res.topEdgeHitSelf, true, `${tag}: 0 bleed-through at top edge`);
      assert.equal(res.bgOpaque, true, `${tag}: opaque background`);
      assert.equal(res.focusInset, true, `${tag}: focused row outline inset`);
      assert.ok(res.overflow <= 0, `${tag}: 0px horizontal overflow`);
      if (w === 443) await shot('channels_443_dark');
    }

    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fc = await ev<{ bg: string; bw: number }>(`
      const lbl = window.__chTest.list.querySelector('.swarm-channel-group-label');
      const cs = getComputedStyle(lbl);
      return { bg: cs.backgroundColor, bw: parseFloat(cs.borderBottomWidth) || 0 };
    `);
    assert.ok(fc.bg && fc.bg !== 'rgba(0, 0, 0, 0)' && fc.bg !== 'transparent', `forced-colors opaque bg: ${fc.bg}`);
    assert.ok(fc.bw >= 1, `forced-colors divider visible: ${fc.bw}px`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    await ev(`window.__chTest.drw.open = false; document.getElementById('stage').replaceChildren();`);
  });

  it('2. pins .swarm-activity-section-head inside .swarm-activity-details with 0 top-padding bleed-through, push-off & forced-colors', async () => {
    await ev(`
      await Promise.all([
        import('@imp/components/markdown.js'),
        import('@imp/components/icon.js'),
      ]);
      const { createThreadActivityBar } = await import('@plugin/swarm/activity_preview.js');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const ac = new AbortController();
      const bar = createThreadActivityBar(document, { signal: ac.signal, now: () => 10_000 });
      stage.appendChild(bar.el);
      const longThought = Array.from({ length: 18 }, (_, i) => 'Thought paragraph ' + i + ' examining sticky scrollport edges and header layering.').join('\\n\\n');
      const steps = Array.from({ length: 14 }, (_, i) => ({
        key: 'st-' + i,
        name: 'run_check_' + i,
        state: i === 13 ? 'running' : 'done',
      }));
      bar.update('root-1', {
        activity: { phase: 'thinking', agents: ['worker'] },
        startedMs: 5000,
        metaText: 'Turn 1 · step 3',
        taskForm: 'Implementing sticky headers across secondary scrollable drawers and popovers with zero top-padding bleed-through and clean push-off.',
        thoughtText: longThought,
        thoughtTruncated: false,
        steps,
        previewKind: 'thought',
        previewText: 'Examining sticky scrollport edges',
        hasDetails: true,
      }, 10_000);
      bar.el.querySelector('[data-part="activity-toggle"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      window.__actTest = { ac, bar, det: bar.el.querySelector('.swarm-activity-details') };
    `);

    for (const [w, h, mobile, dir, scheme] of [
      [1440, 900, false, 'ltr', 'light'],
      [443, 862, true, 'ltr', 'dark'],
      [375, 812, true, 'rtl', 'light'],
    ] as const) {
      await setVp(w, h, mobile, dir, scheme);
      const res = await ev<{
        scrollable: boolean;
        thoughtDelta: number;
        thoughtHitSelf: boolean;
        thoughtTopEdgeHitSelf: boolean;
        thoughtBgOpaque: boolean;
        stepsPushed: boolean;
        stepsHitSelf: boolean;
        stepsTopEdgeHitSelf: boolean;
        overflow: number;
      }>(`
        const { det } = window.__actTest;
        const thoughtSec = det.querySelector('[data-part="activity-thought-section"]');
        const stepsSec = det.querySelector('[data-part="activity-steps-section"]');
        const thHead = thoughtSec.querySelector('.swarm-activity-section-head');
        const stHead = stepsSec.querySelector('.swarm-activity-section-head');
        const dr = det.getBoundingClientRect();
        const midX = dr.left + dr.width / 2;
        const scrollable = det.scrollHeight > det.clientHeight + 60;

        // Scroll deep into Thought so Thought header sticks flush with top inner border (0 top-padding bleed-through).
        det.scrollTop = Math.round(thoughtSec.offsetTop + 90);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const tr = thHead.getBoundingClientRect();
        const topInner = dr.top + det.clientTop;
        const hitTh = document.elementFromPoint(midX, tr.top + tr.height / 2);
        const hitThTop = document.elementFromPoint(midX, topInner + 1);
        const bgTh = getComputedStyle(thHead).backgroundColor;

        // Scroll into Tool calls so Tool calls header pushes Thought header off cleanly.
        det.scrollTop = Math.min(det.scrollHeight - det.clientHeight, Math.round(stepsSec.offsetTop + 80));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const trAfter = thHead.getBoundingClientRect();
        const sr = stHead.getBoundingClientRect();
        const hitSt = document.elementFromPoint(midX, sr.top + sr.height / 2);
        const hitStTop = document.elementFromPoint(midX, topInner + 1);

        return {
          scrollable,
          thoughtDelta: Math.abs(tr.top - topInner),
          thoughtHitSelf: Boolean(hitTh && thHead.contains(hitTh)),
          thoughtTopEdgeHitSelf: Boolean(hitThTop && thHead.contains(hitThTop)),
          thoughtBgOpaque: Boolean(bgTh && bgTh !== 'transparent' && bgTh !== 'rgba(0, 0, 0, 0)'),
          stepsPushed: trAfter.bottom <= sr.top + 1.5,
          stepsHitSelf: Boolean(hitSt && stHead.contains(hitSt)),
          stepsTopEdgeHitSelf: Boolean(hitStTop && stHead.contains(hitStTop)),
          overflow: det.scrollWidth - det.clientWidth,
        };
      `);
      const tag = `activity ${w}x${h}/${dir}/${scheme}`;
      assert.equal(res.scrollable, true, `${tag}: activity details scrollable`);
      assert.ok(res.thoughtDelta <= 1.5, `${tag}: Thought head flush at scroller top (delta=${res.thoughtDelta}px)`);
      assert.equal(res.thoughtHitSelf, true, `${tag}: Thought head wins elementFromPoint`);
      assert.equal(res.thoughtTopEdgeHitSelf, true, `${tag}: 0 top-padding bleed-through above Thought head`);
      assert.equal(res.thoughtBgOpaque, true, `${tag}: opaque background`);
      assert.equal(res.stepsPushed, true, `${tag}: Tool calls pushes Thought off cleanly`);
      assert.equal(res.stepsHitSelf, true, `${tag}: Tool calls head wins elementFromPoint`);
      assert.equal(res.stepsTopEdgeHitSelf, true, `${tag}: 0 top-padding bleed-through above Tool calls head`);
      assert.ok(res.overflow <= 0, `${tag}: 0px horizontal overflow`);
      if (w === 1440) await shot('activity_1440_light');
    }

    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fcBg = await ev<string>(`return getComputedStyle(window.__actTest.det.querySelector('[data-part="activity-steps-section"] .swarm-activity-section-head')).backgroundColor;`);
    assert.ok(fcBg && fcBg !== 'rgba(0, 0, 0, 0)' && fcBg !== 'transparent', `forced-colors opaque bg: ${fcBg}`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    await ev(`window.__actTest.ac.abort(); document.getElementById('stage').replaceChildren();`);
  });

  it('3. pins .swarm-prov-pop-head in list & detail views with <section> push-off, 0 bleed-through, hidden-section cleanup & preserveDom', async () => {
    await ev(`
      await Promise.all([
        import('@imp/components/popover.js'),
        import('@imp/components/badge.js'),
        import('@imp/components/icon.js'),
      ]);
      const prov = await import('@plugin/swarm/provenance.js');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const art = document.createElement('article');
      art.className = 'swarm-entry';
      art.dataset.messageId = 'msg-origin-1';
      art.style.marginTop = '8px';
      stage.appendChild(art);

      const mkWork = (id, kind, status, extra = {}) => ({
        id,
        version: 1,
        updated_at: 1000,
        deleted: false,
        tags: [kind, 'status:' + status],
        body: { title: id + ' title', status, ...extra },
      });
      const nodes = new Map();
      const put = (n) => nodes.set(n.id, n);
      put(mkWork('goal-1', 'goal', 'in_progress', {
        title: 'Sticky headers across all views',
        summary: Array.from({ length: 6 }, (_, i) => 'Summary sentence ' + i + ' explaining the provenance detail view sticky header push-off.').join(' '),
        steps: Array.from({ length: 10 }, (_, i) => (i < 4 ? '[x] ' : '[ ] ') + 'Verification step ' + i),
        thread_id: 'th-goal-1',
      }));
      for (let i = 1; i <= 8; i++) {
        put(mkWork('task-step-' + i, 'task', i <= 3 ? 'done' : 'in_progress', {
          title: 'Goal step ' + i + ' implementation and testing',
          goal_id: 'goal-1',
          thread_id: 'th-step-' + i,
        }));
      }
      for (let i = 1; i <= 5; i++) {
        put(mkWork('task-dep-' + i, 'task', 'blocked', {
          title: 'Blocking prerequisite task ' + i,
          thread_id: 'th-dep-' + i,
        }));
      }
      const edges = [
        { src: 'goal-1', kind: 'derived_from', dst: 'node:msg-origin-1', created_at: 1000, created_by: 'human', meta: null },
        ...Array.from({ length: 5 }, (_, i) => ({
          src: 'goal-1', kind: 'depends_on', dst: 'node:task-dep-' + (i + 1), created_at: 1000, created_by: 'human', meta: null,
        })),
      ];
      const proj = prov.projectDerivedWork({ workNodes: [...nodes.values()], edges });
      const origins = Array.from({ length: 6 }, (_, i) => ({
        messageId: 'msg-origin-' + (i + 1),
        threadId: 'msg-origin-' + (i + 1),
        channel: 'imp::flywheel',
        primary: i === 0,
        snippet: 'Origin message snippet ' + (i + 1) + ' requesting sticky section headers.',
        deleted: false,
      }));
      const ac = new AbortController();
      let showOrigins = true;
      const ctrl = prov.createProvenanceController({
        host: stage,
        signal: ac.signal,
        onNavigate: () => {},
        getWorkById: () => proj.workById,
        getWorkNode: (id) => nodes.get(id),
        getWorkEdges: (id) => edges.filter((e) => e.src === id || e.dst === 'node:' + id),
        getOriginsForWork: () => (showOrigins ? origins : []),
        now: () => 5000,
      });
      ctrl.sync(stage, proj.byMessage);
      art.querySelector('.swarm-prov-pill').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      window.__provTest = {
        ac,
        ctrl,
        stage,
        pop: stage.querySelector('.swarm-prov-popover'),
        body: stage.querySelector('.swarm-prov-pop-body'),
        setShowOrigins: (v) => { showOrigins = v; ctrl.resync(stage); },
      };
    `);

    for (const [w, h, mobile, dir, scheme] of [
      [1440, 900, false, 'ltr', 'light'],
      [443, 862, true, 'ltr', 'dark'],
      [375, 812, true, 'rtl', 'light'],
    ] as const) {
      await setVp(w, h, mobile, dir, scheme);
      const listProbe = await ev<{
        secCount: number;
        stepsDelta: number;
        stepsHitSelf: boolean;
        stepsTopEdgeHitSelf: boolean;
        stepsBgOpaque: boolean;
        originsPushed: boolean;
        originsHitSelf: boolean;
        focusInset: boolean;
        overflow: number;
      }>(`
        const { body } = window.__provTest;
        const secs = [...body.querySelectorAll(':scope > section')];
        const hSteps = secs[0].querySelector('.swarm-prov-pop-head');
        const hOrig = secs[1].querySelector('.swarm-prov-pop-head');
        const br = body.getBoundingClientRect();
        const midX = br.left + br.width / 2;

        // Scroll into Steps section.
        body.scrollTop = Math.round(secs[0].offsetTop + 120);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r1 = hSteps.getBoundingClientRect();
        const hit1 = document.elementFromPoint(midX, r1.top + r1.height / 2);
        const hit1Top = document.elementFromPoint(midX, br.top + 1);
        const bg1 = getComputedStyle(hSteps).backgroundColor;

        // Focus a row inside Steps and verify :focus-visible outline-offset is inset.
        const item = secs[0].querySelector('.swarm-prov-pop-item');
        item.focus({ preventScroll: true });
        const focusInset = parseFloat(getComputedStyle(item).outlineOffset || '0') <= 0;

        // Scroll into Origins section and verify clean push-off.
        body.scrollTop = Math.min(body.scrollHeight - body.clientHeight, Math.round(secs[1].offsetTop + 80));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r1After = hSteps.getBoundingClientRect();
        const r2 = hOrig.getBoundingClientRect();
        const hit2 = document.elementFromPoint(midX, r2.top + r2.height / 2);

        return {
          secCount: secs.length,
          stepsDelta: Math.abs(r1.top - br.top),
          stepsHitSelf: Boolean(hit1 && hSteps.contains(hit1)),
          stepsTopEdgeHitSelf: Boolean(hit1Top && hSteps.contains(hit1Top)),
          stepsBgOpaque: Boolean(bg1 && bg1 !== 'transparent' && bg1 !== 'rgba(0, 0, 0, 0)'),
          originsPushed: r1After.bottom <= r2.top + 1.5,
          originsHitSelf: Boolean(hit2 && hOrig.contains(hit2)),
          focusInset,
          overflow: body.scrollWidth - body.clientWidth,
        };
      `);
      const tag = `prov-list ${w}x${h}/${dir}/${scheme}`;
      assert.equal(listProbe.secCount, 2, `${tag}: 2 wrapped <section>s`);
      assert.ok(listProbe.stepsDelta <= 1.5, `${tag}: Steps head flush at top (delta=${listProbe.stepsDelta}px)`);
      assert.equal(listProbe.stepsHitSelf, true, `${tag}: Steps head wins elementFromPoint`);
      assert.equal(listProbe.stepsTopEdgeHitSelf, true, `${tag}: 0 top-padding bleed-through above Steps head`);
      assert.equal(listProbe.stepsBgOpaque, true, `${tag}: opaque background`);
      assert.equal(listProbe.originsPushed, true, `${tag}: Origins pushes Steps off cleanly`);
      assert.equal(listProbe.originsHitSelf, true, `${tag}: Origins head wins elementFromPoint`);
      assert.equal(listProbe.focusInset, true, `${tag}: item :focus-visible unclipped`);
      assert.ok(listProbe.overflow <= 0, `${tag}: 0px horizontal overflow`);
      if (w === 443) await shot('provenance_443_dark');
    }

    // Hide Origins -> zero empty <section> gap + Steps <section> preserved via preserveDom;
    // then drill into Detail view and verify sticky push-off between Blocked by -> Subtasks -> Progress -> Details.
    await setVp(1440, 900, false, 'ltr', 'light');
    const detailProbe = await ev<{
      afterHideCount: number;
      sameStepsSection: boolean;
      detailSecCount: number;
      blkHitSelf: boolean;
      blkTopEdgeHitSelf: boolean;
      subPushed: boolean;
      subHitSelf: boolean;
      hasWorkStepsPart: boolean;
      hasWorkSummaryPart: boolean;
    }>(`
      const { body, pop, setShowOrigins } = window.__provTest;
      const stepsRef = body.querySelector(':scope > section');
      setShowOrigins(false);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const afterHide = [...body.querySelectorAll(':scope > section')];
      const sameStepsSection = afterHide[0] === stepsRef;

      // Drill into goal-1 detail view.
      body.scrollTop = 0;
      body.querySelector('.swarm-prov-pop-item[data-work-id="goal-1"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const dSecs = [...body.querySelectorAll(':scope > section')];
      const hBlk = dSecs[0].querySelector('.swarm-prov-pop-head');
      const hSub = dSecs[1].querySelector('.swarm-prov-pop-head');
      const br = body.getBoundingClientRect();
      const midX = br.left + br.width / 2;

      body.scrollTop = Math.round(dSecs[0].offsetTop + 90);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rBlk = hBlk.getBoundingClientRect();
      const hitBlk = document.elementFromPoint(midX, rBlk.top + rBlk.height / 2);
      const hitBlkTop = document.elementFromPoint(midX, br.top + 1);

      body.scrollTop = Math.round(dSecs[1].offsetTop + 90);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rBlkAfter = hBlk.getBoundingClientRect();
      const rSub = hSub.getBoundingClientRect();
      const hitSub = document.elementFromPoint(midX, rSub.top + rSub.height / 2);

      return {
        afterHideCount: afterHide.length,
        sameStepsSection,
        detailSecCount: dSecs.length,
        blkHitSelf: Boolean(hitBlk && hBlk.contains(hitBlk)),
        blkTopEdgeHitSelf: Boolean(hitBlkTop && hBlk.contains(hitBlkTop)),
        subPushed: rBlkAfter.bottom <= rSub.top + 1.5,
        subHitSelf: Boolean(hitSub && hSub.contains(hitSub)),
        hasWorkStepsPart: Boolean(pop.querySelector('[data-part="work-steps"]')),
        hasWorkSummaryPart: Boolean(pop.querySelector('[data-part="work-summary"]')),
      };
    `);
    assert.equal(detailProbe.afterHideCount, 1, 'hidden Origins leaves zero empty <section>');
    assert.equal(detailProbe.sameStepsSection, true, 'preserveDom keeps Steps <section>');
    assert.equal(detailProbe.detailSecCount, 4, 'detail view wraps 4 sections');
    assert.equal(detailProbe.blkHitSelf, true, 'Blocked by head wins elementFromPoint');
    assert.equal(detailProbe.blkTopEdgeHitSelf, true, '0 top-padding bleed-through in detail view');
    assert.equal(detailProbe.subPushed, true, 'Subtasks pushes Blocked by off cleanly');
    assert.equal(detailProbe.subHitSelf, true, 'Subtasks head wins elementFromPoint');
    assert.equal(detailProbe.hasWorkStepsPart, true, 'data-part="work-steps" intact');
    assert.equal(detailProbe.hasWorkSummaryPart, true, 'data-part="work-summary" intact');

    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fcBg = await ev<string>(`return getComputedStyle(window.__provTest.body.querySelector('.swarm-prov-pop-head')).backgroundColor;`);
    assert.ok(fcBg && fcBg !== 'rgba(0, 0, 0, 0)' && fcBg !== 'transparent', `forced-colors opaque bg: ${fcBg}`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    await ev(`window.__provTest.ac.abort(); document.getElementById('stage').replaceChildren();`);

    assert.deepEqual(errors, [], `unexpected runtime errors: ${errors.join(' | ')}`);
  });
});
