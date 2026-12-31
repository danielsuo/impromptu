/**
 * Phase 2 Closeout (M4-E) unified live headless Chromium CDP Exit-Gate certification
 * (`specs/ui-roadmap.md` M3–M4 Gate, `clients/web/SPEC.md` §§1.2, 2.5, 6.1–6.4, 8.2, 8.4, 9, `specs/workbench.md` §6.1).
 *
 * Complements per-cohort CDP suites (`clients/web/tests/{m3*,m4*}_cdp.test.ts`) and real Rust `start_server`
 * HTTP integration tests (`clients/web/tests/health_probes_test.rs` for `/llms.txt`, `/custom-elements.json`,
 * auth/ETag/nosniff, and `/assets/<sha16>/ui/gallery/*` 404). Reuses `clients/web/tests/craft_tier_a.ts`
 * primitives with a live CDP `Runtime`/`Log` error-event tap and mounts the dev-only
 * `ui/gallery/index.html` across all auto-discovered paired v2 components (53/53: 48 V0 + 5 M4-S):
 *   1. All 53/53 fixtures (12 Flagship Exemplars + 36 V0 + 5 Cohort-S) mount in one Chromium session
 *      with 53 distinct `<imp-*>` constructors, 100% runtime `observedAttributes` parity vs CEM 2.1.0,
 *      0 duplicate-define collisions, 0 Shadow DOM, 0 CDP exception/console/log/resource/CSP errors,
 *      0 horizontal overflow, and all 9 live gallery controls (fixture/hash, theme, mode, contrast,
 *      motion incl. 0.25x slow-mo, dir, density, pointer, textScale).
 *   2. 12-cell Tier-A color & contrast sweep across 9 representative component families (button
 *      primary/secondary, input, textarea, select, tabs, callout, badge, code-block, kpi) + canvas
 *      fg/muted/focus-ring: 3 themes (`default`, `warm-paper`, `terminal`) x `light`/`dark` x
 *      `normal` (`prefers-contrast: no-preference`, WCAG AA >= 4.5 text / >= 3.0 UI) & `more`
 *      (`data-contrast="more"` + `prefers-contrast: more`, WCAG AAA >= 7.0 neutral text / >= 4.5 UI
 *      & accent `--imp-accent-fg` on `--imp-accent` >= 4.5 AA), plus ancestor-unclipped `>= 2px`
 *      `:focus-visible` ring across 6 controls and `tabular-nums` across badge/meter/kpi/table.
 *   3. Accessibility & input-modality matrix across representative families: `dir="rtl"` logical
 *      mirroring (tabs, split, button), `forced-colors: active`, `prefers-reduced-motion:
 *      reduce` + `data-motion="reduce"`, coarse pointer `>= 44px` hit targets (8 controls) + `>= 24px`
 *      `<imp-split>` separator hit target, and `200%` text scale (`--imp-text-scale: 2`) on 5 mounted
 *      components with 0 horizontal viewport overflow.
 *   4. Sequence-nonced warm-reload `CLS = 0.00` (`< 0.001`, verified `navigation.type === 'reload'` &
 *      active `layout-shift` `PerformanceObserver`) + `1440x900 -> 900x800 -> 390x844 -> 1440x900`
 *      0-reparent responsive reflow with preserved focus/selection and 0 floating-dock/statusbar
 *      overlap on `<imp-shell>` + `<imp-split orientation="horizontal">` + `<imp-pane>` + `<imp-feed>`
 *      + `<imp-omnibox>` + `<imp-statusbar>`, plus 0 leaked Chrome processes or `imp-m4e-*` tmpdirs.
 *
 * Honors `IMP_REQUIRE_CDP=1` (fail-closed), `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, execFileSync, spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
} from 'node:fs';
import {type IncomingMessage, type Server, createServer} from 'node:http';
import {stripTypeScriptTypes} from 'node:module';
import type {AddressInfo} from 'node:net';
import {extname, join, normalize, resolve, sep} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {gzipSync} from 'node:zlib';

import {
  type CdpClient,
  TIER_A_CONTRASTS,
  TIER_A_MODES,
  TIER_A_THEMES,
  UI_ROOT,
  connectCdp,
  findChromeBin,
  pressKey,
  resolveTmpParent,
} from './craft_tier_a.ts';

const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_BIN = findChromeBin();

const EXEMPLAR_TAGS: readonly string[] = [
  'imp-button',
  'imp-input',
  'imp-select',
  'imp-menu',
  'imp-popover',
  'imp-tooltip',
  'imp-dialog',
  'imp-sheet',
  'imp-tabs',
  'imp-toast',
  'imp-table',
  'imp-plot',
];

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json',
  '.txt': 'text/plain; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const MANIFEST = JSON.parse(
  readFileSync(join(UI_ROOT, 'dist', 'asset_manifest.json'), 'utf8'),
) as {
  asset_manifest_hash: string;
  assets: Record<string, {mime: string; bytes: number; sha256: string}>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;
const CEM_RAW = readFileSync(
  join(UI_ROOT, 'dist', 'custom-elements.json'),
  'utf8',
);
const LLMS_RAW = readFileSync(join(UI_ROOT, 'dist', 'llms.txt'), 'utf8');
const EXPECTED_STEMS = readdirSync(join(UI_ROOT, 'components'))
  .filter((n) => n.endsWith('.css'))
  .map((n) => n.slice(0, -4))
  .sort();

// Reuse verbatim frame bootstrap & Permissions-Policy from clients/web/src/frame.rs so <imp-frame>'s
// gallery fixture mounts a real opaque-sandboxed frame with 0 console or network errors.
const FRAME_RS = readFileSync(join(UI_ROOT, 'src', 'frame.rs'), 'utf8');
const BOOT_TEMPLATE =
  /fn render_bootstrap_js[\s\S]*?r#"([\s\S]*?)"#/.exec(FRAME_RS)?.[1] ?? '';
const PERMISSIONS_POLICY =
  /const PERMISSIONS_POLICY: &str = "([^"]+)";/.exec(FRAME_RS)?.[1] ?? '';
assert.ok(
  BOOT_TEMPLATE && PERMISSIONS_POLICY,
  'failed to extract frame bootstrap from clients/web/src/frame.rs',
);

interface PendingFrameCap {
  readonly origin: string;
  readonly title: string;
  readonly protocol: 'imp' | 'mcp-apps';
  readonly initNonce: string;
  readonly srcHtml: string;
  readonly srcModule?: string;
}

const escHtml = (s: string): string =>
  s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
const escScript = (s: string): string =>
  s.replace(/<!--/g, '<\\!--').replace(/<\/(?=script)/gi, '<\\/');

function renderFrameHtml(
  origin: string,
  cap: PendingFrameCap,
): {html: string; csp: string} {
  const nonce = randomBytes(16).toString('base64url');
  const allowed = `${origin}/assets/${MANIFEST_HASH}/ui/`;
  const styleExtra =
    cap.protocol === 'mcp-apps'
      ? `; style-src-elem 'nonce-${nonce}' ${allowed}; style-src-attr 'unsafe-inline'`
      : '';
  const csp =
    `default-src 'none'; script-src 'nonce-${nonce}' ${allowed}; style-src 'nonce-${nonce}' ${allowed}${styleExtra}; ` +
    `img-src data: ${allowed}; font-src data: ${allowed}; connect-src 'none'; worker-src 'none'; ` +
    `frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; sandbox allow-scripts; frame-ancestors ${origin}`;
  const boot = BOOT_TEMPLATE.replaceAll('{{', '{')
    .replaceAll('}}', '}')
    .replace('{safe_origin}', origin)
    .replace('{init_nonce}', cap.initNonce)
    .replace('{proto}', cap.protocol);
  const modScript = cap.srcModule
    ? `<script type="module" nonce="${nonce}">${escScript(cap.srcModule)}</script>`
    : '';
  const html =
    `<!doctype html><html><head><meta charset="utf-8"><title>${escHtml(cap.title)}</title>` +
    `<link rel="stylesheet" href="${allowed}theme.css" crossorigin="anonymous">` +
    `<script nonce="${nonce}">${escScript(boot)}</script></head>` +
    `<body>${cap.srcHtml}${modScript}</body></html>`;
  return {html, csp};
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    let len = 0;
    req.on('data', (c: Buffer) => {
      len += c.length;
      if (len > 256_000) {
        rej(new Error('request body too large'));
        req.destroy();
      } else {
        chunks.push(c);
      }
    });
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

function resolveUiFile(
  relFromUi: string,
): {path: string; isTs: boolean} | null {
  if (!relFromUi || relFromUi.includes('..')) return null;
  if (relFromUi.endsWith('.js')) {
    const slash = relFromUi.lastIndexOf('/');
    const distRel =
      slash >= 0
        ? `${relFromUi.slice(0, slash)}/dist/${relFromUi.slice(slash + 1)}`
        : `dist/${relFromUi}`;
    const distPath = resolve(UI_ROOT, distRel);
    if (distPath.startsWith(UI_ROOT + sep) && existsSync(distPath)) {
      return {path: distPath, isTs: false};
    }
    const tsPath = resolve(UI_ROOT, `${relFromUi.slice(0, -3)}.ts`);
    if (tsPath.startsWith(UI_ROOT + sep) && existsSync(tsPath)) {
      return {path: tsPath, isTs: true};
    }
  }
  const direct = resolve(UI_ROOT, relFromUi);
  if (direct.startsWith(UI_ROOT + sep) && existsSync(direct)) {
    return {path: direct, isTs: direct.endsWith('.ts')};
  }
  return null;
}

function transpileDevGalleryTs(tsPath: string): string {
  const stripped = stripTypeScriptTypes(readFileSync(tsPath, 'utf8'));
  return stripped.replace(
    /(\b(?:from|import)\s*['"]|\bimport\s*\(\s*['"])(\.[^'"]+?)(['"])/g,
    (_m, pre: string, spec: string, post: string) => {
      if (/\.(?:js|css|json)$/.test(spec)) return `${pre}${spec}${post}`;
      if (spec.endsWith('.ts')) return `${pre}${spec.slice(0, -3)}.js${post}`;
      return `${pre}${spec}.js${post}`;
    },
  );
}

function buildMinimalShellBootHtml(): string {
  const ap = `/assets/${MANIFEST_HASH}/ui`;
  return `<!doctype html>
<html lang="en" data-theme="default" data-contrast="normal" data-motion="full" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Impromptu UI — Minimal &lt;imp-shell&gt; First-Paint Network Gate</title>
  <link rel="stylesheet" href="${ap}/theme.css">
  <link rel="stylesheet" href="${ap}/boot.css">
  <link rel="stylesheet" href="${ap}/components/shell.css">
  <style>
    @layer widgets {
      html, body { margin: 0; padding: 0; block-size: 100%; inline-size: 100%; overflow: hidden; }
      #min-top { block-size: 40px; display: flex; align-items: center; }
      #min-rail { inline-size: 56px; block-size: 100%; display: flex; flex-direction: column; }
      #min-main { display: grid; grid-template-columns: 1fr 1fr; block-size: 100%; inline-size: 100%; }
      #min-bottom { block-size: 32px; display: flex; align-items: center; }
      #min-float { block-size: 44px; inline-size: 240px; display: flex; align-items: center; }
    }
  </style>
</head>
<body>
  <imp-shell id="min-shell">
    <header id="min-top" data-slot="topbar" aria-label="Top bar">
      <button id="top-btn" type="button">Top</button>
    </header>
    <nav id="min-rail" data-slot="rail" aria-label="Rail">
      <button id="rail-btn" type="button">Rail</button>
    </nav>
    <main id="min-main" data-slot="main" aria-label="Workspace">
      <section id="min-pane-a" data-pane-id="pane-a" role="region" aria-label="Stream">
        <button id="pane-a-btn" type="button">Stream action</button>
      </section>
      <section id="min-pane-b" data-pane-id="pane-b" role="region" aria-label="Detail">
        <button id="pane-b-btn" type="button">Detail action</button>
      </section>
    </main>
    <aside id="min-float" data-slot="float" anchor="bottom-center" aria-label="Dock">
      <button id="float-btn" type="button">Dock</button>
    </aside>
    <footer id="min-bottom" data-slot="bottombar" aria-label="Status">
      <button id="bottom-btn" type="button">Status</button>
    </footer>
  </imp-shell>
  <script type="module">
    import '${ap}/components/shell.js';
    await customElements.whenDefined('imp-shell');
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    window.__shellBootReady = true;
  </script>
</body>
</html>`;
}

function buildWarmBootHtml(bootSeq: number): string {
  const ap = `/assets/${MANIFEST_HASH}/ui`;
  const bootMods = [
    'shell',
    'split',
    'pane',
    'feed',
    'message',
    'omnibox',
    'statusbar',
  ];
  const cssLinks = [
    `${ap}/theme.css`,
    `${ap}/boot.css`,
    ...bootMods.map((m) => `${ap}/components/${m}.css`),
  ]
    .map((href) => `  <link rel="stylesheet" href="${href}">`)
    .join('\n');
  const preloads = bootMods
    .map((m) => `  <link rel="modulepreload" href="${ap}/components/${m}.js">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="default" data-contrast="normal" data-motion="full" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Impromptu UI — Phase 2 Warm Boot & Reflow Gate</title>
  <script>
    window.__bootSeq = ${bootSeq};
    window.__bootReady = false;
    window.__cls = 0;
    window.__clsEntries = [];
    window.__clsObserver = null;
    window.__clsError = null;
    window.__clsSupported =
      typeof PerformanceObserver === 'function' &&
      Array.isArray(PerformanceObserver.supportedEntryTypes) &&
      PerformanceObserver.supportedEntryTypes.includes('layout-shift');
    if (window.__clsSupported) {
      try {
        const po = new PerformanceObserver((list) => {
          for (const e of list.getEntries()) {
            if (!e.hadRecentInput) {
              window.__cls += e.value;
              window.__clsEntries.push(e.value);
            }
          }
        });
        po.observe({ type: 'layout-shift', buffered: true });
        window.__clsObserver = po;
      } catch (err) {
        window.__clsError = String(err);
      }
    }
  </script>
${cssLinks}
${preloads}
  <style>
    @layer widgets {
      html, body { margin: 0; padding: 0; block-size: 100%; inline-size: 100%; overflow: hidden; }
      #boot-shell { block-size: 100dvh; inline-size: 100%; }
      #boot-split { block-size: 100%; inline-size: 100%; }
      #boot-split:not(:defined) { display: grid; grid-template-columns: minmax(0, 0.65fr) minmax(0, 0.35fr); }
      #boot-feed { block-size: 100%; inline-size: 100%; }
      #boot-dock { inline-size: min(36rem, calc(100% - 2rem)); }
      #boot-dock:not(:defined) { position: absolute; inset-block-end: calc(var(--imp-control-sm) + var(--imp-space-2)); inset-inline: 0; margin-inline: auto; }
      #boot-status { min-block-size: var(--imp-control-sm); }
    }
  </style>
</head>
<body>
  <imp-shell id="boot-shell">
    <imp-split id="boot-split" data-slot="main" orientation="horizontal">
      <imp-pane id="pane-primary" label="Stream">
        <imp-feed id="boot-feed" pin="bottom"></imp-feed>
      </imp-pane>
      <imp-pane id="pane-detail" label="Detail">
        <label for="detail-note">Note</label>
        <input id="detail-note" type="text" value="Zero reparent across reflow">
      </imp-pane>
    </imp-split>
    <imp-pane id="boot-dock" data-slot="float" anchor="bottom-center" label="Command bar">
      <imp-omnibox id="boot-omni" placeholder="Message or type / for commands"></imp-omnibox>
    </imp-pane>
    <imp-statusbar id="boot-status" data-slot="bottombar"></imp-statusbar>
  </imp-shell>
  <script type="module">
    import '${ap}/components/shell.js';
    import '${ap}/components/split.js';
    import '${ap}/components/pane.js';
    import '${ap}/components/feed.js';
    import '${ap}/components/message.js';
    import '${ap}/components/omnibox.js';
    import '${ap}/components/statusbar.js';

    const split = document.getElementById('boot-split');
    split.sizes = [0.65, 0.35];
    split.minPx = [220, 180];

    const feed = document.getElementById('boot-feed');
    feed.itemKey = (it) => it.id;
    feed.renderItem = (it) => {
      const m = document.createElement('imp-message');
      m.setAttribute('author', it.author);
      m.textContent = it.text;
      return m;
    };
    feed.items = Array.from({ length: 12 }, (_, i) => ({
      id: 'msg-' + (i + 1),
      author: i % 2 === 0 ? 'Operator' : 'Assistant',
      text: 'Entry ' + (i + 1) + ' rendered in Light DOM with stable dimensions.',
    }));

    const status = document.getElementById('boot-status');
    status.items = [
      { id: 'ready', label: 'Ready', tone: 'ok', slot: 'start' },
      { id: 'count', label: '12 items', slot: 'end', priority: 2 },
    ];

    const dock = document.getElementById('boot-dock');
    dock.offset = [0, 8];

    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    window.__bootReady = true;
  </script>
</body>
</html>`;
}

// Inline sRGB/OKLCH/color-mix WCAG 2.2 contrast helper evaluated in Chrome via 1x1 2D canvas.
const COLOR_HELPER_JS = `(() => {
  if (window.__m4eColor) return true;
  const cv = document.createElement('canvas');
  cv.width = 1;
  cv.height = 1;
  const ctx = cv.getContext('2d', { willReadFrequently: true });
  const parse = (css) => {
    if (!css || css === 'transparent' || css === 'rgba(0, 0, 0, 0)') return [0, 0, 0, 0];
    const srgb = css.match(/^color\\(srgb\\s+([\\d.eE+-]+)\\s+([\\d.eE+-]+)\\s+([\\d.eE+-]+)(?:\\s*\\/\\s*([\\d.eE+-]+))?\\)$/);
    if (srgb) return [Math.min(1, Math.max(0, +srgb[1])), Math.min(1, Math.max(0, +srgb[2])), Math.min(1, Math.max(0, +srgb[3])), srgb[4] !== undefined ? +srgb[4] : 1];
    const rgb = css.match(/^rgba?\\(\\s*([\\d.]+)[,\\s]+([\\d.]+)[,\\s]+([\\d.]+)(?:[,\\/\\s]+([\\d.]+))?\\s*\\)$/);
    if (rgb) return [+rgb[1] / 255, +rgb[2] / 255, +rgb[3] / 255, rgb[4] !== undefined ? +rgb[4] : 1];
    ctx.clearRect(0, 0, 1, 1);
    ctx.fillStyle = 'rgba(0,0,0,0)';
    ctx.fillStyle = css;
    ctx.fillRect(0, 0, 1, 1);
    const d = ctx.getImageData(0, 0, 1, 1).data;
    return [d[0] / 255, d[1] / 255, d[2] / 255, d[3] / 255];
  };
  const blend = (fg, bg) => {
    const a = fg[3] + bg[3] * (1 - fg[3]);
    if (a <= 0) return [1, 1, 1, 1];
    return [
      (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
      (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
      (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
      a,
    ];
  };
  const bgOf = (el, skipSelf = false, schemeFallback = 'light') => {
    const stack = [];
    let cur = skipSelf ? el.parentElement : el;
    while (cur) {
      const c = parse(getComputedStyle(cur).backgroundColor);
      if (c[3] > 0) { stack.push(c); if (c[3] >= 0.999) break; }
      cur = cur.parentElement;
    }
    let out = schemeFallback === 'dark' ? [0, 0, 0, 1] : [1, 1, 1, 1];
    for (let i = stack.length - 1; i >= 0; i--) out = blend(stack[i], out);
    return out;
  };
  const lin = (c) => (c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4));
  const lum = (c) => 0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2]);
  const ratio = (fgCss, bgRgba) => {
    const fg = blend(parse(fgCss), bgRgba);
    const l1 = lum(fg), l2 = lum(bgRgba);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  };
  window.__m4eColor = { parse, blend, bgOf, ratio };
  return true;
})()`;

async function launchBrowser(
  chromePath: string,
  userDataDir: string,
): Promise<{proc: ChildProcess; wsUrl: string}> {
  const proc = spawn(
    chromePath,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-extensions',
      '--window-size=1440,900',
      '--remote-debugging-port=0',
      `--user-data-dir=${userDataDir}`,
      'about:blank',
    ],
    {stdio: ['ignore', 'ignore', 'pipe']},
  );
  try {
    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(
        () => rej(new Error('Chrome DevTools startup timeout')),
        15_000,
      );
      proc.stderr?.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) {
          clearTimeout(timer);
          res(m[1]);
        }
      });
      proc.once('exit', (code) => {
        clearTimeout(timer);
        rej(new Error(`Chrome exited prematurely (${String(code)}): ${buf}`));
      });
    });
    const httpBase = browserWs
      .replace(/^ws:/, 'http:')
      .replace(/\/devtools\/browser\/.*$/, '');
    const listResp = await fetch(`${httpBase}/json/list`);
    const targets = (await listResp.json()) as Array<{
      type: string;
      webSocketDebuggerUrl?: string;
    }>;
    const pageWs = targets.find(
      (t) => t.type === 'page' && t.webSocketDebuggerUrl,
    )?.webSocketDebuggerUrl;
    if (!pageWs) throw new Error('No page target exposed by headless Chrome');
    return {proc, wsUrl: pageWs};
  } catch (err) {
    try {
      proc.kill('SIGKILL');
    } catch {
      /* noop */
    }
    throw err;
  }
}

async function stopProcess(proc: ChildProcess | null): Promise<void> {
  if (!proc) return;
  if (proc.exitCode === null && proc.signalCode === null) {
    try {
      proc.kill('SIGTERM');
    } catch {
      /* noop */
    }
    await new Promise<void>((res) => {
      const killTimer = setTimeout(() => {
        try {
          proc.kill('SIGKILL');
        } catch {
          /* noop */
        }
      }, 1_500);
      const hardTimer = setTimeout(res, 3_000);
      proc.once('exit', () => {
        clearTimeout(killTimer);
        clearTimeout(hardTimer);
        res();
      });
    });
  }
}

describe(
  'M4-E Phase 2 Unified 53/53 Chromium CDP Exit-Gate Certification',
  {
    skip:
      !CHROME_BIN && !REQUIRE_CDP
        ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to enforce)'
        : false,
  },
  () => {
    let server: Server | null = null;
    let baseUrl = '';
    let userDataDir = '';
    let chromeProc: ChildProcess | null = null;
    let cdp: CdpClient | null = null;
    let errorTapWs: WebSocket | null = null;
    let bootRenderSeq = 0;
    const consoleErrors: string[] = [];
    const pageErrors: string[] = [];
    const logErrors: string[] = [];
    const frameCaps = new Map<string, PendingFrameCap>();
    let recordShellNet = false;
    const serverAssetGzBytes = new Map<string, number>();
    const cdpNetRequests: string[] = [];
    const cdpNetEncoded = new Map<string, number>();
    const cdpReqIdToUrl = new Map<string, string>();

    const assertZeroCdpErrors = (
      phase: string,
      allowExpectedFixtureLog?: RegExp,
    ): void => {
      assert.equal(
        errorTapWs?.readyState,
        WebSocket.OPEN,
        `[${phase}] live CDP Runtime/Log error tap unexpectedly closed`,
      );
      const pe = pageErrors.splice(0);
      const ce = consoleErrors.splice(0);
      const rawLe = logErrors.splice(0);
      const le = allowExpectedFixtureLog
        ? rawLe.filter((entry) => !allowExpectedFixtureLog.test(entry))
        : rawLe;
      assert.deepEqual(
        pe,
        [],
        `[${phase}] CDP Runtime.exceptionThrown:\n${pe.join('\n')}`,
      );
      assert.deepEqual(
        ce,
        [],
        `[${phase}] CDP Runtime.consoleAPICalled(error):\n${ce.join('\n')}`,
      );
      assert.deepEqual(
        le,
        [],
        `[${phase}] CDP Log.entryAdded(error):\n${le.join('\n')}`,
      );
    };

    const cleanupAll = async (): Promise<void> => {
      try {
        errorTapWs?.close();
      } catch {
        /* noop */
      }
      errorTapWs = null;
      try {
        cdp?.close();
      } catch {
        /* noop */
      }
      cdp = null;
      await stopProcess(chromeProc);
      if (server) {
        const s = server;
        server = null;
        await new Promise<void>((r) => s.close(() => r()));
      }
      if (userDataDir) {
        rmSync(userDataDir, {recursive: true, force: true});
      }
    };

    const waitUntil = async (
      expr: string,
      label: string,
      timeoutMs = 15_000,
    ): Promise<void> => {
      assert.ok(cdp);
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        if (await cdp.eval<boolean>(`Boolean(${expr})`)) return;
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error(
        `Timed out waiting for ${label}; pageErrors=${JSON.stringify(pageErrors)}; consoleErrors=${JSON.stringify(consoleErrors)}`,
      );
    };

    before(async () => {
      if (!CHROME_BIN) {
        assert.fail(
          'IMP_REQUIRE_CDP=1 is set but no Chrome/Chromium binary was found (set IMP_CHROME_BIN)',
        );
      }
      userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-m4e-cdp-'));

      server = createServer(async (req, res) => {
        try {
          const urlPath = decodeURIComponent(
            (req.url ?? '/').split('?')[0] ?? '/',
          );
          const setCommon = (
            ct: string,
            cc = 'no-cache',
          ): Record<string, string> => ({
            'content-type': ct,
            'cache-control': cc,
            'x-content-type-options': 'nosniff',
            'referrer-policy': 'same-origin',
          });

          if (urlPath === '/llms.txt') {
            res.writeHead(200, setCommon('text/plain; charset=utf-8'));
            res.end(LLMS_RAW);
            return;
          }
          if (urlPath === '/custom-elements.json') {
            res.writeHead(200, setCommon('application/json'));
            res.end(CEM_RAW);
            return;
          }
          if (urlPath === '/favicon.ico') {
            res.writeHead(204);
            res.end();
            return;
          }
          if (urlPath === '/__bench/shell_boot') {
            const raw = Buffer.from(buildMinimalShellBootHtml(), 'utf8');
            const acceptGz = String(
              req.headers['accept-encoding'] ?? '',
            ).includes('gzip');
            const body = acceptGz ? gzipSync(raw, {level: 9}) : raw;
            res.writeHead(200, {
              ...setCommon('text/html; charset=utf-8', 'no-store'),
              ...(acceptGz ? {'content-encoding': 'gzip'} : {}),
            });
            res.end(body);
            return;
          }
          if (urlPath === '/__bench/boot') {
            bootRenderSeq += 1;
            const raw = Buffer.from(buildWarmBootHtml(bootRenderSeq), 'utf8');
            const acceptGz = String(
              req.headers['accept-encoding'] ?? '',
            ).includes('gzip');
            const body = acceptGz ? gzipSync(raw, {level: 9}) : raw;
            res.writeHead(200, {
              ...setCommon('text/html; charset=utf-8', 'no-cache'),
              ...(acceptGz ? {'content-encoding': 'gzip'} : {}),
            });
            res.end(body);
            return;
          }
          if (urlPath === '/frame/cap' && req.method === 'POST') {
            const payload = JSON.parse(await readBody(req)) as {
              title?: string;
              protocol?: 'imp' | 'mcp-apps';
              initNonce?: string;
              srcHtml?: string;
              srcModule?: string;
            };
            const capId = randomBytes(16).toString('base64url');
            const initNonce =
              payload.initNonce ?? randomBytes(16).toString('base64url');
            frameCaps.set(capId, {
              origin: baseUrl,
              title: payload.title ?? 'Sandbox',
              protocol: payload.protocol === 'mcp-apps' ? 'mcp-apps' : 'imp',
              initNonce,
              srcHtml: payload.srcHtml ?? '',
              ...(payload.srcModule ? {srcModule: payload.srcModule} : {}),
            });
            res.writeHead(200, setCommon('application/json', 'no-store'));
            res.end(
              JSON.stringify({capId, frameUrl: `/frame/${capId}`, initNonce}),
            );
            return;
          }
          if (urlPath.startsWith('/frame/')) {
            const capId = urlPath.slice('/frame/'.length);
            const cap = frameCaps.get(capId);
            frameCaps.delete(capId);
            if (!cap) {
              res.writeHead(
                404,
                setCommon('text/plain; charset=utf-8', 'no-store'),
              );
              res.end('expired capability');
              return;
            }
            const {html, csp} = renderFrameHtml(cap.origin, cap);
            res.writeHead(200, {
              ...setCommon('text/html; charset=utf-8', 'no-store'),
              'content-security-policy': csp,
              'permissions-policy': PERMISSIONS_POLICY,
            });
            res.end(html);
            return;
          }

          // Production immutable /assets/<sha16>/ui/* — strictly excludes ui/gallery/*.
          const assetPrefix = `/assets/${MANIFEST_HASH}/`;
          if (urlPath.startsWith(assetPrefix)) {
            const logical = urlPath.slice(assetPrefix.length);
            const meta = MANIFEST.assets[logical];
            if (!meta || logical.startsWith('ui/gallery/')) {
              res.writeHead(
                404,
                setCommon('text/plain; charset=utf-8', 'no-store'),
              );
              res.end('not found');
              return;
            }
            const mapped =
              logical === 'ui/theme.css'
                ? 'dist/theme.css'
                : logical === 'ui/boot.css'
                  ? 'dist/boot.css'
                  : logical === 'ui/boot.js'
                    ? 'dist/boot.js'
                    : logical.slice(3);
            const resolved = resolveUiFile(mapped);
            if (!resolved || resolved.isTs) {
              res.writeHead(
                404,
                setCommon('text/plain; charset=utf-8', 'no-store'),
              );
              res.end('not found');
              return;
            }
            const raw = readFileSync(resolved.path);
            const acceptGz = String(
              req.headers['accept-encoding'] ?? '',
            ).includes('gzip');
            const body = acceptGz ? gzipSync(raw, {level: 9}) : raw;
            if (recordShellNet) {
              serverAssetGzBytes.set(
                logical,
                acceptGz ? body.byteLength : gzipSync(raw, {level: 9}).byteLength,
              );
            }
            res.writeHead(200, {
              ...setCommon(meta.mime, 'public, max-age=31536000, immutable'),
              'access-control-allow-origin': '*',
              ...(acceptGz ? {'content-encoding': 'gzip'} : {}),
            });
            res.end(body);
            return;
          }

          // Dev-only /ui/* (including /ui/gallery/index.html, index.ts, harness.ts & 48 fixtures).
          if (urlPath.startsWith('/ui/')) {
            const rel = normalize(urlPath.slice('/ui/'.length)).replace(
              /^\/+/,
              '',
            );
            const resolved = resolveUiFile(rel);
            if (!resolved) {
              res.writeHead(
                404,
                setCommon('text/plain; charset=utf-8', 'no-store'),
              );
              res.end('not found');
              return;
            }
            const raw = resolved.isTs
              ? Buffer.from(transpileDevGalleryTs(resolved.path), 'utf8')
              : readFileSync(resolved.path);
            const ct = resolved.isTs
              ? 'text/javascript; charset=utf-8'
              : (MIME[extname(resolved.path)] ?? 'application/octet-stream');
            const acceptGz = String(
              req.headers['accept-encoding'] ?? '',
            ).includes('gzip');
            const body = acceptGz ? gzipSync(raw, {level: 6}) : raw;
            res.writeHead(200, {
              ...setCommon(ct, 'public, max-age=60'),
              ...(acceptGz ? {'content-encoding': 'gzip'} : {}),
            });
            res.end(body);
            return;
          }

          res.writeHead(
            404,
            setCommon('text/plain; charset=utf-8', 'no-store'),
          );
          res.end('not found');
        } catch (err) {
          res.writeHead(500, {'content-type': 'text/plain; charset=utf-8'});
          res.end(err instanceof Error ? err.message : String(err));
        }
      });

      try {
        await new Promise<void>((r) =>
          server!.listen(0, '127.0.0.1', () => r()),
        );
        baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
        const launched = await launchBrowser(CHROME_BIN, userDataDir);
        chromeProc = launched.proc;
        // Live CDP Runtime + Log error-event session (kept open for the entire suite so uncaught
        // exceptions, console.error, HTTP 404/network failures, and CSP violations fail closed).
        const tap = new WebSocket(launched.wsUrl);
        errorTapWs = tap;
        await new Promise<void>((res, rej) => {
          tap.addEventListener('open', () => res(), {once: true});
          tap.addEventListener(
            'error',
            () => rej(new Error('CDP error-tap WebSocket open failed')),
            {once: true},
          );
        });
        const tapPending = new Map<number, () => void>();
        let tapNextId = 1;
        const tapSend = (method: string): Promise<void> =>
          new Promise<void>((resolveSend) => {
            const id = tapNextId++;
            tapPending.set(id, resolveSend);
            tap.send(JSON.stringify({id, method}));
          });
        tap.addEventListener('message', (ev) => {
          const msg = JSON.parse(String(ev.data)) as {
            id?: number;
            method?: string;
            params?: {
              type?: string;
              args?: Array<{value?: unknown; description?: string}>;
              exceptionDetails?: {
                text?: string;
                exception?: {description?: string};
              };
              entry?: {
                level?: string;
                source?: string;
                text?: string;
                url?: string;
              };
            };
          };
          if (msg.id !== undefined) {
            tapPending.get(msg.id)?.();
            tapPending.delete(msg.id);
            return;
          }
          if (msg.method === 'Runtime.exceptionThrown') {
            const d = msg.params?.exceptionDetails;
            pageErrors.push(
              d?.exception?.description ?? d?.text ?? 'uncaught exception',
            );
          } else if (
            msg.method === 'Runtime.consoleAPICalled' &&
            msg.params?.type === 'error'
          ) {
            const text = (msg.params.args ?? [])
              .map((a) => String(a.description ?? a.value ?? ''))
              .join(' ');
            consoleErrors.push(text);
          } else if (
            msg.method === 'Log.entryAdded' &&
            msg.params?.entry?.level === 'error'
          ) {
            const e = msg.params.entry;
            logErrors.push(
              `[${e.source ?? 'log'}] ${e.text ?? 'log error'} (${e.url ?? ''})`,
            );
          }
        });
        await tapSend('Runtime.enable');
        await tapSend('Log.enable');

        cdp = await connectCdp(launched.wsUrl);
        await cdp.send('Page.enable');
        await cdp.send('Runtime.enable');
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 1440,
          height: 900,
          deviceScaleFactor: 1,
          mobile: false,
        });
        await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
          source: `(() => {
            window.__m4eErrors = { page: [], console: [], duplicateDefines: [], resource: [], csp: [] };
            window.addEventListener('error', (e) => {
              const tag = window.__m4eCurTag ? '[' + window.__m4eCurTag + '] ' : '';
              if (e instanceof ErrorEvent) {
                window.__m4eErrors.page.push(tag + String(e.error?.stack ?? e.message ?? e));
              } else {
                const t = e.target;
                const src = t && (t.src || t.href || t.tagName) ? String(t.src || t.href || t.tagName) : 'resource';
                window.__m4eErrors.resource.push(tag + 'resource load error: ' + src);
              }
            }, true);
            window.addEventListener('unhandledrejection', (e) => {
              window.__m4eErrors.page.push('unhandledrejection: ' + String(e.reason?.stack ?? e.reason));
            });
            window.addEventListener('securitypolicyviolation', (e) => {
              window.__m4eErrors.csp.push(e.violatedDirective + ': ' + e.blockedURI);
            });
            const origErr = console.error;
            console.error = function(...args) {
              window.__m4eErrors.console.push(args.map((a) => String(a)).join(' '));
              return origErr.apply(this, args);
            };
            const origDefine = customElements.define.bind(customElements);
            customElements.define = function(name, ctor, opts) {
              if (customElements.get(name)) {
                window.__m4eErrors.duplicateDefines.push(name);
              }
              return origDefine(name, ctor, opts);
            };
          })();`,
        });
      } catch (err) {
        await cleanupAll();
        throw err;
      }
    });

    after(async () => {
      const pid = chromeProc?.pid;
      const dir = userDataDir;
      await cleanupAll();
      // Verify 0 leaked tmpdir and 0 surviving Chrome process.
      if (dir) assert.equal(existsSync(dir), false, `leaked tmpdir: ${dir}`);
      if (pid !== undefined) {
        let alive = false;
        try {
          process.kill(pid, 0);
          alive = true;
        } catch {
          alive = false;
        }
        assert.equal(alive, false, `leaked headless Chrome PID ${pid}`);
      }
    });

    it('mounts all 53/53 shipped fixtures via dev ui/gallery/index.html with runtime CEM parity, 0 collisions, 0 Shadow DOM, 0 errors & live controls', async () => {
      assert.ok(cdp);
      await cdp.send('Page.navigate', {
        url: `${baseUrl}/ui/gallery/index.html`,
      });
      await waitUntil(
        'window.__impGallery',
        'window.__impGallery ready',
        25_000,
      );

      const report = await cdp.eval<{
        defaultOverview: boolean;
        overviewHeading: string;
        overviewCategories: string[];
        overviewCardCount: number;
        overviewMissingTags: string[];
        overviewPoppedOverlays: number;
        overviewContainedTriggers: boolean;
        overviewOverflow1440: boolean;
        toolbarRawSelects: number;
        toolbarImpSelects: number;
        drilldownOk: boolean;
        entryCount: number;
        fixtureCount: number;
        sweptCount: number;
        tags: string[];
        exemplarTags: string[];
        nonUpgraded: string[];
        shadowRoots: string[];
        overflowing: string[];
        emptyRendered: string[];
        stylesheetCount: number;
        controlsOk: boolean;
        keyboardSelectOk: boolean;
        themedPopupOk: boolean;
        slowMotionScale: string;
        urlSynced: boolean;
        orphanModals: number;
        runtimeObserved: Record<string, string[]>;
        errors: {
          page: string[];
          console: string[];
          duplicateDefines: string[];
          resource: string[];
          csp: string[];
        };
      }>(`(async () => {
        const g = window.__impGallery;
        // Wait for all discovered paired component stylesheets to finish loading.
        const links = [...document.head.querySelectorAll('link[data-imp-gallery-css]')];
        await Promise.all(links.map((l) => l.sheet ? Promise.resolve() : new Promise((res, rej) => {
          l.addEventListener('load', res, { once: true });
          l.addEventListener('error', () => rej(new Error('css failed: ' + l.href)), { once: true });
        })));
        await new Promise((r) => requestAnimationFrame(r));

        // Verify default "All components (53)" grouped overview, 0 raw <select> in toolbar,
        // 0 auto-popped modal/drawer/sheet/toast overlays, 53/53 upgraded components, & 0 overflow.
        const defaultOverview = g.harness.isOverview() && g.harness.getFixture() === null;
        const overviewHeading = document.querySelector('.imp-gallery-title')?.textContent?.trim() ?? '';
        const overviewCategories = [...document.querySelectorAll('.imp-gallery-category-title')]
          .map((h) => h.textContent?.trim() ?? '');
        const overviewCardCount = document.querySelectorAll('[data-gallery-card]').length;
        const overviewMissingTags = g.entries
          .map((e) => e.tag)
          .filter((tag) => {
            const ctor = customElements.get(tag);
            const el = g.harness.overview.querySelector(tag);
            return !(typeof ctor === 'function' && el instanceof ctor);
          });
        const overviewPoppedOverlays = document.querySelectorAll(
          'dialog[open], [data-imp-toast-region], :popover-open',
        ).length;
        const overviewContainedTriggers = [
          'imp-dialog', 'imp-drawer', 'imp-sheet', 'imp-toast',
          'imp-popover', 'imp-menu', 'imp-tooltip', 'imp-confirm-gate',
        ].every((tag) => {
          const btn = document.querySelector('[data-gallery-card="' + tag + '"] .imp-gallery-card-body button');
          return Boolean(btn && btn.getBoundingClientRect().width > 0);
        });
        const overviewOverflow1440 =
          document.documentElement.scrollWidth > document.documentElement.clientWidth + 1;
        const toolbarRawSelects = document.querySelectorAll('.imp-gallery-bar select').length;
        const impSelectCtor = customElements.get('imp-select');
        const toolbarImpSelects = typeof impSelectCtor === 'function'
          ? [...document.querySelectorAll('.imp-gallery-bar imp-select[data-gallery-toggle]')]
              .filter((el) => el instanceof impSelectCtor).length
          : 0;

        // Verify opening a toolbar <imp-select> in All (53) (while <imp-shell> specimen is mounted)
        // settles cleanly inside the viewport with border-box sizing (reset.css) and stroked icons (base.css).
        const fxPicker = document.querySelector('imp-select[data-gallery-toggle="fixture"]');
        fxPicker?.show();
        await new Promise((r) => requestAnimationFrame(r));
        if (fxPicker?.popupElement?.getAnimations) {
          await Promise.all(
            fxPicker.popupElement.getAnimations().map((a) => a.finished.catch(() => {})),
          );
        }
        await new Promise((r) => requestAnimationFrame(r));
        const fxBtnRect = fxPicker?.triggerElement?.getBoundingClientRect();
        const fxPopRect = fxPicker?.popupElement?.getBoundingClientRect();
        const fxPopStyle = fxPicker?.popupElement ? getComputedStyle(fxPicker.popupElement) : null;
        const fxChev = fxPicker?.triggerElement?.querySelector('svg[data-imp-icon]');
        const fxChevStyle = fxChev ? getComputedStyle(fxChev) : null;
        const allToolbarChevronsStroked = [
          ...document.querySelectorAll('.imp-gallery-bar imp-select svg[data-imp-icon]'),
        ].every((svg) => {
          const cs = getComputedStyle(svg);
          return cs.fill === 'none' && cs.stroke !== 'none';
        });
        const fxClippedOpts = [...(fxPicker?.popupElement?.querySelectorAll('[role="option"] > span:nth-child(2)') ?? [])]
          .filter((sp) => sp.scrollWidth > sp.clientWidth + 1).length;
        const ctlEls = [...document.querySelectorAll('.imp-gallery-ctl')];
        const barRowCount = new Set(
          ctlEls.map((c) => Math.round(c.getBoundingClientRect().top)),
        ).size;
        const toolbarNoOverlap = ctlEls.every((c, idx) => {
          const trig = c.querySelector('.imp-select-trigger');
          const cr = c.getBoundingClientRect();
          const tr = trig?.getBoundingClientRect();
          const next = ctlEls[idx + 1]?.getBoundingClientRect();
          return (
            (!tr || tr.right <= cr.right + 0.5) &&
            (!next || cr.right + 3.5 <= next.left)
          );
        });
        const overviewPopupAnchored = Boolean(
          barRowCount === 1 &&
          toolbarNoOverlap &&
          fxClippedOpts === 0 &&
          fxPopStyle?.boxSizing === 'border-box' &&
          fxChevStyle?.fill === 'none' &&
          fxChevStyle?.stroke !== 'none' &&
          allToolbarChevronsStroked &&
          fxBtnRect &&
          fxPopRect &&
          fxPopRect.height >= 120 &&
          Math.abs(fxPopRect.top - fxBtnRect.bottom) <= 12 &&
          fxPopRect.bottom <= window.innerHeight,
        );
        fxPicker?.hide();

        // Verify click-to-inspect drill-down to full state matrix + "All (53)" return.
        document.querySelector('[data-gallery-inspect="imp-button"]')?.click();
        await new Promise((r) => requestAnimationFrame(r));
        const drilled =
          !g.harness.isOverview() &&
          g.harness.getFixture()?.tag === 'imp-button' &&
          new URL(location.href).searchParams.get('c') === 'imp-button' &&
          g.harness.grid.querySelectorAll('[data-gallery-state]').length === 9;
        document.querySelector('[data-gallery-back]')?.click();
        await new Promise((r) => requestAnimationFrame(r));
        const returned =
          g.harness.isOverview() &&
          new URL(location.href).searchParams.get('c') === null &&
          document.querySelectorAll('[data-gallery-card]').length === g.fixtures.length;
        const drilldownOk = overviewPopupAnchored && drilled && returned;

        const shadowRoots = [];
        const overflowing = [];
        const emptyRendered = [];
        const swept = await g.sweepAll(async (fx, _entry, handle, stage) => {
          window.__m4eCurTag = fx.tag;
          await new Promise((r) => requestAnimationFrame(r));
          // Verify zero Shadow DOM anywhere under the rendered stage or document.
          for (const node of stage.querySelectorAll('*')) {
            if (node.shadowRoot) shadowRoots.push(fx.tag + ':' + node.tagName.toLowerCase());
          }
          // Every fixture renders into the stage (or document Top-Layer toast region for imp-toast).
          const hasDom =
            stage.childElementCount > 0 ||
            Boolean(handle && handle.element && handle.element.isConnected) ||
            Boolean(document.querySelector(fx.tag)?.isConnected);
          if (!hasDom) emptyRendered.push(fx.tag);
          // Viewport must never overflow horizontally.
          const docEl = document.documentElement;
          if (docEl.scrollWidth > docEl.clientWidth + 1) {
            overflowing.push(fx.tag + ':' + docEl.scrollWidth + '>' + docEl.clientWidth);
          }
        });

        // Verify keyboard navigation (ArrowDown / Enter / Escape) & themed popup on toolbar <imp-select>.
        g.select('imp-button');
        const themeSel = document.querySelector('imp-select[data-gallery-toggle="theme"]');
        const themeBtn = themeSel?.triggerElement;
        themeBtn?.focus();
        themeBtn?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
        const openedViaKey = Boolean(themeSel?.open && themeSel.popupElement?.matches(':popover-open'));
        const activeOpt = document.activeElement;
        activeOpt?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
        document.activeElement?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await new Promise((r) => requestAnimationFrame(r));
        const committedViaKey =
          !themeSel?.open &&
          document.documentElement.getAttribute('data-theme') === 'warm-paper' &&
          document.activeElement === themeBtn;
        themeBtn?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
        const reopened = Boolean(themeSel?.open);
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        const closedViaEsc = reopened && !themeSel?.open && document.activeElement === themeBtn;
        const keyboardSelectOk = openedViaKey && committedViaKey && closedViaEsc;

        // Verify themed popup surface follows all 3 themes x light/dark cleanly.
        let themedPopupOk = true;
        const seenPopupBgs = new Set();
        for (const th of ['default', 'warm-paper', 'terminal']) {
          for (const md of ['light', 'dark']) {
            g.harness.setEnv({ theme: th, mode: md });
            themeSel.show();
            await new Promise((r) => requestAnimationFrame(r));
            const popBg = getComputedStyle(themeSel.popupElement).backgroundColor;
            seenPopupBgs.add(popBg);
            if (!themeSel.popupElement.matches(':popover-open') || popBg === 'rgba(0, 0, 0, 0)') {
              themedPopupOk = false;
            }
            themeSel.hide();
          }
        }
        themedPopupOk = themedPopupOk && seenPopupBgs.size >= 4;
        g.harness.setEnv({ theme: 'default', mode: 'light' });

        // Verify live interactive controls (theme, mode, contrast, 0.25x slow-mo, dir, density, pointer, textScale, ?c= URL).
        const setCtl = (key, val) => {
          const sel = document.querySelector('imp-select[data-gallery-toggle="' + key + '"]');
          if (!sel || typeof sel.selectValue !== 'function') return false;
          return sel.selectValue(val);
        };
        const html = document.documentElement;
        const ok1 = setCtl('theme', 'warm-paper') && html.getAttribute('data-theme') === 'warm-paper';
        const ok2 = setCtl('mode', 'dark') && html.style.colorScheme === 'dark';
        const ok3 = setCtl('contrast', 'more') && html.getAttribute('data-contrast') === 'more';
        const ok4 = setCtl('motion', 'slow');
        const slowMotionScale = html.style.getPropertyValue('--imp-motion-scale').trim();
        const ok5 = setCtl('dir', 'rtl') && html.getAttribute('dir') === 'rtl';
        const ok6 = setCtl('density', 'compact') && html.getAttribute('data-density') === 'compact';
        const ok7 = setCtl('pointer', 'coarse') && html.getAttribute('data-pointer') === 'coarse';
        const ok8 = setCtl('textScale', '2') && html.style.getPropertyValue('--imp-text-scale').trim() === '2';
        const ok9 =
          setCtl('fixture', 'imp-tabs') &&
          new URL(location.href).searchParams.get('c') === 'imp-tabs' &&
          g.harness.getFixture()?.tag === 'imp-tabs' &&
          setCtl('fixture', 'all') &&
          g.harness.isOverview() &&
          new URL(location.href).searchParams.get('c') === null;

        // Reset env cleanly for subsequent tests.
        g.harness.setEnv({
          theme: 'default', mode: 'light', contrast: 'normal', motion: 'full',
          dir: 'ltr', density: 'default', pointer: 'fine', textScale: 1,
        });
        g.select('imp-button');
        const orphanModals = document.querySelectorAll('dialog[open], [data-imp-toast-region], imp-toast').length;

        return {
          defaultOverview,
          overviewHeading,
          overviewCategories,
          overviewCardCount,
          overviewMissingTags,
          overviewPoppedOverlays,
          overviewContainedTriggers,
          overviewOverflow1440,
          toolbarRawSelects,
          toolbarImpSelects,
          drilldownOk,
          entryCount: g.entries.length,
          fixtureCount: g.fixtures.length,
          sweptCount: swept.length,
          tags: swept.map((s) => s.tag),
          exemplarTags: swept.filter((s) => typeof s.exemplar === 'number').map((s) => s.tag),
          nonUpgraded: swept.filter((s) => !s.upgraded).map((s) => s.tag),
          shadowRoots,
          overflowing,
          emptyRendered,
          stylesheetCount: links.length,
          controlsOk: ok1 && ok2 && ok3 && ok4 && ok5 && ok6 && ok7 && ok8,
          keyboardSelectOk,
          themedPopupOk,
          slowMotionScale,
          urlSynced: ok9,
          orphanModals,
          runtimeObserved: Object.fromEntries(
            g.entries.map((e) => {
              const ctor = customElements.get(e.tag);
              const obs = Array.isArray(ctor?.observedAttributes)
                ? [...new Set(ctor.observedAttributes.map(String))].sort()
                : [];
              return [e.tag, obs];
            }),
          ),
          errors: window.__m4eErrors,
        };
      })()`);

      const expectedTags = EXPECTED_STEMS.map(
        (s) => `imp-${s.replace(/_/g, '-')}`,
      );
      assert.ok(
        expectedTags.length >= 53,
        `expected >= 53 v2 components (48 V0 + 5 M4-S), got ${expectedTags.length}`,
      );

      // Verify 100% runtime customElements.get(tag).observedAttributes parity against CEM 2.1.0.
      const cemParsed = JSON.parse(CEM_RAW) as {
        modules: Array<{
          declarations: Array<{
            tagName?: string;
            attributes?: Array<{name: string}>;
          }>;
        }>;
      };
      const attrMismatches: string[] = [];
      for (const mod of cemParsed.modules) {
        const decl = mod.declarations[0];
        const tag = decl?.tagName;
        if (!tag) continue;
        const cemAttrs = [
          ...new Set((decl.attributes ?? []).map((a) => a.name)),
        ].sort();
        const rtAttrs = report.runtimeObserved[tag] ?? [];
        const missingFromCem = rtAttrs.filter((a) => !cemAttrs.includes(a));
        const extraInCem = cemAttrs.filter((a) => !rtAttrs.includes(a));
        if (missingFromCem.length > 0 || extraInCem.length > 0) {
          attrMismatches.push(
            `${tag}: missingInCem=[${missingFromCem.join(',')}] extraInCem=[${extraInCem.join(',')}]`,
          );
        }
      }
      assert.deepEqual(
        attrMismatches,
        [],
        `runtime observedAttributes vs CEM 2.1.0 mismatch:\n${attrMismatches.join('\n')}`,
      );
      assert.equal(report.entryCount, expectedTags.length);
      assert.equal(report.fixtureCount, expectedTags.length);
      assert.equal(report.sweptCount, expectedTags.length);
      assert.equal(report.stylesheetCount, expectedTags.length);
      assert.deepEqual([...report.tags].sort(), [...expectedTags].sort());
      for (const ex of EXEMPLAR_TAGS) {
        assert.ok(report.tags.includes(ex), `missing Flagship Exemplar ${ex}`);
      }
      assert.deepEqual(
        report.nonUpgraded,
        [],
        `un-upgraded custom elements: ${report.nonUpgraded.join(', ')}`,
      );
      assert.deepEqual(
        report.shadowRoots,
        [],
        `Light-DOM invariant violated: ${report.shadowRoots.join(', ')}`,
      );
      assert.deepEqual(
        report.emptyRendered,
        [],
        `empty fixture renders: ${report.emptyRendered.join(', ')}`,
      );
      assert.deepEqual(
        report.overflowing,
        [],
        `horizontal overflow: ${report.overflowing.join(', ')}`,
      );
      assert.equal(
        report.defaultOverview,
        true,
        'gallery must open on the grouped All components overview by default',
      );
      assert.equal(
        report.overviewHeading,
        `All components (${expectedTags.length})`,
      );
      assert.deepEqual(report.overviewCategories, [
        'Forms & Inputs',
        'Overlays & Menus',
        'Navigation & Data',
        'Charts & Status',
        'Layout & Chrome',
        'Chat & Content',
        'Safety & Sandboxing',
      ]);
      assert.equal(report.overviewCardCount, expectedTags.length);
      assert.deepEqual(
        report.overviewMissingTags,
        [],
        `overview missing upgraded components: ${report.overviewMissingTags.join(', ')}`,
      );
      assert.equal(
        report.overviewPoppedOverlays,
        0,
        'overview must not auto-open modals/drawers/sheets/popovers/toasts on load',
      );
      assert.equal(
        report.overviewContainedTriggers,
        true,
        'all overlay fixtures must expose contained visible trigger buttons in overview',
      );
      assert.equal(
        report.overviewOverflow1440,
        false,
        'overview overflowed horizontally at 1440x900',
      );
      assert.equal(
        report.toolbarRawSelects,
        0,
        'gallery toolbar must contain zero raw native <select> elements',
      );
      assert.equal(
        report.toolbarImpSelects,
        9,
        'gallery toolbar must render all 9 pickers as upgraded <imp-select>',
      );
      assert.equal(
        report.drilldownOk,
        true,
        'click-to-inspect drill-down and All (53) return must work and sync ?c=',
      );
      assert.equal(
        report.controlsOk,
        true,
        'live gallery environment controls failed',
      );
      assert.equal(
        report.keyboardSelectOk,
        true,
        'toolbar <imp-select> ArrowDown/Enter/Escape keyboard navigation failed',
      );
      assert.equal(
        report.themedPopupOk,
        true,
        'toolbar <imp-select> popup failed to theme across default/warm-paper/terminal x light/dark',
      );
      assert.equal(
        report.slowMotionScale,
        '4',
        '0.25x Motion Lab must set --imp-motion-scale: 4',
      );
      assert.equal(
        report.urlSynced,
        true,
        'fixture <imp-select> must sync ?c=<tag> and return cleanly on all',
      );
      assert.equal(
        report.orphanModals,
        0,
        'disposed fixtures left open dialogs or toasts',
      );
      assert.deepEqual(
        report.errors.duplicateDefines,
        [],
        'duplicate customElements.define detected',
      );
      assert.deepEqual(
        report.errors.page,
        [],
        `uncaught page errors: ${report.errors.page.join('\n')}`,
      );
      assert.deepEqual(
        report.errors.console,
        [],
        `console errors: ${report.errors.console.join('\n')}`,
      );
      // Only avatar.fixture.ts's intentional `/broken-404.png` fallback-avatar probe is expected;
      // every real stylesheet, script, font, and image load must succeed with 0 errors.
      const unexpectedResourceErrors = report.errors.resource.filter(
        (msg) =>
          !/^(?:\[imp-[a-z0-9-]+\] )?resource load error: http:\/\/127\.0\.0\.1:\d+\/broken-404\.png$/.test(
            msg,
          ),
      );
      assert.deepEqual(
        unexpectedResourceErrors,
        [],
        `resource load errors: ${unexpectedResourceErrors.join('\n')}`,
      );
      assert.deepEqual(
        report.errors.csp,
        [],
        `CSP violations: ${report.errors.csp.join('\n')}`,
      );
      // Drain all live CDP Runtime/console/Log errors; only allow the two intentional fixture 404s
      // (avatar.fixture.ts's `/broken-404.png` fallback probe and frame.fixture.ts's `/api/frame`
      // capability-mint probe on the static gallery server). Zero other 404s/CSP/runtime errors.
      assertZeroCdpErrors(
        'test1-mount-53',
        /^\[network\] Failed to load resource: the server responded with a status of 404 \(Not Found\) \(http:\/\/127\.0\.0\.1:\d+\/(?:broken-404\.png|api\/frame)\)$/,
      );

      // Verify 390x844 zero horizontal overflow on All (53) + direct ?c= and ?component= deep links.
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 390,
        height: 844,
        deviceScaleFactor: 2,
        mobile: true,
      });
      const mobileOverflow = await cdp.eval<string>(`(async () => {
        window.__impGallery.select('all');
        await new Promise((r) => requestAnimationFrame(r));
        await new Promise((r) => requestAnimationFrame(r));
        const d = document.documentElement;
        return d.scrollWidth > d.clientWidth + 1 ? d.scrollWidth + '>' + d.clientWidth : '';
      })()`);
      assert.equal(
        mobileOverflow,
        '',
        `All (53) overview overflowed horizontally at 390x844: ${mobileOverflow}`,
      );
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440,
        height: 900,
        deviceScaleFactor: 1,
        mobile: false,
      });

      for (const [query, expectedTag] of [
        ['?c=imp-button', 'imp-button'],
        ['?component=imp-avatar', 'imp-avatar'],
      ] as const) {
        await cdp.send('Page.navigate', {
          url: `${baseUrl}/ui/gallery/index.html${query}`,
        });
        await waitUntil(
          'window.__impGallery',
          `window.__impGallery ready (${query})`,
          25_000,
        );
        const deep = await cdp.eval<{
          tag: string | null;
          isOverview: boolean;
          stateCells: number;
          pickerValue: string;
        }>(`(async () => {
          const g = window.__impGallery;
          await Promise.all(
            [...document.querySelectorAll('img')].map((img) =>
              img.complete
                ? Promise.resolve()
                : new Promise((r) => {
                    img.addEventListener('load', r, { once: true });
                    img.addEventListener('error', r, { once: true });
                  }),
            ),
          );
          const sel = document.querySelector('imp-select[data-gallery-toggle="fixture"]');
          return {
            tag: g.harness.getFixture()?.tag ?? null,
            isOverview: g.harness.isOverview(),
            stateCells: g.harness.grid.querySelectorAll('[data-gallery-state]').length,
            pickerValue: sel?.value ?? '',
          };
        })()`);
        assert.equal(deep.isOverview, false, `${query} must open single-component view`);
        assert.equal(deep.tag, expectedTag);
        assert.equal(deep.pickerValue, expectedTag);
        assert.ok(deep.stateCells >= 1, `${query} must render state matrix cells`);
      }
      assertZeroCdpErrors(
        'test1-mobile-and-deeplinks',
        /^\[network\] Failed to load resource: the server responded with a status of 404 \(Not Found\) \(http:\/\/127\.0\.0\.1:\d+\/(?:broken-404\.png|api\/frame)\)$/,
      );
    });

    it('passes Tier-A 12-cell color matrix (3 themes x light/dark x normal/more), unclipped focus & tabular-nums', async () => {
      assert.ok(cdp);
      await cdp.eval<boolean>(COLOR_HELPER_JS);

      let cellsChecked = 0;
      for (const theme of TIER_A_THEMES) {
        for (const mode of TIER_A_MODES) {
          for (const contrast of TIER_A_CONTRASTS) {
            await cdp.setMedia([
              {name: 'prefers-color-scheme', value: mode},
              {
                name: 'prefers-contrast',
                value: contrast === 'more' ? 'more' : 'no-preference',
              },
              {name: 'prefers-reduced-motion', value: 'no-preference'},
              {name: 'forced-colors', value: 'none'},
            ]);
            const cell = await cdp.eval<{
              fgRatio: number;
              mutedRatio: number;
              btnSecondaryText: number;
              btnPrimaryText: number;
              inputText: number;
              inputBorder: number;
              textareaText: number;
              selectText: number;
              tabActiveText: number;
              calloutText: number;
              badgeText: number;
              codeText: number;
              kpiValueText: number;
              focusRingRatio: number;
              prefersContrastMatched: boolean;
              bgLum: number;
            }>(`(async () => {
              const g = window.__impGallery;
              const C = window.__m4eColor;
              g.harness.setEnv({
                theme: '${theme}', mode: '${mode}', contrast: '${contrast}',
                motion: 'full', dir: 'ltr', density: 'default', pointer: 'fine', textScale: 1,
              });
              const host = document.createElement('div');
              document.body.appendChild(host);
              try {
                const mk = (tag, attrs = {}, text = '') => {
                  const el = document.createElement(tag);
                  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
                  if (text) el.textContent = text;
                  host.appendChild(el);
                  return el;
                };
                const btnSec = mk('imp-button', { variant: 'secondary' }, 'Cancel');
                const btnPri = mk('imp-button', { variant: 'primary' }, 'Save');
                const inp = mk('imp-input', { value: 'Alpha 42', 'aria-label': 'Sample' });
                const ta = mk('imp-textarea', { value: 'Notes', 'aria-label': 'Notes' });
                const sel = mk('imp-select', { 'aria-label': 'Pick' });
                sel.options = [{ value: 'a', label: 'Alpha' }, { value: 'b', label: 'Beta' }];
                sel.value = 'a';
                const tabs = mk('imp-tabs', {});
                tabs.tabs = [{ value: 'one', label: 'Overview' }, { value: 'two', label: 'Details' }];
                tabs.value = 'one';
                const callout = mk('imp-callout', { tone: 'info', title: 'Notice' }, 'All checks completed.');
                const badge = mk('imp-badge', { tone: 'neutral' }, '53');
                const code = mk('imp-code-block', { language: 'ts', code: 'const x = 1;' });
                const kpi = mk('imp-kpi', { label: 'Latency', value: '12.4', unit: 'ms' });
                await new Promise((r) => requestAnimationFrame(r));

                const canvasBg = C.parse(getComputedStyle(document.body).backgroundColor);
                const bg = canvasBg[3] > 0 ? canvasBg : (${mode === 'dark' ? '[0,0,0,1]' : '[1,1,1,1]'});
                const fgRatio = C.ratio(getComputedStyle(document.body).color, bg);
                const mutedProbe = document.createElement('span');
                mutedProbe.style.color = 'var(--imp-fg-muted)';
                host.appendChild(mutedProbe);
                const mutedRatio = C.ratio(getComputedStyle(mutedProbe).color, bg);
                const focusProbe = document.createElement('span');
                focusProbe.style.color = 'var(--imp-focus-ring)';
                host.appendChild(focusProbe);
                const focusRingRatio = C.ratio(getComputedStyle(focusProbe).color, bg);

                const btnSecEl = btnSec.querySelector('button') || btnSec;
                const btnPriEl = btnPri.querySelector('button') || btnPri;
                const inpCtrl = inp.querySelector('input') || inp;
                const inpFrame = inp.querySelector('[data-part="control"], [data-part="box"]') || inp;
                const inputBorder = C.ratio(getComputedStyle(inpFrame).borderTopColor, C.bgOf(inpFrame, true, '${mode}'));
                const taCtrl = ta.querySelector('textarea') || ta;
                const selBtn = sel.querySelector('button, [role="combobox"]') || sel;
                const tabActive = tabs.querySelector('[role="tab"][aria-selected="true"], [role="tab"]') || tabs;
                const codeEl = code.querySelector('code, pre') || code;
                const kpiVal = kpi.querySelector('[data-part="value"]') || kpi;
                const textRatio = (el) => C.ratio(getComputedStyle(el).color, C.bgOf(el, false, '${mode}'));

                return {
                  fgRatio,
                  mutedRatio,
                  btnSecondaryText: textRatio(btnSecEl),
                  btnPrimaryText: textRatio(btnPriEl),
                  inputText: textRatio(inpCtrl),
                  inputBorder,
                  textareaText: textRatio(taCtrl),
                  selectText: textRatio(selBtn),
                  tabActiveText: textRatio(tabActive),
                  calloutText: textRatio(callout),
                  badgeText: textRatio(badge),
                  codeText: textRatio(codeEl),
                  kpiValueText: textRatio(kpiVal),
                  focusRingRatio,
                  prefersContrastMatched: matchMedia('(prefers-contrast: ${contrast === 'more' ? 'more' : 'no-preference'})').matches,
                  bgLum: 0.2126 * bg[0] + 0.7152 * bg[1] + 0.0722 * bg[2],
                };
              } finally {
                host.remove();
              }
            })()`);

            const label = `[${theme}/${mode}/${contrast}]`;
            const minText = contrast === 'more' ? 7.0 : 4.5;
            const minMuted = contrast === 'more' ? 7.0 : 4.5;
            const minUi = contrast === 'more' ? 4.5 : 3.0;
            if (mode === 'light')
              assert.ok(
                cell.bgLum > 0.5,
                `${label} expected light bg, got lum=${cell.bgLum}`,
              );
            else
              assert.ok(
                cell.bgLum < 0.35,
                `${label} expected dark bg, got lum=${cell.bgLum}`,
              );

            assert.ok(
              cell.fgRatio >= minText,
              `${label} body fg contrast ${cell.fgRatio.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.mutedRatio >= minMuted,
              `${label} muted fg contrast ${cell.mutedRatio.toFixed(2)} < ${minMuted}`,
            );
            assert.ok(
              cell.btnSecondaryText >= minText,
              `${label} secondary button contrast ${cell.btnSecondaryText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.btnPrimaryText >= 4.5,
              `${label} primary button contrast ${cell.btnPrimaryText.toFixed(2)} < 4.5`,
            );
            assert.ok(
              cell.inputText >= minText,
              `${label} input text contrast ${cell.inputText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.inputBorder >= minUi,
              `${label} input border contrast ${cell.inputBorder.toFixed(2)} < ${minUi}`,
            );
            assert.equal(
              cell.prefersContrastMatched,
              true,
              `${label} prefers-contrast media query did not match`,
            );
            assert.ok(
              cell.textareaText >= minText,
              `${label} textarea text contrast ${cell.textareaText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.selectText >= minText,
              `${label} select text contrast ${cell.selectText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.tabActiveText >= minText,
              `${label} active tab text contrast ${cell.tabActiveText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.calloutText >= minText,
              `${label} callout text contrast ${cell.calloutText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.badgeText >= minText,
              `${label} badge text contrast ${cell.badgeText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.codeText >= minText,
              `${label} code-block text contrast ${cell.codeText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.kpiValueText >= minText,
              `${label} kpi value contrast ${cell.kpiValueText.toFixed(2)} < ${minText}`,
            );
            assert.ok(
              cell.focusRingRatio >= minUi,
              `${label} focus-ring contrast ${cell.focusRingRatio.toFixed(2)} < ${minUi}`,
            );
            cellsChecked++;
          }
        }
      }
      assert.equal(
        cellsChecked,
        12,
        'must certify all 12 theme x mode x contrast combinations',
      );

      // Keyboard :focus-visible outline >= 2px & unclipped by any overflow:hidden/clip/scroll/auto
      // ancestor across 6 interactive controls, plus tabular-nums across 4 numeric surfaces.
      await cdp.setMedia([
        {name: 'prefers-color-scheme', value: 'light'},
        {name: 'prefers-contrast', value: 'no-preference'},
        {name: 'forced-colors', value: 'none'},
      ]);
      await cdp.eval<void>(`(() => {
        const g = window.__impGallery;
        g.harness.setEnv({ theme: 'default', mode: 'light', contrast: 'normal', dir: 'ltr', pointer: 'fine', textScale: 1 });
        const box = document.createElement('div');
        box.id = 'm4e-focus-suite';
        box.style.cssText = 'display:flex;flex-wrap:wrap;gap:16px;padding:16px;';
        const origin = document.createElement('button');
        origin.id = 'm4e-tab-origin';
        origin.textContent = 'Origin';
        const btn = document.createElement('imp-button'); btn.textContent = 'Action';
        const inp = document.createElement('imp-input'); inp.setAttribute('aria-label', 'Name');
        const sel = document.createElement('imp-select'); sel.setAttribute('aria-label', 'Choice');
        sel.options = [{ value: 'a', label: 'Alpha' }]; sel.value = 'a';
        const chk = document.createElement('imp-checkbox'); chk.textContent = 'Agree';
        const sw = document.createElement('imp-switch'); sw.textContent = 'Notify';
        const tabs = document.createElement('imp-tabs');
        tabs.tabs = [{ value: 'one', label: 'One' }, { value: 'two', label: 'Two' }];
        tabs.value = 'one';
        box.append(origin, btn, inp, sel, chk, sw, tabs);
        g.harness.stage.replaceChildren(box);
        origin.focus();
      })()`);

      const focusResults: Array<{
        step: number;
        tag: string;
        ringPx: number;
        clippedBy: string | null;
      }> = [];
      for (let step = 0; step < 6; step++) {
        await pressKey(cdp, 'Tab', 'Tab', 9);
        const fr = await cdp.eval<{
          tag: string;
          ringPx: number;
          clippedBy: string | null;
        }>(`(() => {
          const ae = document.activeElement;
          if (!ae) return { tag: '', ringPx: 0, clippedBy: 'no-active-element' };
          // Locate the element drawing the :focus-visible outline/ring (ae itself, its imp-* host, or
          // a sibling indicator such as imp-checkbox [data-part="box"] / imp-switch [data-part="track"]).
          const impHost = ae.closest?.('imp-input, imp-select, imp-checkbox, imp-switch, imp-button');
          const candidates = [
            ae,
            impHost,
            ae.parentElement,
            ...(impHost ? impHost.querySelectorAll('[data-part="box"], [data-part="track"], [data-part="control"]') : []),
          ].filter(Boolean);
          let ringEl = ae;
          let ringPx = 0;
          let ringReach = 0;
          for (const el of candidates) {
            const cs = getComputedStyle(el);
            const ow = cs.outlineStyle !== 'none' ? parseFloat(cs.outlineWidth) || 0 : 0;
            const oo = parseFloat(cs.outlineOffset) || 0;
            if (ow > ringPx) {
              ringEl = el;
              ringPx = ow;
              ringReach = ow + Math.max(0, oo);
            }
          }
          const r = ringEl.getBoundingClientRect();
          const ringBox = {
            left: r.left - ringReach,
            top: r.top - ringReach,
            right: r.right + ringReach,
            bottom: r.bottom + ringReach,
          };
          let clippedBy = null;
          for (let anc = ringEl.parentElement; anc && anc !== document.documentElement; anc = anc.parentElement) {
            const acs = getComputedStyle(anc);
            const clipsX = /(hidden|clip|auto|scroll)/.test(acs.overflowX);
            const clipsY = /(hidden|clip|auto|scroll)/.test(acs.overflowY);
            if (!clipsX && !clipsY) continue;
            const ar = anc.getBoundingClientRect();
            if (
              (clipsX && (ringBox.left < ar.left - 0.5 || ringBox.right > ar.right + 0.5)) ||
              (clipsY && (ringBox.top < ar.top - 0.5 || ringBox.bottom > ar.bottom + 0.5))
            ) {
              clippedBy = anc.tagName.toLowerCase() + (anc.className ? '.' + String(anc.className).trim().replace(/\\s+/g, '.') : '');
              break;
            }
          }
          const hostTag = (ae.closest?.('[class], imp-button, imp-input, imp-select, imp-checkbox, imp-switch, imp-tabs') || ae).tagName.toLowerCase();
          return { tag: hostTag, ringPx, clippedBy };
        })()`);
        focusResults.push({step, ...fr});
      }
      for (const fr of focusResults) {
        assert.ok(
          fr.ringPx >= 1.9,
          `step ${fr.step} (${fr.tag}) expected >= 2px :focus-visible outline, got ${fr.ringPx}px`,
        );
        assert.equal(
          fr.clippedBy,
          null,
          `step ${fr.step} (${fr.tag}) :focus-visible ring clipped by ancestor ${fr.clippedBy}`,
        );
      }

      const numeric = await cdp.eval<Record<string, string>>(`(async () => {
        document.getElementById('m4e-focus-suite')?.remove();
        const host = document.createElement('div');
        const badge = document.createElement('imp-badge'); badge.textContent = '128';
        const meter = document.createElement('imp-meter'); meter.setAttribute('value', '64'); meter.setAttribute('label', 'Load');
        const kpi = document.createElement('imp-kpi'); kpi.setAttribute('label', 'Ops'); kpi.setAttribute('value', '1024');
        const table = document.createElement('imp-table');
        table.columns = [{ id: 'n', header: 'Count', align: 'end', format: 'number' }];
        table.rows = [{ id: '1', n: 42 }];
        host.append(badge, meter, kpi, table);
        document.body.appendChild(host);
        await new Promise((r) => requestAnimationFrame(r));
        const out = {
          badge: getComputedStyle(badge).fontVariantNumeric,
          meter: getComputedStyle(meter.querySelector('[data-part="value"]') || meter).fontVariantNumeric,
          kpi: getComputedStyle(kpi.querySelector('[data-part="value"]') || kpi).fontVariantNumeric,
          table: getComputedStyle(table.querySelector('[role="gridcell"]') || table).fontVariantNumeric,
        };
        host.remove();
        return out;
      })()`);
      for (const [k, v] of Object.entries(numeric)) {
        assert.match(v, /tabular-nums/, `${k} missing tabular-nums (got ${v})`);
      }
      assertZeroCdpErrors('test2-tier-a-12-cell');
    });

    it('certifies RTL logical mirroring, forced-colors, reduced-motion, >= 44px coarse targets & 200% text scale', async () => {
      assert.ok(cdp);

      // 1. RTL logical flip across tabs, split, and button leading/trailing slots with 0 overflow.
      const rtl = await cdp.eval<{
        tabsFlipped: boolean;
        splitFlipped: boolean;
        buttonSlotFlipped: boolean;
        noOverflow: boolean;
      }>(`(async () => {
        const g = window.__impGallery;
        const measure = async (dir) => {
          g.harness.setEnv({ theme: 'default', mode: 'light', contrast: 'normal', motion: 'reduce', dir, pointer: 'fine', textScale: 1 });
          g.select('imp-tabs');
          await new Promise((r) => requestAnimationFrame(r));
          const tabs = [...g.harness.stage.querySelectorAll('[role="tab"]')];
          const tabDelta = tabs.length >= 2 ? tabs[1].getBoundingClientRect().left - tabs[0].getBoundingClientRect().left : 0;

          g.select('imp-split');
          await new Promise((r) => requestAnimationFrame(r));
          const panes = [...g.harness.stage.querySelectorAll('imp-split > imp-pane')];
          const splitDelta = panes.length >= 2 ? panes[1].getBoundingClientRect().left - panes[0].getBoundingClientRect().left : 0;

          const btn = document.createElement('imp-button');
          const lead = document.createElement('span');
          lead.dataset.slot = 'leading';
          lead.textContent = '*';
          const lbl = document.createElement('span');
          lbl.textContent = 'Action';
          btn.append(lead, lbl);
          g.harness.stage.appendChild(btn);
          await new Promise((r) => requestAnimationFrame(r));
          const btnDelta = lbl.getBoundingClientRect().left - lead.getBoundingClientRect().left;
          const noOverflow = document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1;
          btn.remove();
          return { tabDelta, splitDelta, btnDelta, noOverflow };
        };
        const ltrM = await measure('ltr');
        const rtlM = await measure('rtl');
        g.harness.setEnv({ dir: 'ltr', motion: 'full' });
        return {
          tabsFlipped: ltrM.tabDelta > 0 && rtlM.tabDelta < 0,
          splitFlipped: ltrM.splitDelta > 0 && rtlM.splitDelta < 0,
          buttonSlotFlipped: ltrM.btnDelta > 0 && rtlM.btnDelta < 0,
          noOverflow: ltrM.noOverflow && rtlM.noOverflow,
        };
      })()`);
      assert.equal(
        rtl.tabsFlipped,
        true,
        'imp-tabs must reverse tab inline order under dir="rtl"',
      );
      assert.equal(
        rtl.splitFlipped,
        true,
        'imp-split must reverse horizontal panes under dir="rtl"',
      );
      assert.equal(
        rtl.buttonSlotFlipped,
        true,
        'imp-button leading slot must mirror under dir="rtl"',
      );
      assert.equal(
        rtl.noOverflow,
        true,
        'RTL view must not overflow horizontally',
      );

      // 2. Reduced motion collapses transitions across animated controls.
      await cdp.setMedia([{name: 'prefers-reduced-motion', value: 'reduce'}]);
      const motion = await cdp.eval<{maxTransitionMs: number}>(`(async () => {
        const g = window.__impGallery;
        g.harness.setEnv({ motion: 'reduce' });
        const host = document.createElement('div');
        document.body.appendChild(host);
        try {
          for (const tag of ['imp-button', 'imp-switch', 'imp-checkbox', 'imp-input', 'imp-chip']) {
            const el = document.createElement(tag);
            el.textContent = tag;
            host.appendChild(el);
          }
          await new Promise((r) => requestAnimationFrame(r));
          let maxMs = 0;
          for (const el of host.querySelectorAll('*')) {
            const durs = getComputedStyle(el).transitionDuration.split(',');
            for (const d of durs) {
              const t = d.trim();
              const ms = t.endsWith('ms') ? parseFloat(t) : t.endsWith('s') ? parseFloat(t) * 1000 : 0;
              if (ms > maxMs) maxMs = ms;
            }
          }
          return { maxTransitionMs: maxMs };
        } finally {
          host.remove();
          g.harness.setEnv({ motion: 'full' });
        }
      })()`);
      assert.equal(
        motion.maxTransitionMs,
        0,
        `expected 0ms transition under reduced-motion, got ${motion.maxTransitionMs}ms`,
      );
      await cdp.setMedia([
        {name: 'prefers-reduced-motion', value: 'no-preference'},
      ]);

      // 3. Forced-colors: active preserves visible borders and non-zero geometry on key controls.
      await cdp.setMedia([{name: 'forced-colors', value: 'active'}]);
      const forced = await cdp.eval<{
        active: boolean;
        allVisible: boolean;
        buttonHasBorder: boolean;
      }>(`(async () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        try {
          const tags = ['imp-button', 'imp-input', 'imp-checkbox', 'imp-switch', 'imp-callout', 'imp-badge'];
          const els = tags.map((t) => {
            const el = document.createElement(t);
            if (t !== 'imp-input') el.textContent = 'Item';
            host.appendChild(el);
            return el;
          });
          await new Promise((r) => requestAnimationFrame(r));
          const allVisible = els.every((el) => {
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden';
          });
          const btnEl = els[0].querySelector('button') || els[0];
          const bcs = getComputedStyle(btnEl);
          const buttonHasBorder = bcs.borderTopStyle !== 'none' && parseFloat(bcs.borderTopWidth) >= 1;
          return {
            active: matchMedia('(forced-colors: active)').matches,
            allVisible,
            buttonHasBorder,
          };
        } finally {
          host.remove();
        }
      })()`);
      assert.equal(forced.active, true);
      assert.equal(forced.allVisible, true);
      assert.equal(forced.buttonHasBorder, true);
      await cdp.setMedia([{name: 'forced-colors', value: 'none'}]);

      // 4. Coarse pointer >= 44x44px interactive touch targets (real any-pointer: coarse) + 200% text scale.
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1280,
        height: 900,
        deviceScaleFactor: 1,
        mobile: true,
      });
      await cdp.send('Emulation.setTouchEmulationEnabled', {
        enabled: true,
        maxTouchPoints: 5,
      });
      const coarse = await cdp.eval<{
        matched: boolean;
        boxes: Record<string, {w: number; h: number}>;
      }>(`(async () => {
        const g = window.__impGallery;
        g.harness.setEnv({ pointer: 'coarse', density: 'default', textScale: 1 });
        const host = document.createElement('div');
        document.body.appendChild(host);
        const boxes = {};
        try {
          const btn = document.createElement('imp-button');
          btn.textContent = 'Tap target';
          const inp = document.createElement('imp-input');
          inp.setAttribute('aria-label', 'Tap input');
          const sel = document.createElement('imp-select');
          sel.setAttribute('aria-label', 'Tap select');
          sel.options = [{ value: 'a', label: 'Alpha' }];
          const chk = document.createElement('imp-checkbox');
          chk.textContent = 'Check';
          const sw = document.createElement('imp-switch');
          sw.textContent = 'Toggle';
          const tabs = document.createElement('imp-tabs');
          tabs.tabs = [{ value: 'one', label: 'One' }, { value: 'two', label: 'Two' }];
          tabs.value = 'one';
          const ta = document.createElement('imp-textarea');
          ta.setAttribute('aria-label', 'Notes');
          const row = document.createElement('imp-row');
          row.setAttribute('title', 'Item');
          row.setAttribute('interactive', '');
          const split = document.createElement('imp-split');
          split.setAttribute('orientation', 'horizontal');
          split.style.cssText = 'inline-size:320px;block-size:120px;';
          const pA = document.createElement('imp-pane'); pA.textContent = 'A';
          const pB = document.createElement('imp-pane'); pB.textContent = 'B';
          split.append(pA, pB);
          host.append(btn, inp, ta, sel, chk, sw, tabs, row, split);
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const tab0 = tabs.querySelector('[role="tab"]') || tabs;
          for (const [k, el] of [
            ['imp-button', btn],
            ['imp-input', inp],
            ['imp-textarea', ta],
            ['imp-select', sel],
            ['imp-checkbox', chk],
            ['imp-switch', sw],
            ['imp-tabs[role=tab]', tab0],
            ['imp-row[interactive]', row],
          ]) {
            const r = el.getBoundingClientRect();
            boxes[k] = { w: r.width, h: r.height };
          }
          // Measure <imp-split> separator interactive hit width (element or ::before/::after hit zone).
          const sep = split.querySelector('[role="separator"], [data-part="handle"], [data-part="gutter"]');
          let splitterHitPx = 0;
          if (sep) {
            const sr = sep.getBoundingClientRect();
            const beforeW = parseFloat(getComputedStyle(sep, '::before').width) || 0;
            const afterW = parseFloat(getComputedStyle(sep, '::after').width) || 0;
            // Also verify elementFromPoint hit reach around separator center.
            const cx = sr.left + sr.width / 2;
            const cy = sr.top + sr.height / 2;
            let hitSpan = 0;
            for (let dx = -20; dx <= 20; dx++) {
              const hit = document.elementFromPoint(cx + dx, cy);
              if (hit === sep || (hit && sep.contains(hit))) hitSpan++;
            }
            splitterHitPx = Math.max(sr.width, beforeW, afterW, hitSpan);
          }
          return { matched: matchMedia('(any-pointer: coarse)').matches, boxes, splitterHitPx };
        } finally {
          host.remove();
        }
      })()`);
      await cdp.send('Emulation.setTouchEmulationEnabled', {enabled: false});
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440,
        height: 900,
        deviceScaleFactor: 1,
        mobile: false,
      });

      assert.equal(
        coarse.matched,
        true,
        'expected @media (any-pointer: coarse) to match',
      );
      for (const [tag, box] of Object.entries(coarse.boxes)) {
        assert.ok(
          box.w >= 43.5 && box.h >= 43.5,
          `${tag} coarse-pointer target ${box.w.toFixed(1)}x${box.h.toFixed(1)}px < 44x44px`,
        );
      }
      assert.ok(
        (coarse as {splitterHitPx: number}).splitterHitPx >= 23.5,
        `<imp-split> coarse separator hit width ${(coarse as {splitterHitPx: number}).splitterHitPx}px < 24px`,
      );

      // 200% text scale (--imp-text-scale: 2) across 5 real mounted components with 0 viewport overflow.
      const zoom = await cdp.eval<{
        scaledFontPx: number;
        buttonGrew: boolean;
        inputGrew: boolean;
        calloutGrew: boolean;
        kpiGrew: boolean;
        rowGrew: boolean;
        zoomNoOverflow: boolean;
      }>(`(async () => {
        const g = window.__impGallery;
        const host = document.createElement('div');
        host.style.cssText = 'display:grid;gap:8px;max-inline-size:100%;padding:8px;box-sizing:border-box;';
        const btn = document.createElement('imp-button'); btn.textContent = 'Confirm action';
        const inp = document.createElement('imp-input'); inp.setAttribute('value', 'Scaled input'); inp.setAttribute('aria-label', 'Scaled');
        const cal = document.createElement('imp-callout'); cal.setAttribute('title', 'Heads up'); cal.textContent = 'Readable at 200% text scale without clipping.';
        const kpi = document.createElement('imp-kpi'); kpi.setAttribute('label', 'Throughput'); kpi.setAttribute('value', '98.4'); kpi.setAttribute('unit', '%');
        const row = document.createElement('imp-row'); row.setAttribute('title', 'Primary workspace'); row.setAttribute('subtitle', 'Synced');
        const probe = document.createElement('p'); probe.style.fontSize = 'var(--imp-fs-base)'; probe.textContent = 'Scaled copy';
        host.append(btn, inp, cal, kpi, row, probe);
        g.harness.stage.replaceChildren(host);
        try {
          g.harness.setEnv({ pointer: 'fine', textScale: 1 });
          await new Promise((r) => requestAnimationFrame(r));
          const baseH = {
            btn: btn.getBoundingClientRect().height,
            inp: parseFloat(getComputedStyle(inp.querySelector('input') || inp).fontSize),
            cal: parseFloat(getComputedStyle(cal).fontSize),
            kpi: parseFloat(getComputedStyle(kpi.querySelector('[data-part="value"]') || kpi).fontSize),
            row: parseFloat(getComputedStyle(row.querySelector('[data-part="title"]') || row).fontSize),
          };
          g.harness.setEnv({ pointer: 'fine', textScale: 2 });
          await new Promise((r) => requestAnimationFrame(r));
          return {
            scaledFontPx: parseFloat(getComputedStyle(probe).fontSize),
            buttonGrew: btn.getBoundingClientRect().height > baseH.btn * 1.2,
            inputGrew: parseFloat(getComputedStyle(inp.querySelector('input') || inp).fontSize) >= baseH.inp * 1.8,
            calloutGrew: parseFloat(getComputedStyle(cal).fontSize) >= baseH.cal * 1.8,
            kpiGrew: parseFloat(getComputedStyle(kpi.querySelector('[data-part="value"]') || kpi).fontSize) >= baseH.kpi * 1.8,
            rowGrew: parseFloat(getComputedStyle(row.querySelector('[data-part="title"]') || row).fontSize) >= baseH.row * 1.8,
            zoomNoOverflow: document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1,
          };
        } finally {
          host.remove();
          g.harness.setEnv({ pointer: 'fine', textScale: 1 });
        }
      })()`);
      assert.ok(
        zoom.scaledFontPx >= 27.5,
        `expected 200% base font >= 28px, got ${zoom.scaledFontPx}px`,
      );
      assert.equal(
        zoom.buttonGrew,
        true,
        'imp-button did not scale at 200% textScale',
      );
      assert.equal(
        zoom.inputGrew,
        true,
        'imp-input font did not scale at 200% textScale',
      );
      assert.equal(
        zoom.calloutGrew,
        true,
        'imp-callout font did not scale at 200% textScale',
      );
      assert.equal(
        zoom.kpiGrew,
        true,
        'imp-kpi value font did not scale at 200% textScale',
      );
      assert.equal(
        zoom.rowGrew,
        true,
        'imp-row title font did not scale at 200% textScale',
      );
      assert.equal(
        zoom.zoomNoOverflow,
        true,
        '200% text scale caused horizontal viewport overflow',
      );
      assertZeroCdpErrors('test3-a11y-modalities');
    });

    it('certifies warm-boot CLS = 0.00 and 0-reparent responsive reflow across 1440x900 -> 900x800 -> 390x844', async () => {
      assert.ok(cdp);
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440,
        height: 900,
        deviceScaleFactor: 1,
        mobile: false,
      });

      // Cold boot primes HTTP cache (seq N), then warm reload (seq N+1) measures CLS strictly on
      // the reloaded document (impossible to race against cold window.__bootReady).
      const seqBefore = bootRenderSeq;
      await cdp.send('Page.navigate', {url: `${baseUrl}/__bench/boot`});
      await waitUntil(
        `window.__bootSeq === ${seqBefore + 1} && window.__bootReady === true`,
        'cold boot ready',
      );
      await cdp.eval<void>('window.__bootReady = false');
      await cdp.send('Page.reload', {ignoreCache: false});
      await waitUntil(
        `window.__bootSeq === ${seqBefore + 2} && window.__bootReady === true`,
        'warm reload ready (distinct bootSeq)',
      );
      await new Promise((r) => setTimeout(r, 150));

      const warm = await cdp.eval<{
        bootSeq: number;
        navType: string;
        clsSupported: boolean;
        hasObserver: boolean;
        clsError: string | null;
        cls: number;
        splitOrientation: string | null;
        feedCount: number;
        errors: {
          page: string[];
          console: string[];
          resource: string[];
          csp: string[];
        };
      }>(`(async () => {
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        window.__clsObserver?.takeRecords?.().forEach((e) => {
          if (!e.hadRecentInput) window.__cls += e.value;
        });
        // Capture exact child references and parent pointers before viewport reflow sweep.
        const trackedIds = ['boot-split', 'pane-primary', 'pane-detail', 'boot-feed', 'detail-note', 'boot-dock', 'boot-omni', 'boot-status'];
        window.__reflowSnap = trackedIds.map((id) => {
          const el = document.getElementById(id);
          return { id, el, parent: el?.parentElement ?? null };
        });
        const input = document.getElementById('detail-note');
        input.focus();
        input.setSelectionRange(5, 13);
        const nav = performance.getEntriesByType('navigation')[0];
        return {
          bootSeq: window.__bootSeq,
          navType: nav ? String(nav.type) : '',
          clsSupported: Boolean(window.__clsSupported),
          hasObserver: Boolean(window.__clsObserver),
          clsError: window.__clsError,
          cls: window.__cls,
          splitOrientation: document.getElementById('boot-split')?.getAttribute('orientation') ?? null,
          feedCount: document.querySelectorAll('#boot-feed imp-message').length,
          errors: {
            page: window.__m4eErrors.page,
            console: window.__m4eErrors.console,
            resource: window.__m4eErrors.resource,
            csp: window.__m4eErrors.csp,
          },
        };
      })()`);

      assert.equal(warm.bootSeq, seqBefore + 2);
      assert.equal(
        warm.navType,
        'reload',
        `expected reload navigation, got ${warm.navType}`,
      );
      assert.equal(
        warm.clsSupported,
        true,
        'Chromium must support layout-shift PerformanceObserver',
      );
      assert.equal(
        warm.hasObserver,
        true,
        'layout-shift PerformanceObserver must be active',
      );
      assert.equal(
        warm.clsError,
        null,
        `PerformanceObserver error: ${warm.clsError}`,
      );
      assert.equal(warm.splitOrientation, 'horizontal');
      assert.ok(
        warm.cls < 0.001,
        `expected warm-boot CLS = 0.00 (< 0.001), got ${warm.cls}`,
      );
      assert.equal(warm.feedCount, 12);
      assert.deepEqual(warm.errors.page, []);
      assert.deepEqual(warm.errors.console, []);
      assert.deepEqual(warm.errors.resource, []);
      assert.deepEqual(warm.errors.csp, []);

      // Responsive reflow across desktop (1440x900) -> tablet (900x800) -> mobile (390x844) -> desktop (1440x900).
      for (const [width, height] of [
        [900, 800],
        [390, 844],
        [1440, 900],
      ] as const) {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width,
          height,
          deviceScaleFactor: 1,
          mobile: width < 600,
        });
        const snap = await cdp.eval<{
          reparented: string[];
          overflowPx: number;
          dockOverlapPx: number;
          focusPreserved: boolean;
          selectionPreserved: boolean;
          tier: string;
        }>(`(async () => {
          document.getElementById('boot-shell').measure();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const reparented = [];
          for (const item of window.__reflowSnap) {
            const cur = document.getElementById(item.id);
            if (cur !== item.el || cur?.parentElement !== item.parent) {
              reparented.push(item.id);
            }
          }
          const dockR = document.getElementById('boot-dock').getBoundingClientRect();
          const statusR = document.getElementById('boot-status').getBoundingClientRect();
          const dockOverlapPx =
            dockR.height > 0 && statusR.height > 0 ? Math.max(0, dockR.bottom - statusR.top) : 0;
          const inp = document.getElementById('detail-note');
          return {
            reparented,
            overflowPx: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
            dockOverlapPx,
            focusPreserved: document.activeElement === inp,
            selectionPreserved: inp.selectionStart === 5 && inp.selectionEnd === 13,
            tier: String(document.getElementById('boot-shell').tier?.value ?? ''),
          };
        })()`);

        assert.deepEqual(
          snap.reparented,
          [],
          `reparent detected at ${width}x${height}: ${snap.reparented.join(',')}`,
        );
        assert.ok(
          snap.overflowPx <= 1,
          `horizontal overflow ${snap.overflowPx}px at ${width}x${height}`,
        );
        assert.ok(
          snap.dockOverlapPx <= 1,
          `floating dock overlapped statusbar by ${snap.dockOverlapPx}px at ${width}x${height}`,
        );
        assert.equal(
          snap.focusPreserved,
          true,
          `active input focus lost at ${width}x${height}`,
        );
        assert.equal(
          snap.selectionPreserved,
          true,
          `input selection lost at ${width}x${height}`,
        );
        assert.ok(snap.tier.length > 0);
      }
      assertZeroCdpErrors('test4-warm-cls-and-reflow');
    });

    it('5) <imp-shell> first-paint CDP Network closure <= 30,720 B gz with 0 fake-lazy imports & full interactive focus/drivable', async () => {
      assert.ok(cdp);
      const BOOT_MAX_GZ = 30 * 1024; // 30,720 B
      const assetPrefix = `/assets/${MANIFEST_HASH}/`;

      // Attach a dedicated CDP Network observer with browser cache disabled so every CSS/JS fetch
      // (including any microtask/timer/rAF dynamic `import(...)` waterfall) is intercepted verbatim.
      serverAssetGzBytes.clear();
      cdpNetRequests.length = 0;
      cdpNetEncoded.clear();
      cdpReqIdToUrl.clear();
      const onTapMsg = (ev: MessageEvent): void => {
        if (!recordShellNet) return;
        const msg = JSON.parse(String(ev.data)) as {
          method?: string;
          params?: {
            requestId?: string;
            request?: {url?: string};
            encodedDataLength?: number;
          };
        };
        if (
          msg.method === 'Network.requestWillBeSent' &&
          msg.params?.request?.url
        ) {
          const u = new URL(msg.params.request.url).pathname;
          if (u.startsWith(assetPrefix)) {
            const logical = u.slice(assetPrefix.length);
            cdpNetRequests.push(logical);
            if (msg.params.requestId) {
              cdpReqIdToUrl.set(msg.params.requestId, logical);
            }
          }
        } else if (
          msg.method === 'Network.loadingFinished' &&
          msg.params?.requestId
        ) {
          const logical = cdpReqIdToUrl.get(msg.params.requestId);
          if (logical) {
            cdpNetEncoded.set(logical, msg.params.encodedDataLength ?? 0);
          }
        }
      };
      let tapCallSeq = 900_000;
      const tapCall = (
        method: string,
        params: Record<string, unknown> = {},
      ): Promise<void> =>
        new Promise<void>((res, rej) => {
          assert.ok(errorTapWs);
          const id = ++tapCallSeq;
          const done = (ev: MessageEvent): void => {
            const m = JSON.parse(String(ev.data)) as {
              id?: number;
              error?: {message?: string};
            };
            if (m.id === id) {
              errorTapWs?.removeEventListener('message', done);
              if (m.error) {
                rej(new Error(`${method}: ${m.error.message ?? 'CDP error'}`));
              } else {
                res();
              }
            }
          };
          errorTapWs.addEventListener('message', done);
          errorTapWs.send(JSON.stringify({id, method, params}));
        });

      errorTapWs?.addEventListener('message', onTapMsg);
      try {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 1440,
          height: 900,
          deviceScaleFactor: 1,
          mobile: false,
        });
        await tapCall('Network.enable');
        await tapCall('Network.clearBrowserCache');
        await tapCall('Network.setCacheDisabled', {cacheDisabled: true});
        recordShellNet = true;

        await cdp.send('Page.navigate', {
          url: `${baseUrl}/__bench/shell_boot`,
        });
        await waitUntil(
          'window.__shellBootReady === true',
          'minimal <imp-shell> first paint (2x rAF)',
        );
        // Settle timers + idle + 2x rAF so any deferred-after-mount cheat is caught red-handed.
        await cdp.eval<boolean>(`(async () => {
          await new Promise((r) => setTimeout(r, 80));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return true;
        })()`);

        const expectedStatic = [
          'ui/boot.css',
          'ui/components/shell.css',
          'ui/components/shell.js',
          'ui/core/drivable.js',
          'ui/core/focus.js',
          'ui/core/reactive.js',
          'ui/theme.css',
        ];
        assert.deepEqual(
          [...cdpNetRequests].sort(),
          expectedStatic,
          `unexpected first-paint CDP Network requests: ${JSON.stringify(cdpNetRequests)}`,
        );
        assert.deepEqual(
          [...serverAssetGzBytes.keys()].sort(),
          expectedStatic,
          `server-observed asset requests diverged from CDP: ${JSON.stringify([...serverAssetGzBytes.keys()])}`,
        );
        for (const forbidden of [
          'ui/core/layout.js',
          'ui/core/mount.js',
          'ui/core/format.js',
          'ui/core/dispatch.js',
          'ui/core/key.js',
          'ui/core/doors.js',
          'ui/core/floating.js',
        ]) {
          assert.ok(
            !cdpNetRequests.includes(forbidden),
            `${forbidden} must NOT be fetched during <imp-shell> initial mount + first paint`,
          );
        }

        // Verify BOTH stripped-gz bytes (_js_minify.py, gzip -9 mtime=0) AND live raw-dist HTTP gzip
        // wire bytes across every requested CSS+JS asset stay strictly <= 30,720 B (30 KiB).
        const strippedGzTotal = Number(
          execFileSync(
            'python3',
            [
              '-c',
              [
                'import gzip, pathlib, sys',
                'ui = pathlib.Path(sys.argv[1]); sys.path.insert(0, str(ui.parent.parent / "tools" / "verify"))',
                'from _js_minify import minify_css, minify_js_bytes',
                'gz = lambda b: len(gzip.compress(b, compresslevel=9, mtime=0))',
                'tot = 0',
                'for rel in sys.argv[2:]:',
                '  if rel in ("ui/theme.css", "ui/boot.css"): tot += gz((ui / "dist" / rel[3:]).read_bytes())',
                '  elif rel.endswith(".css"): tot += gz(minify_css((ui / rel[3:]).read_text()).encode())',
                '  else:',
                '    p = rel[3:].split("/"); f = ui / "/".join(p[:-1] + ["dist", p[-1]])',
                '    tot += gz(minify_js_bytes(f.read_text()))',
                'print(tot)',
              ].join('\n'),
              UI_ROOT,
              ...cdpNetRequests,
            ],
            {encoding: 'utf8'},
          ).trim(),
        );
        const wireGzTotal = [...serverAssetGzBytes.values()].reduce(
          (a, b) => a + b,
          0,
        );
        const finishDeadline = Date.now() + 1_000;
        while (
          cdpNetEncoded.size < expectedStatic.length &&
          Date.now() < finishDeadline
        ) {
          await new Promise((r) => setTimeout(r, 15));
        }
        assert.equal(
          cdpNetEncoded.size,
          expectedStatic.length,
          `expected Network.loadingFinished for all ${expectedStatic.length} static assets, got ${cdpNetEncoded.size}`,
        );
        const cdpEncodedTotal = [...cdpNetEncoded.values()].reduce(
          (a, b) => a + b,
          0,
        );
        assert.ok(
          strippedGzTotal > 0 && strippedGzTotal <= BOOT_MAX_GZ,
          `<imp-shell> first-paint stripped-gz total ${strippedGzTotal}B > ${BOOT_MAX_GZ}B`,
        );
        assert.ok(
          wireGzTotal > 0 && wireGzTotal <= BOOT_MAX_GZ,
          `<imp-shell> first-paint live HTTP gzip body total ${wireGzTotal}B > ${BOOT_MAX_GZ}B`,
        );
        assert.ok(
          cdpEncodedTotal > 0 && cdpEncodedTotal <= BOOT_MAX_GZ,
          `<imp-shell> first-paint CDP encodedDataLength ${cdpEncodedTotal}B > ${BOOT_MAX_GZ}B`,
        );

        // Verify interactive layout/safeWorkRect, RTL mirror, tier reflow, skip-link/focusMain,
        // trusted F6 / Shift+F6 cycling, and enumerateDrivables() — STILL with 0 new network fetches.
        const initial = await cdp.eval<{
          tier: string;
          top: number;
          start: number;
          bottom: number;
          end: number;
          safeW: number;
          safeH: number;
          rtlLeft: number;
          focusedMain: string;
          skipFocused: string;
          drvRef: string;
          drvKind: string;
          drvCmds: string[];
        }>(`(async () => {
          const sh = document.getElementById('min-shell');
          const ins = sh.reservedInsets.value;
          const sr = sh.safeWorkRect.value;
          const tier = sh.tier.value;

          document.documentElement.dir = 'rtl';
          sh.measure();
          const rtlLeft = sh.safeWorkRect.value.left;
          document.documentElement.dir = 'ltr';
          sh.measure();

          sh.focusMain();
          const focusedMain = document.activeElement?.id ?? '';
          document.getElementById('top-btn').focus();
          sh.querySelector('[data-part="skip-link"]').click();
          const skipFocused = document.activeElement?.id ?? '';

          // Importing the already-loaded drivable module hits module cache (0 new requests).
          const drv = await import('${assetPrefix}ui/core/drivable.js');
          // Verify pre-sink synchronous validation + abort-before-load cleanup with 0 dispatch.js fetch.
          let preBadIdThrew = false;
          let preBadOneWayThrew = false;
          const badAc = new AbortController();
          const probeEl = document.getElementById('min-pane-b');
          try {
            drv.attachDrivable(probeEl, { kind: 'pane', commands: [{ id: 'BAD', description: 'x', door: 'read', capabilities: [], run: () => 1 }] }, { signal: badAc.signal });
          } catch (e) { preBadIdThrew = e instanceof TypeError; }
          try {
            drv.attachDrivable(probeEl, { kind: 'pane', commands: [{ id: 'probe.nuke', description: 'x', door: 'one-way', capabilities: [], run: () => 1 }] }, { signal: badAc.signal });
          } catch (e) { preBadOneWayThrew = e instanceof TypeError; }
          const preAbortAc = new AbortController();
          drv.attachDrivable(probeEl, { kind: 'pane', commands: [{ id: 'probe.ephemeral', description: 'aborted pre-flush', door: 'read', capabilities: ['ui.read'], run: () => 'ghost' }] }, { signal: preAbortAc.signal });
          preAbortAc.abort();
          if (!preBadIdThrew || !preBadOneWayThrew) {
            throw new Error('pre-sink invalid command validation failed: ' + JSON.stringify({ preBadIdThrew, preBadOneWayThrew }));
          }

          const nodes = drv.enumerateDrivables();
          const shNode = nodes.find((n) => n.kind === 'shell');
          return {
            tier,
            top: ins.top,
            start: ins.start,
            bottom: ins.bottom,
            end: ins.end,
            safeW: sr.width,
            safeH: sr.height,
            rtlLeft,
            focusedMain,
            skipFocused,
            drvRef: shNode?.ref ?? '',
            drvKind: shNode?.kind ?? '',
            drvCmds: (shNode?.commands ?? []).map((c) => typeof c === 'string' ? c : c.id),
          };
        })()`);
        assert.equal(initial.tier, 'wide');
        assert.equal(initial.top, 40);
        assert.equal(initial.start, 56);
        assert.ok(initial.bottom >= 32, `expected bottom >= 32, got ${initial.bottom}`);
        assert.equal(initial.end, 0);
        assert.equal(initial.safeW, 1440 - 56);
        assert.equal(initial.safeH, 900 - initial.top - initial.bottom);
        assert.equal(initial.rtlLeft, 0);
        assert.equal(initial.focusedMain, 'pane-a-btn');
        assert.equal(initial.skipFocused, 'pane-a-btn');
        assert.equal(initial.drvKind, 'shell');
        assert.ok(initial.drvRef.length > 0);
        assert.deepEqual(initial.drvCmds.sort(), [
          'shell.cycle_region',
          'shell.focus_main',
        ]);

        // Trusted CDP F6 / Shift+F6 region ring cycling (vk=117, Shift modifier=8).
        await pressKey(cdp, 'F6', 'F6', 117);
        const afterF6 = await cdp.eval<string>('document.activeElement?.id ?? ""');
        assert.notEqual(afterF6, 'pane-a-btn', 'F6 must advance shell region focus');
        for (const type of ['keyDown', 'keyUp'] as const) {
          await cdp.send('Input.dispatchKeyEvent', {
            type,
            key: 'F6',
            code: 'F6',
            modifiers: 8,
            windowsVirtualKeyCode: 117,
            nativeVirtualKeyCode: 117,
          });
        }
        const afterShiftF6 = await cdp.eval<string>('document.activeElement?.id ?? ""');
        assert.equal(afterShiftF6, 'pane-a-btn', 'Shift+F6 must reverse back to pane-a-btn');

        // Reflow across compact + mobile + back to wide updates tier & emits imp-safe-rect-change.
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 390,
          height: 844,
          deviceScaleFactor: 2,
          mobile: true,
        });
        const mobileTier = await cdp.eval<string>(`(() => {
          const sh = document.getElementById('min-shell');
          sh.measure();
          return sh.tier.value;
        })()`);
        assert.equal(mobileTier, 'mobile');
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 1440,
          height: 900,
          deviceScaleFactor: 1,
          mobile: false,
        });

        // STILL zero deferred imports fetched after full interactive use!
        assert.deepEqual(
          [...cdpNetRequests].sort(),
          expectedStatic,
          `interactive shell focus/reflow/enumerate triggered unexpected imports: ${JSON.stringify(cdpNetRequests)}`,
        );

        // Now invoke WebMCP `actOnDrivable` -> lazily fetches `dispatch.js` (+ `doors.js`, `key.js`),
        // flushes <imp-shell>'s pre-registered responder commands into `defaultDispatcher`, and executes.
        const acted = await cdp.eval<{
          ok1: boolean;
          focus1: string;
          ok2: boolean;
          focus2: string;
          staleCode: string;
          ephemeralGone: boolean;
          boundBeforeRemove: boolean;
          unboundAfterRemove: boolean;
        }>(`(async () => {
          const sh = document.getElementById('min-shell');
          const probeEl = document.getElementById('min-pane-b');
          document.getElementById('top-btn').focus();
          const { actOnDrivable } = await import('${assetPrefix}ui/core/drivable.js');
          const caller = { source: 'webmcp', manifest: { capabilities: ['ui.navigate'] } };
          const r1 = await actOnDrivable({ ref: ${JSON.stringify(initial.drvRef)}, command: 'shell.focus_main' }, caller);
          const focus1 = document.activeElement?.id ?? '';
          const r2 = await actOnDrivable({ ref: ${JSON.stringify(initial.drvRef)}, command: 'shell.cycle_region', args: { reverse: false } }, caller);
          const focus2 = document.activeElement?.id ?? '';
          const stale = await actOnDrivable({ ref: ${JSON.stringify(initial.drvRef)}, command: 'shell.focus_main', expectEpoch: 999999 }, caller);
          const { defaultDispatcher } = await import('${assetPrefix}ui/core/dispatch.js');
          const ephemeralGone = defaultDispatcher.resolveCommand('probe.ephemeral', probeEl) === null;
          const boundBeforeRemove = defaultDispatcher.resolveCommand('shell.focus_main', sh) !== null;
          sh.remove();
          const unboundAfterRemove = defaultDispatcher.resolveCommand('shell.focus_main', sh) === null;
          return {
            ok1: r1.ok === true && r1.value === true,
            focus1,
            ok2: r2.ok === true && r2.value === true,
            focus2,
            staleCode: stale.ok === false ? stale.code : '',
            ephemeralGone,
            boundBeforeRemove,
            unboundAfterRemove,
          };
        })()`);
        assert.equal(acted.ok1, true);
        assert.equal(acted.focus1, 'pane-a-btn');
        assert.equal(acted.ok2, true);
        assert.notEqual(acted.focus2, 'pane-a-btn');
        assert.equal(acted.staleCode, 'E_STALE_TARGET');
        assert.equal(acted.ephemeralGone, true);
        assert.equal(acted.boundBeforeRemove, true);
        assert.equal(acted.unboundAfterRemove, true);
        assert.ok(
          cdpNetRequests.includes('ui/core/dispatch.js'),
          'actOnDrivable must load ui/core/dispatch.js on demand',
        );
        for (const stillUnloaded of [
          'ui/core/layout.js',
          'ui/core/mount.js',
          'ui/core/format.js',
          'ui/core/floating.js',
        ]) {
          assert.ok(
            !cdpNetRequests.includes(stillUnloaded),
            `${stillUnloaded} must remain unloaded even after actOnDrivable`,
          );
        }
      } finally {
        recordShellNet = false;
        errorTapWs?.removeEventListener('message', onTapMsg);
        await tapCall('Network.setCacheDisabled', {cacheDisabled: false}).catch(
          () => undefined,
        );
        await tapCall('Network.disable').catch(() => undefined);
      }
      assertZeroCdpErrors('test5-shell-static-boot-network-closure');
    });
  },
);
