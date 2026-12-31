/**
 * W6 120Hz Compositor-Native Motion Gate (static + real headless Chrome CDP).
 *
 * Certifies across `@imp/theme`, `@imp/core/motion`, all 53 v2 `@imp/components`, and
 * `plugins/{workbench,swarm,models}/ui`:
 *  1. 100% compositor-only CSS transitions & `@keyframes` (`transform`, `opacity`, `clip-path`,
 *     `filter`, individual transform props, and discrete `overlay`/`display`/`visibility`),
 *     0 `transition: all`, 0 `steps()`, 0 `backdrop-filter`, 0 permanent `will-change`, and
 *     0 fixed-step JS wobble timers (`agents_pet`, `quota_pill`, `core/motion`).
 *  2. WAAPI compositor spring offload (`spring({ effects })`) on `drawer`, `sheet`, `toast`,
 *     and `nav-stack` with 0 main-thread `rAF` ticks during playback, velocity-preserving
 *     mid-flight reversal, and `will-change: ''` cleanup on settle.
 *  3. Desktop `1440×900` (`ProxyMain::BeginMainFrame` `p95 <= 8.33 ms`) and `4×`-CPU mobile
 *     `412×915` & `390×844` (ambient rendered `p95 <= 8.33 ms, p99 <= 16.67 ms`; interactive
 *     compositor-draw `p95 <= 8.33 ms, p99 <= 16.67 ms` with `<= 45%` main wakeups and raw
 *     `BeginMainFrame` commit `p50 <= 8.33 ms, p95 <= 16.67 ms`) budgets, 0
 *     non-composited animation failures (`compositeFailed` & `unsupportedProperties`), 0 per-move
 *     `<imp-plot>` `getBoundingClientRect()` reflow (with ancestor-scroll invalidation), 120 ms
 *     `<imp-button loading>` flicker suppression (`LOADING_DELAY_MS`), and 0 idle `rAF`/`Layout`/`Paint`
 *     (including `agents_pet` in `idle` & `working` moods + visible `quota_pill` + hidden `skeleton`).
 *  4. Strict `prefers-reduced-motion: reduce`, `data-motion="reduced"`, `data-motion="reduce"`,
 *     `data-motion="full"` explicit override, and gallery harness OS reduced-motion default.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

const COMPOSITED_PROPS = new Set([
  'transform', 'opacity', 'clip-path', 'filter', 'translate', 'scale', 'rotate',
  'overlay', 'display', 'visibility', 'none', 'initial', 'inherit', 'unset', 'revert', 'revert-layer',
]);
const MOTION_KEYWORDS = new Set([
  'ease', 'ease-in', 'ease-out', 'ease-in-out', 'linear', 'step-start', 'step-end',
  'allow-discrete', 'normal', 'var', 'cubic-bezier', 'steps', 'calc', 'max', 'min', 'clamp',
]);

function stripCssParens(src: string): string {
  let out = '', depth = 0;
  for (const ch of src) {
    if (ch === '(') depth++;
    else if (ch === ')') depth = Math.max(0, depth - 1);
    else if (depth === 0) out += ch;
  }
  return out;
}

function splitCssCommas(src: string): string[] {
  const parts: string[] = [];
  let cur = '', depth = 0;
  for (const ch of src) {
    if (ch === '(') depth++;
    else if (ch === ')') depth = Math.max(0, depth - 1);
    if (ch === ',' && depth === 0) { parts.push(cur); cur = ''; }
    else cur += ch;
  }
  parts.push(cur);
  return parts;
}

export function auditCompositorCss(css: string, label: string): string[] {
  const findings: string[] = [];
  const nc = css.replace(
    /\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g,
    (m) => m.startsWith('/*') ? '\n'.repeat((m.match(/\n/g) ?? []).length) : '""',
  );
  const lineAt = (idx: number): number => (nc.slice(0, idx).match(/\n/g) ?? []).length + 1;

  for (const mt of nc.matchAll(/(?<![-\w])(transition(?:-property)?)\s*:\s*([^;{}]+)/g)) {
    const kind = mt[1]!, val = mt[2]!.trim(), ln = lineAt(mt.index ?? 0);
    for (const clause of splitCssCommas(val)) {
      const toks = (stripCssParens(clause).match(/(?<![0-9.\w-])(?:--[\w-]+|[A-Za-z][\w-]*)/g) ?? [])
        .filter((t) => !MOTION_KEYWORDS.has(t.toLowerCase()));
      if (kind === 'transition' && toks.length === 0 && clause.trim() !== '') {
        findings.push(`${label}:${ln}: implicit transition: all`);
        continue;
      }
      for (const prop of kind === 'transition-property' ? toks : toks.slice(0, 1)) {
        const pl = prop.toLowerCase();
        if (kind === 'transition-property' && pl === 'none') {
          findings.push(`${label}:${ln}: dead transition-property: none`);
        } else if (!COMPOSITED_PROPS.has(pl)) {
          findings.push(`${label}:${ln}: non-composited ${kind}: ${prop}`);
        }
      }
    }
  }
  for (const msc of nc.matchAll(/@scope\s*\([^)]*\)(?:\s*to\s*\([^)]*\))?\s*\{/g)) {
    const start = (msc.index ?? 0) + msc[0].length;
    let si = start, sd = 1;
    while (si < nc.length && sd > 0) {
      if (nc[si] === '{') sd++;
      else if (nc[si] === '}') sd--;
      si++;
    }
    const body = nc.slice(start, si - 1), baseLn = lineAt(start);
    for (const mr of body.matchAll(/([^{};]+)\{/g)) {
      const sg = mr[1]!.trim();
      if (sg.startsWith('@')) continue;
      for (const sel of splitCssCommas(sg)) {
        const s = sel.trim();
        if (/(?:^|[\s>+~])(?::root|html)(?![-\w])/.test(s) && !s.includes(':scope') && !s.includes('&')) {
          const rln = baseLn + (body.slice(0, mr.index ?? 0).match(/\n/g) ?? []).length;
          findings.push(`${label}:${rln}: dead @scope ancestor selector: ${s}`);
        }
      }
    }
  }
  for (const mk of nc.matchAll(/@keyframes\s+([\w-]+)\s*\{((?:[^{}]|\{[^{}]*\})*)\}/g)) {
    const name = mk[1]!, body = mk[2]!, ln = lineAt(mk.index ?? 0);
    for (const frame of body.matchAll(/\{([^{}]*)\}/g)) {
      for (const decl of frame[1]!.split(';')) {
        const colon = decl.indexOf(':');
        if (colon < 0) continue;
        const kp = decl.slice(0, colon).trim().toLowerCase();
        if (kp && !COMPOSITED_PROPS.has(kp)) {
          findings.push(`${label}:${ln}: @keyframes ${name} animates non-composited ${kp}`);
        }
      }
    }
  }
  for (const ms of nc.matchAll(/(?<![-\w])steps\s*\(/g)) {
    findings.push(`${label}:${lineAt(ms.index ?? 0)}: quantized steps() timing function`);
  }
  // Narrow exception: native iOS edge-to-edge topbar/bottombar frosted chrome only,
  // gated on @supports + html[data-imp-host='ios'] #pane-{topbar,bottombar} +
  // prefers-reduced-transparency: reduce fallback resetting backdrop-filter: none.
  const bfCss = css.replace(
    /\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g,
    (m) => m.startsWith('/*')
      ? '\n'.repeat((m.match(/\n/g) ?? []).length)
      : (m === "'ios'" || m === '"ios"' ? "'ios'" : '""'),
  );
  const iosGlassSel =
    label === 'packages/workbench/ui/topbar.css'
      ? "html[data-imp-host='ios'] #pane-topbar"
      : label === 'packages/workbench/ui/bottombar.css'
        ? "html[data-imp-host='ios'] #pane-bottombar"
        : null;
  const allowedBfSpans: Array<[number, number]> = [];
  if (iosGlassSel) {
    const esc = iosGlassSel.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const rtRe = new RegExp(
      `@media\\s+[^{]*prefers-reduced-transparency\\s*:\\s*reduce[^{]*\\{\\s*${esc}\\s*\\{[^}]*(?<![-\\w])backdrop-filter\\s*:\\s*none\\b`,
    );
    if (rtRe.test(bfCss)) {
      const supRe = new RegExp(
        `@supports\\s*\\([^{]*backdrop-filter\\s*:\\s*blur\\([^)]+\\)[^{]*\\)\\s*\\{\\s*${esc}\\s*\\{[^{}]*\\}\\s*\\}`,
        'g',
      );
      for (const m of bfCss.matchAll(supRe)) {
        const s = m.index ?? 0;
        allowedBfSpans.push([s, s + m[0].length]);
      }
    }
  }
  for (const mb of bfCss.matchAll(/(?<![-\w])(?:-webkit-)?backdrop-filter\s*:(?!\s*none\b)/g)) {
    const idx = mb.index ?? 0;
    if (allowedBfSpans.some(([s, e]) => idx >= s && idx < e)) continue;
    const ln = (bfCss.slice(0, idx).match(/\n/g) ?? []).length + 1;
    findings.push(`${label}:${ln}: non-composited backdrop-filter`);
  }
  return findings;
}

function listV2CssFiles(): string[] {
  const dirs = ['clients/web/theme', 'clients/web/theme/themes', 'clients/web/components', 'clients/web/gallery'];
  if (existsSync(join(REPO_DIR, 'agent', 'ui'))) dirs.push('agent/ui');
  const pluginsRoot = join(REPO_DIR, 'packages');
  if (existsSync(pluginsRoot)) {
    for (const plug of readdirSync(pluginsRoot).sort()) {
      if (existsSync(join(pluginsRoot, plug, 'ui'))) dirs.push(`packages/${plug}/ui`);
    }
  }
  const out: string[] = [];
  for (const rel of dirs) {
    const abs = join(REPO_DIR, rel);
    if (!existsSync(abs)) continue;
    for (const name of readdirSync(abs).sort()) {
      if (name.endsWith('.css')) out.push(`${rel}/${name}`);
    }
  }
  return out;
}

describe('W6 120Hz static compositor-only, will-change, timer & reduced-motion gates', () => {
  it('enforces 100% GPU-composited transitions & @keyframes across all v2 theme, component & plugin CSS', () => {
    const files = listV2CssFiles();
    assert.ok(files.length >= 65, `expected >= 65 v2 CSS files, got ${files.length}`);
    const findings: string[] = [];
    for (const rel of files) {
      const css = readFileSync(join(REPO_DIR, rel), 'utf8');
      findings.push(...auditCompositorCss(css, rel));
      // Permanent will-change is banned; only transient `[data-animating]`/`[data-dragging]` selectors may opt in.
      const nc = css.replace(/\/\*[\s\S]*?\*\//g, '');
      for (const m of nc.matchAll(/([^{}]+)\{[^{}]*will-change\s*:\s*([^;{}]+)/g)) {
        const sel = m[1]!.trim(), wv = m[2]!.trim().toLowerCase();
        if (wv === 'auto' || wv === 'initial' || wv === 'unset') continue;
        assert.match(sel, /data-(?:animating|dragging|swiping)|data-nav-state=['"]exiting['"]/, `${rel}: unscoped will-change (${wv}) on ${sel}`);
      }
      // Dead `transition-property: none` leftovers are banned.
      assert.doesNotMatch(nc, /(?<![-\w])transition-property\s*:\s*none\b/, `${rel}: dead transition-property: none`);
      // Every stylesheet defining @keyframes must guard both OS prefers-reduced-motion and data-motion="reduced".
      if (/@keyframes\s+/.test(nc)) {
        assert.match(nc, /prefers-reduced-motion:\s*reduce/, `${rel}: @keyframes missing prefers-reduced-motion guard`);
        assert.match(nc, /data-motion=['"]reduced['"]/, `${rel}: @keyframes missing data-motion="reduced" guard`);
      }
    }
    assert.deepEqual(findings, []);
  });

  it('rejects layout/paint transitions, transition: all, steps(), backdrop-filter, and non-composited @keyframes', () => {
    const badSamples = [
      ['a { transition: all 120ms ease; }', 'transition: all'],
      ['a { transition: 150ms ease; }', 'implicit transition: all'],
      ['a { transition: var(--imp-duration-fast) var(--imp-ease-standard); }', 'implicit transition: all'],
      ['a { transition-property: none; }', 'dead transition-property: none'],
      ['@scope (imp-dialog) { :root[data-motion="reduced"] .s { transition: none; } }', 'dead @scope ancestor selector'],
      ['a { transition: width var(--imp-duration-fast) var(--imp-ease-standard); }', 'transition: width'],
      ['a { transition: 120ms ease background-color; }', 'transition: background-color'],
      ['a { transition-property: transform, box-shadow; }', 'transition-property: box-shadow'],
      ['a { transition-property: grid-template-rows; }', 'transition-property: grid-template-rows'],
      ['a { transition: --_angle 200ms ease; }', 'transition: --_angle'],
      ['a { transition: transform 120ms cubic-bezier(0.2, max(0, 0.8), 0.2, 1), border-color 80ms ease; }', 'transition: border-color'],
      ['@keyframes k { from { background-position: 0 0; } to { background-position: 100% 0; } }', 'background-position'],
      ['@keyframes k { to { stroke-dashoffset: -12; } }', 'stroke-dashoffset'],
      ['a { animation: spin 1s steps(8) infinite; }', 'steps()'],
      ['a { backdrop-filter: blur(8px); }', 'backdrop-filter'],
      ["@supports (backdrop-filter: blur(1px)) { html[data-imp-host='ios'] .card { backdrop-filter: blur(8px); } }", 'backdrop-filter'],
    ] as const;
    for (const [css, needle] of badSamples) {
      const got = auditCompositorCss(css, 'bad.css');
      assert.ok(got.some((f) => f.includes(needle)), `expected ${needle} rejection, got ${JSON.stringify(got)}`);
    }
    // Even inside topbar.css, missing @supports, missing reduced-transparency fallback, or wrong selector fails.
    for (const badIos of [
      "html[data-imp-host='ios'] #pane-topbar { backdrop-filter: blur(12px); }",
      "@supports (backdrop-filter: blur(1px)) { html[data-imp-host='ios'] #pane-topbar { backdrop-filter: blur(12px); } }",
      "@supports (backdrop-filter: blur(1px)) { html[data-imp-host='ios'] .card { backdrop-filter: blur(12px); } }\n" +
        "@media (prefers-reduced-transparency: reduce) { html[data-imp-host='ios'] #pane-topbar { backdrop-filter: none; } }",
      "@supports (backdrop-filter: blur(1px)) { html[data-imp-host='android'] #pane-topbar { backdrop-filter: blur(12px); } }\n" +
        "@media (prefers-reduced-transparency: reduce) { html[data-imp-host='ios'] #pane-topbar { backdrop-filter: none; } }",
    ]) {
      const got = auditCompositorCss(badIos, 'packages/workbench/ui/topbar.css');
      assert.ok(got.some((f) => f.includes('backdrop-filter')), `expected iOS glass guard rejection, got ${JSON.stringify(got)}`);
    }
    assert.deepEqual(
      auditCompositorCss(
        'a { transition: transform var(--imp-duration-fast) var(--imp-ease-spring), opacity var(--imp-duration-fade); }\n' +
        '@keyframes ok { from { opacity: 0; transform: translate3d(0, 4px, 0); } to { opacity: 1; transform: none; } }',
        'ok.css',
      ),
      [],
    );
    const doctor = readFileSync(join(REPO_DIR, 'tools/verify/doctor.sh'), 'utf8');
    assert.match(doctor, /# 10d-motion: 120Hz compositor-only CSS contract/);
  });

  it('keeps ambient & data widgets free of fixed-fps JS wobble loops and reduced-motion token rules complete', () => {
    const pet = readFileSync(join(REPO_DIR, 'packages/swarm/ui/agents_pet.ts'), 'utf8');
    assert.doesNotMatch(pet, /requestAnimationFrame/, 'agents_pet.ts must not run a JS rAF wobble loop');
    assert.match(pet, /swarm-cat-bob/, 'agents_pet.ts renders compositor bob layer');
    const tokens = readFileSync(join(REPO_DIR, 'clients/web/theme/tokens.css'), 'utf8');
    assert.match(tokens, /html:is\(\[data-motion='reduce'\],\s*\[data-motion='reduced'\]\)/);
    const petCss = readFileSync(join(REPO_DIR, 'packages/swarm/ui/agents_pet.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(petCss, /!important/, 'agents_pet.css must layer stop rules cleanly without !important');
    const pill = readFileSync(join(REPO_DIR, 'packages/models/ui/quota_pill.ts'), 'utf8');
    const dialHelpers = readFileSync(join(REPO_DIR, 'clients/web/components/dial_helpers.ts'), 'utf8');
    assert.match(pill, /createDialStage/, 'quota_pill uses shared static radial arc dial stage');
    assert.match(pill, /syncDialStage/, 'quota_pill updates radial arc dial in place via syncDialStage');
    assert.doesNotMatch(pill, /dial-needle-layer|dial-hub-layer/, 'removed dial needle/hub layers must not return to quota_pill');
    assert.doesNotMatch(dialHelpers, /dial-needle-layer|dial-hub-layer|requestAnimationFrame|animate\(/, 'dial_helpers stays static without rAF or removed needle/hub layers');
    assert.doesNotMatch(pill, /computeSmoothedNeedle|requestAnimationFrame/);
    assert.doesNotMatch(pet, /buildCatPetSvg/, 'dead duplicate buildCatPetSvg removed');
    const feedCss = readFileSync(join(REPO_DIR, 'clients/web/components/feed.css'), 'utf8');
    assert.doesNotMatch(feedCss, /imp-feed-enter/, 'feed.css must not ship dead per-row entrance keyframes');
  });

  it('binds summarizeTrace to the marked (pid, tid), scores per-frame BeginMainFrame (undiluted), and flags compositeFailed', () => {
    const events: TraceEvent[] = [
      { ph: 'M', name: 'thread_name', pid: 100, tid: 1, args: { name: 'CrRendererMain' } },
      { ph: 'M', name: 'thread_name', pid: 100, tid: 2, args: { name: 'Compositor' } },
      // Idle spare renderer registered AFTER active page with different pid + same/later tid.
      { ph: 'M', name: 'thread_name', pid: 200, tid: 9, args: { name: 'CrRendererMain' } },
      { ph: 'M', name: 'thread_name', pid: 200, tid: 2, args: { name: 'Compositor' } },
      { ph: 'I', name: 'w6-trace-mark-1', pid: 100, tid: 1 },
      { ph: 'X', name: 'ProxyMain::BeginMainFrame', pid: 100, tid: 1, ts: 1000, dur: 20_000 },
      { ph: 'X', name: 'ProxyImpl::ScheduledActionDraw', pid: 100, tid: 2, ts: 1200, dur: 450 },
      { ph: 'X', name: 'ProxyImpl::ScheduledActionDraw', pid: 100, tid: 2, ts: 9500, dur: 380 },
      // 40 tiny 0.1ms Paint sub-slices must NOT dilute the 20ms BeginMainFrame p95!
      ...Array.from({ length: 40 }, () => ({ ph: 'X', name: 'Paint', pid: 100, tid: 1, dur: 100 })),
      // Spare renderer frame & compositor draw must be ignored (even with colliding tid=2).
      { ph: 'X', name: 'ProxyMain::BeginMainFrame', pid: 200, tid: 9, ts: 2000, dur: 500 },
      { ph: 'X', name: 'ProxyImpl::ScheduledActionDraw', pid: 200, tid: 2, ts: 2100, dur: 99_000 },
      // Non-composited failure with empty unsupportedProperties (e.g. SVGChild / invalid state).
      { ph: 'I', name: 'Animation', pid: 100, tid: 1, args: { data: { compositeFailed: 8192, unsupportedProperties: [] } } },
      // Benign kAnimationHasNoVisibleChange (1 << 17) alone is separated from real failures.
      { ph: 'I', name: 'Animation', pid: 100, tid: 1, args: { data: { compositeFailed: 1 << 17 } } },
    ];
    const s = summarizeTrace(events, 'w6-trace-mark-1');
    assert.equal(s.mainMatched, true);
    assert.equal(s.frameCount, 1);
    assert.equal(s.frameP95Ms, 20);
    assert.equal(s.implDrawCount, 2);
    assert.equal(s.implDrawP95Ms, 0.45);
    assert.equal(s.renderedCount, 2);
    assert.equal(s.renderedP95Ms, 20);
    assert.equal(s.paints, 40);
    assert.deepEqual(s.compositeFailedMasks, [8192]);
  });
});

function findChrome(): string | null {
  for (const c of [
    process.env['IMP_CHROME_BIN'], process.env['CHROME_BIN'],
    '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable', '/usr/bin/chromium', '/usr/bin/chromium-browser',
  ]) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const ALL_COMPONENTS = [
  'button', 'switch', 'checkbox', 'chip', 'section', 'tabs', 'nav_stack',
  'dialog', 'sheet', 'drawer', 'popover', 'menu', 'select', 'tooltip', 'toast',
  'meter', 'progress', 'spinner', 'skeleton', 'plot', 'badge', 'icon',
  'omnibox', 'message', 'composer', 'feed', 'list', 'row',
] as const;

const PAGE_HTML = `<!doctype html>
<html lang="en" data-theme="default">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>W6 120Hz Motion Certification</title>
<script type="importmap">
{
  "imports": {
    "@imp/theme": "/ui/theme/index.js",
    "@imp/core/": "/ui/core/",
    "@imp/components/": "/ui/components/"
  }
}
</script>
<link rel="stylesheet" href="/ui/theme/index.css">
${ALL_COMPONENTS.map((n) => `<link rel="stylesheet" href="/ui/components/${n}.css">`).join('\n')}
<link rel="stylesheet" href="/packages/swarm/ui/agents_pet.css">
<link rel="stylesheet" href="/packages/swarm/ui/thread.css">
<link rel="stylesheet" href="/packages/models/ui/quota.css">
<style>
  html, body { inline-size: 100%; block-size: 100%; margin: 0; padding: 0; overflow: hidden; }
  #stage { position: relative; inline-size: 100%; block-size: 100%; padding: 16px; box-sizing: border-box; }
</style>
</head>
<body><main id="stage" data-safe-work-rect></main></body>
</html>`;

function resolveStatic(urlPath: string): { body: Buffer | string; mime: string } | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === '/' || clean === '/index.html') return { body: PAGE_HTML, mime: MIME['.html']! };
  if (clean === '/favicon.ico') return { body: '', mime: 'image/x-icon' };
  const rel = clean.replace(/^\/+/, '');
  if (rel.includes('..')) return null;
  if (rel.startsWith('ui/gallery/') && rel.endsWith('.js')) {
    const modKey = rel.slice('ui/gallery/'.length);
    const devMods = JSON.parse(readFileSync(join(REPO_DIR, 'clients/web/gallery/dist/dev_modules.json'), 'utf8')) as Record<string, string>;
    if (typeof devMods[modKey] === 'string') return { body: devMods[modKey]!, mime: MIME['.js']! };
  }
  const diskRel = rel.startsWith('ui/') ? `clients/web/${rel.slice(3)}` : rel;
  const candidates = [join(REPO_DIR, diskRel)];
  if (diskRel.endsWith('.js') && !diskRel.includes('/dist/')) {
    const idx = diskRel.lastIndexOf('/');
    if (idx > 0) candidates.unshift(join(REPO_DIR, diskRel.slice(0, idx), 'dist', diskRel.slice(idx + 1)));
  }
  if (!extname(diskRel)) {
    candidates.unshift(join(REPO_DIR, `${diskRel}.js`));
    const idx = diskRel.lastIndexOf('/');
    if (idx > 0) candidates.unshift(join(REPO_DIR, diskRel.slice(0, idx), 'dist', `${diskRel.slice(idx + 1)}.js`));
  }
  for (const abs of candidates) {
    if (existsSync(abs) && abs.startsWith(REPO_DIR)) {
      const ext = extname(abs) || '.js';
      if (ext === '.js') {
        const rewritten = readFileSync(abs, 'utf8').replace(
          /((?:from|import)\s+['"])(\.\.?\/[^'"]+?)(['"])|(import\(\s*['"])(\.\.?\/[^'"]+?)(['"]\s*\))/g,
          (m, a, b, c, d, e, f) => {
            const sp = (b ?? e) as string;
            if (/\.(?:js|css|json)$/.test(sp)) return m;
            return b ? `${a}${sp}.js${c}` : `${d}${sp}.js${f}`;
          },
        );
        return { body: rewritten, mime: MIME['.js']! };
      }
      return { body: readFileSync(abs), mime: MIME[ext] ?? 'application/octet-stream' };
    }
  }
  return null;
}

interface TraceEvent {
  readonly ph?: string;
  readonly name?: string;
  readonly pid?: number;
  readonly tid?: number;
  readonly ts?: number;
  readonly dur?: number;
  readonly args?: Record<string, unknown>;
}

class CdpClient {
  private nextId = 1;
  private pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  private traceChunks: TraceEvent[] = [];
  private traceDone: (() => void) | null = null;
  private readonly ws: WebSocket;
  readonly errors: string[] = [];

  constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number; method?: string; params?: Record<string, unknown>; result?: unknown; error?: { message?: string };
      };
      if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        this.errors.push(JSON.stringify(msg.params['args']));
      } else if (msg.method === 'Runtime.exceptionThrown') {
        this.errors.push(JSON.stringify(msg.params));
      } else if (msg.method === 'Tracing.dataCollected') {
        const vals = msg.params?.['value'];
        if (Array.isArray(vals)) this.traceChunks.push(...(vals as TraceEvent[]));
      } else if (msg.method === 'Tracing.tracingComplete') {
        const fn = this.traceDone; this.traceDone = null; fn?.();
      }
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        if (msg.error) p.reject(new Error(msg.error.message ?? 'CDP error'));
        else p.resolve(msg.result);
      }
    });
  }

  static async connect(url: string): Promise<CdpClient> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', (e) => rej(new Error(String(e))), { once: true });
    });
    return new CdpClient(ws);
  }

  send<T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(body: string): Promise<T> {
    const res = await this.send<{
      result?: { value?: T }; exceptionDetails?: { text?: string; exception?: { description?: string } };
    }>('Runtime.evaluate', { expression: `(async () => {\n${body}\n})()`, awaitPromise: true, returnByValue: true });
    if (res.exceptionDetails) throw new Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text ?? 'eval error');
    return res.result?.value as T;
  }

  private traceSeq = 0;

  async trace<T>(run: () => Promise<T>): Promise<{ value: T; summary: TraceSummary }> {
    this.traceChunks = [];
    const mark = `w6-trace-mark-${++this.traceSeq}`;
    await this.send('Tracing.start', {
      categories: 'devtools.timeline,blink.animations,blink.user_timing,disabled-by-default-devtools.timeline,cc,benchmark',
      transferMode: 'ReportEvents',
    });
    await this.eval(`performance.mark(${JSON.stringify(mark)});`);
    const value = await run();
    const done = new Promise<void>((res) => { this.traceDone = res; });
    await this.send('Tracing.end');
    await done;
    return { value, summary: summarizeTrace(this.traceChunks, mark) };
  }

  close(): void { try { this.ws.close(); } catch { /* noop */ } }
}

/** Chromium `CompositorAnimations::kAnimationHasNoVisibleChange` (`1 << 17`; benign clipped/zero-delta no-op). */
const COMPOSITE_NO_VISIBLE_CHANGE = 1 << 17;

interface TraceSummary {
  readonly mainMatched: boolean;
  readonly unsupportedProps: string[];
  readonly compositeFailedMasks: number[];
  readonly layouts: number;
  readonly paints: number;
  readonly rafs: number;
  /** Raw `ProxyMain::BeginMainFrame` frames on the active `(mainPid, mainTid)` (zero sub-slice dilution). */
  readonly frameCount: number;
  readonly frameP50Ms: number;
  readonly frameP95Ms: number;
  readonly frameP99Ms: number;
  readonly frameMaxMs: number;
  /** Compositor-thread `ProxyImpl::ScheduledActionDraw` frames on the same renderer `mainPid`. */
  readonly implDrawCount: number;
  readonly implDrawP95Ms: number;
  readonly implDrawP99Ms: number;
  /**
   * Combined per-rendered-frame budget across every compositor draw (`max(draw.dur, sum(paired BeginMainFrame.dur))`
   * when main committed, or `draw.dur` on pure compositor-only frames; any uncommitted `BeginMainFrame` is also retained).
   */
  readonly renderedCount: number;
  readonly renderedP95Ms: number;
  readonly renderedP99Ms: number;
  readonly slowFrames: readonly string[];
}

function percentile(sorted: readonly number[], p: number): number {
  if (!sorted.length) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return Math.round(sorted[idx]! * 100) / 100;
}

function summarizeTrace(events: readonly TraceEvent[], markName?: string): TraceSummary {
  let mainPid: number | null = null, mainTid: number | null = null;
  if (markName) {
    for (const e of events) {
      if (e.name === markName && e.pid !== undefined && e.tid !== undefined) {
        mainPid = e.pid; mainTid = e.tid; break;
      }
    }
  }
  if (!markName && (mainPid === null || mainTid === null)) {
    for (const e of events) {
      if (e.name === 'thread_name' && (e.args as { name?: string } | undefined)?.name === 'CrRendererMain') {
        mainPid = e.pid ?? null; mainTid = e.tid ?? null; break;
      }
    }
  }
  let implTid: number | null = null;
  if (mainPid !== null) {
    for (const e of events) {
      if (e.pid === mainPid && e.name === 'thread_name' && (e.args as { name?: string } | undefined)?.name === 'Compositor') {
        implTid = e.tid ?? null; break;
      }
    }
  }
  const onMain = (e: TraceEvent): boolean => mainPid !== null && mainTid !== null && e.pid === mainPid && e.tid === mainTid;
  const onImpl = (e: TraceEvent): boolean => mainPid !== null && implTid !== null && e.pid === mainPid && e.tid === implTid;
  const unsupported = new Set<string>();
  const failedMasks = new Set<number>();
  let layouts = 0, paints = 0, rafs = 0;
  const allBmfs: { ts: number; dur: number }[] = [];
  const allDraws: { ts: number; dur: number }[] = [];
  const rawSubs: { ts: number; dur: number; name: string }[] = [];
  for (const e of events) {
    if ((e.name === 'TrackerValidation' || e.name === 'Animation') && (mainPid === null || e.pid === mainPid)) {
      const data = (e.args?.['data'] ?? e.args) as { unsupportedProperties?: string[]; compositeFailed?: number } | undefined;
      for (const p of data?.unsupportedProperties ?? []) if (p) unsupported.add(p);
      const cf = typeof data?.compositeFailed === 'number' ? (data.compositeFailed & ~COMPOSITE_NO_VISIBLE_CHANGE) : 0;
      if (cf !== 0) failedMasks.add(cf);
    }
    if (e.ph !== 'X') continue;
    const ts = (e as { ts?: number }).ts ?? 0, dur = e.dur ?? 0;
    if (onImpl(e) && e.name === 'ProxyImpl::ScheduledActionDraw') { allDraws.push({ ts, dur }); continue; }
    if (!onMain(e)) continue;
    if (e.name === 'ProxyMain::BeginMainFrame') allBmfs.push({ ts, dur });
    else {
      if (e.name === 'Layout') layouts++;
      else if (e.name === 'Paint') paints++;
      else if (e.name === 'FireAnimationFrame') rafs++;
      if (dur > 500 && e.name) rawSubs.push({ ts, dur, name: e.name });
    }
  }
  allBmfs.sort((a, b) => a.ts - b.ts);
  allDraws.sort((a, b) => a.ts - b.ts);
  const frameDurs = allBmfs.map((b) => b.dur / 1000).sort((a, b) => a - b);
  const drawDurs = allDraws.map((d) => d.dur / 1000).sort((a, b) => a - b);
  // Pair each BeginMainFrame with the first compositor draw at/after b.ts. Since CrRendererMain and Compositor
  // run in parallel, a rendered frame's bottleneck is max(draw.dur, sum(paired bmf.dur)); any trailing unpaired
  // BeginMainFrame is retained verbatim so heavy main-thread frames can never vanish.
  const bmfPerDrawUs = new Array<number>(allDraws.length).fill(0);
  const extraBmfUs: number[] = [];
  let di = 0;
  for (const b of allBmfs) {
    while (di < allDraws.length && allDraws[di]!.ts < b.ts) di++;
    if (di < allDraws.length) bmfPerDrawUs[di] = bmfPerDrawUs[di]! + b.dur;
    else extraBmfUs.push(b.dur);
  }
  const renderedDurs = [
    ...allDraws.map((d, i) => Math.max(d.dur, bmfPerDrawUs[i]!)),
    ...extraBmfUs,
  ].map((u) => u / 1000).sort((a, b) => a - b);
  const slowFrames = allBmfs.filter((b) => b.dur > 8330).sort((a, b) => b.dur - a.dur).slice(0, 5).map((b) => {
    const kids = rawSubs.filter((s) => s.ts >= b.ts && s.ts + s.dur <= b.ts + b.dur)
      .sort((a, c) => c.dur - a.dur).slice(0, 3).map((s) => `${s.name}:${(s.dur / 1000).toFixed(1)}`).join(',');
    return `${(b.dur / 1000).toFixed(2)}ms(${kids})`;
  });
  return {
    mainMatched: mainPid !== null && mainTid !== null,
    unsupportedProps: [...unsupported].sort(),
    compositeFailedMasks: [...failedMasks].sort((a, b) => a - b),
    layouts, paints, rafs,
    frameCount: frameDurs.length,
    frameP50Ms: percentile(frameDurs, 50),
    frameP95Ms: percentile(frameDurs, 95),
    frameP99Ms: percentile(frameDurs, 99),
    frameMaxMs: frameDurs.length ? Math.round(frameDurs[frameDurs.length - 1]! * 100) / 100 : 0,
    implDrawCount: drawDurs.length,
    implDrawP95Ms: percentile(drawDurs, 95),
    implDrawP99Ms: percentile(drawDurs, 99),
    renderedCount: renderedDurs.length,
    renderedP95Ms: percentile(renderedDurs, 95),
    renderedP99Ms: percentile(renderedDurs, 99),
    slowFrames,
  };
}

describe('W6 120Hz real headless Chrome CDP compositor, 4x-CPU mobile & reduced-motion gate', () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let userDataDir: string | null = null;
  let baseUrl = '';

  before(async () => {
    const chromeBin = findChrome();
    if (!chromeBin) {
      if (REQUIRE_CDP) assert.fail('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary found');
      return;
    }
    server = createServer((req, res) => {
      const hit = resolveStatic(req.url ?? '/');
      if (!hit) { res.writeHead(404); res.end('not found'); return; }
      res.writeHead(200, { 'Content-Type': hit.mime, 'Cache-Control': 'no-store' });
      res.end(hit.body);
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', res));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    const tmpRoot = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || process.env['TMPDIR'] || tmpdir();
    mkdirSync(tmpRoot, { recursive: true });
    userDataDir = mkdtempSync(join(tmpRoot, 'imp-w6-motion-'));
    chrome = spawn(chromeBin, [
      '--headless=new', '--no-sandbox', '--disable-gpu-sandbox', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
      `--user-data-dir=${userDataDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const tm = setTimeout(() => rej(new Error('Chrome DevTools startup timeout')), 15_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m) { clearTimeout(tm); res(m[1]!); }
      });
      chrome!.once('exit', (code) => { clearTimeout(tm); rej(new Error(`Chrome exited (${code})`)); });
    });
    const hostPort = new URL(browserWs).host;
    const targets = (await (await fetch(`http://${hostPort}/json/list`)).json()) as { type: string; webSocketDebuggerUrl: string }[];
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'expected page target');
    cdp = await CdpClient.connect(page.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Animation.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await cdp.eval(`
      await Promise.all([
        ${ALL_COMPONENTS.map((n) => `import('/ui/components/${n}.js')`).join(',\n        ')},
        import('/packages/swarm/ui/agents_pet.js'),
        import('/packages/models/ui/quota_pill.js'),
      ]);
      const { createSwarmAgentsPetFactory } = await import('/packages/swarm/ui/agents_pet.js');
      const { signal } = await import('/ui/core/reactive.js');
      window.__mountPet = (parent, state = 'working') => {
        const ac = new AbortController();
        const host = document.createElement('div');
        parent.appendChild(host);
        const mkCell = (init) => {
          const s = signal(init);
          return { get value() { return s.value; }, set value(v) { s.value = v; }, peek: () => s.peek(), get: () => s.peek(), set: (v) => { s.value = v; }, subscribe: () => () => {} };
        };
        const cells = new Map();
        const ctx = {
          signal: ac.signal,
          params: mkCell({}),
          state: { local: (_s, k, d) => { if (!cells.has(k)) cells.set(k, mkCell(d)); return cells.get(k); } },
          commands: { dispatch: async () => ({ ok: true }) },
          registerCommand: () => () => {},
          registerDrivable: () => () => {},
        };
        createSwarmAgentsPetFactory()(host, ctx);
        const el = host.querySelector('.swarm-agents-pet-btn') || host;
        const setMood = (mood, tone = 'warn') => {
          el.dataset.quiet = 'false';
          el.dataset.mood = mood;
          el.dataset.tone = tone;
        };
        setMood(state);
        return { host, el, setMood, dispose: () => { ac.abort(); host.remove(); } };
      };
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  });

  after(async () => {
    const errs = cdp?.errors ?? [];
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      chrome.kill('SIGTERM');
      await new Promise<void>((res) => {
        const t = setTimeout(() => { try { chrome?.kill('SIGKILL'); } catch { /* noop */ } res(); }, 3000);
        chrome!.once('exit', () => { clearTimeout(t); res(); });
      });
    }
    if (server) await new Promise<void>((res) => server!.close(() => res()));
    if (userDataDir) {
      try { rmSync(userDataDir, { recursive: true, force: true, maxRetries: 8, retryDelay: 80 }); } catch { /* chrome singleton cleanup race */ }
    }
    assert.deepEqual(errs, [], `expected zero console/page errors, saw ${JSON.stringify(errs)}`);
  });

  it('offloads drawer, sheet, toast & nav-stack springs to WAAPI compositor (0 rAF loop, smooth reversal, clean will-change)', async (t) => {
    if (!cdp) { t.skip('Chrome unavailable'); return; }
    const { value, summary } = await cdp.trace(() => cdp!.eval<{
      drawerWaapi: number; drawerSettled: boolean; sheetWaapi: number; sheetDetent: number; sheetSettled: boolean;
      navWaapi: number; navDepth: number; toastClosed: boolean; willChangeLeaks: number; transitionAll: number;
      interruptedClean: boolean;
    }>(`
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));

      const drw = document.createElement('imp-drawer');
      drw.title = 'Inspector'; drw.textContent = 'Body'; stage.appendChild(drw);
      drw.show();
      const drawerWaapi = drw.getAnimations().filter((a) => a.playState === 'running').length;
      await wait(60); drw.close(); await wait(50); drw.show(); // rapid mid-flight reversal
      await wait(460);
      const midOpen = drw.open && !drw.inert && !drw.hidden && drw.style.willChange === '';
      drw.close(); await wait(460);
      const drawerSettled = midOpen && !drw.open && drw.hidden && drw.style.willChange === '';

      const sh = document.createElement('imp-sheet');
      sh.title = 'Sheet'; sh.detents = [0.5, 0.9]; sh.activeDetent = 0.5;
      stage.appendChild(sh);
      sh.show();
      const sheetWaapi = sh.getAnimations().filter((a) => a.playState === 'running').length;
      await wait(460);
      const sheetDetent = sh.snapTo(0.9);
      await wait(60); sh.close(); await wait(460);
      const sheetSettled = !sh.open && sh.hidden && sh.style.willChange === '';

      const nav = document.createElement('imp-nav-stack');
      nav.style.cssText = 'inline-size:360px;block-size:220px;';
      const v1 = document.createElement('section'); v1.textContent = 'Root';
      const v2 = document.createElement('section'); v2.textContent = 'Detail';
      nav.stack = [{ id: 'a', view: v1 }]; stage.appendChild(nav);
      nav.stack = [{ id: 'a', view: v1 }, { id: 'b', view: v2 }];
      const navWaapi = v2.getAnimations().filter((a) => a.playState === 'running').length;
      await wait(60); nav.stack = [{ id: 'a', view: v1 }]; await wait(280);
      const navDepth = nav.stack.length;

      const { toast } = await import('/ui/components/toast.js');
      const handle = toast({ message: 'Saved', tone: 'ok', duration: 4000 });
      await wait(60);
      const toastEl = document.querySelector('imp-toast');
      let toastSwipeWaapi = 0;
      let toastUpSwipeWaapi = 0;
      if (toastEl) {
        const tr = toastEl.getBoundingClientRect();
        toastEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0, pointerId: 1, clientX: tr.left + 20, clientY: tr.top + 10 }));
        toastEl.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, button: 0, pointerId: 1, clientX: tr.left + 56, clientY: tr.top + 10 }));
        toastEl.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, button: 0, pointerId: 1, clientX: tr.left + 56, clientY: tr.top + 10 }));
        toastSwipeWaapi = toastEl.getAnimations().filter((a) => a.playState === 'running').length;
      }
      await wait(160);
      if (toastEl) {
        const tr = toastEl.getBoundingClientRect();
        toastEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0, pointerId: 2, clientX: tr.left + 24, clientY: tr.top + 28 }));
        toastEl.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, button: 0, pointerId: 2, clientX: tr.left + 24, clientY: tr.top + 8 }));
        toastEl.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, button: 0, pointerId: 2, clientX: tr.left + 24, clientY: tr.top - 52 }));
        toastUpSwipeWaapi = toastEl.getAnimations().filter((a) => a.playState === 'running').length;
      }
      await wait(240); handle.dismiss(); await wait(220);
      const toastClosed = toastSwipeWaapi >= 1 && toastUpSwipeWaapi >= 1 && !document.querySelector('imp-toast');

      // Dialog + popover + menu + select rapid interrupt hygiene
      const dlg = document.createElement('imp-dialog'); dlg.title = 'Modal'; stage.appendChild(dlg);
      dlg.show(); await wait(50); dlg.close(); await wait(220);
      const anchor = document.createElement('button'); anchor.id = 'anc'; anchor.textContent = 'Open'; stage.appendChild(anchor);
      const pop = document.createElement('imp-popover'); pop.setAttribute('anchor', '#anc'); pop.textContent = 'Pop'; stage.appendChild(pop);
      pop.show(); await wait(40); pop.hide(); await wait(200);
      const menu = document.createElement('imp-menu'); menu.setAttribute('anchor', '#anc');
      menu.items = [{ id: 'm1', label: 'One' }, { id: 'm2', label: 'Two' }]; stage.appendChild(menu);
      menu.show(anchor); await wait(40); menu.hide(); await wait(200);
      const sel = document.createElement('imp-select'); sel.setAttribute('aria-label', 'Pick');
      sel.options = [{ value: 'a', label: 'Alpha' }, { value: 'b', label: 'Beta' }]; stage.appendChild(sel);
      sel.show(); await wait(40); sel.hide(); await wait(200);
      const interruptedClean = !dlg.open && !dlg.dialogElement?.open && !pop.open && !pop.surfaceElement?.matches(':popover-open') && !menu.open && !sel.open;

      let willChangeLeaks = 0, transitionAll = 0;
      for (const el of document.querySelectorAll('*')) {
        const cs = getComputedStyle(el);
        if (cs.willChange && cs.willChange !== 'auto') willChangeLeaks++;
        if (cs.transitionProperty === 'all' && cs.transitionDuration !== '0s') transitionAll++;
      }
      return { drawerWaapi, drawerSettled, sheetWaapi, sheetDetent, sheetSettled, navWaapi, navDepth, toastClosed, willChangeLeaks, transitionAll, interruptedClean };
    `));

    assert.ok(value.drawerWaapi >= 1, 'drawer spring runs via WAAPI compositor');
    assert.equal(value.drawerSettled, true);
    assert.ok(value.sheetWaapi >= 1, 'sheet spring runs via WAAPI compositor');
    assert.equal(value.sheetDetent, 0.9);
    assert.equal(value.sheetSettled, true);
    assert.ok(value.navWaapi >= 1, 'nav-stack push runs via WAAPI compositor');
    assert.equal(value.navDepth, 1);
    assert.equal(value.toastClosed, true);
    assert.equal(value.interruptedClean, true);
    assert.equal(value.willChangeLeaks, 0);
    assert.equal(value.transitionAll, 0);
    assert.equal(summary.mainMatched, true);
    assert.ok(summary.frameCount >= 5, `expected real BeginMainFrame samples, got ${summary.frameCount}`);
    assert.deepEqual(summary.unsupportedProps, []);
    assert.deepEqual(summary.compositeFailedMasks, []);
    assert.ok(summary.rafs <= 14, `expected no 60Hz JS spring rAF loop, saw ${summary.rafs} rAFs across 8 overlays`);
    assert.ok(summary.frameP95Ms <= 8.33, `desktop 120Hz BeginMainFrame p95 ${summary.frameP95Ms}ms > 8.33ms (n=${summary.frameCount})`);
  });

  it('meets 120Hz p95 <= 8.33ms / p99 <= 16.67ms under 4x-CPU mobile throttling at 412x915 & 390x844', async (t) => {
    if (!cdp) { t.skip('Chrome unavailable'); return; }
    for (const vp of [{ width: 412, height: 915, dpr: 2.625 }, { width: 390, height: 844, dpr: 3 }]) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: vp.dpr, mobile: true });
      await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
      try {
        // Pre-mount controls so the trace measures pure interactive motion & ambient playback (not fixture construction).
        await cdp.eval(`
          const stage = document.getElementById('stage');
          stage.replaceChildren();
          const sh = document.createElement('imp-sheet'); sh.id = 'm-sh'; sh.title = 'Mobile'; stage.appendChild(sh);
          const drw = document.createElement('imp-drawer'); drw.id = 'm-drw'; drw.title = 'Nav'; stage.appendChild(drw);
          const sw = document.createElement('imp-switch'); sw.id = 'm-sw'; sw.setAttribute('aria-label', 'Live'); stage.appendChild(sw);
          const cb = document.createElement('imp-checkbox'); cb.id = 'm-cb'; cb.setAttribute('aria-label', 'Agree'); stage.appendChild(cb);
          const tabs = document.createElement('imp-tabs'); tabs.id = 'm-tabs';
          tabs.items = [{ id: 't1', label: 'One' }, { id: 't2', label: 'Two' }, { id: 't3', label: 'Three' }];
          tabs.value = 't1'; stage.appendChild(tabs);
          const sp = document.createElement('imp-spinner'); sp.setAttribute('label', 'Loading'); stage.appendChild(sp);
          const sk = document.createElement('imp-skeleton'); sk.setAttribute('lines', '3'); stage.appendChild(sk);
          const pr = document.createElement('imp-progress'); pr.setAttribute('aria-label', 'Busy'); stage.appendChild(pr);
          const mt = document.createElement('imp-meter'); mt.id = 'm-mt'; mt.setAttribute('label', 'Quota'); mt.value = 25; stage.appendChild(mt);
          const pill = document.createElement('imp-models-quota-pill'); pill.id = 'm-pill';
          pill.setData({ profiles: [{ bucket_key: 'a:p1', display_name: 'Primary', provider: 'a', updated_ms: Date.now(), constraints: [{ kind: 'rolling_budget', id: 'primary', window_ms: 3_600_000, unit: 'requests', remaining_fraction: 0.80 }] }] });
          stage.appendChild(pill);
          if (window.__pet) window.__pet.dispose();
          window.__pet = window.__mountPet(stage, 'working');
          await new Promise((r) => setTimeout(r, 180));
        `);

        // (A) Sustained in-flight compositor playback under 4x CPU (spinner + 3-line skeleton shimmer +
        // indeterminate progress + working cat bob & tail sway = 7 concurrent animations): 0 main-thread
        // BeginMainFrame/Layout/Paint/rAF wakeups while Compositor draws continuously within 120Hz (<= 8.33ms).
        const ambientAnims = await cdp.eval<number>(`
          return document.getAnimations().filter((a) => a.playState === 'running').length;
        `);
        const { summary: ambient } = await cdp.trace(() => cdp!.eval(`
          await new Promise((r) => setTimeout(r, 420));
        `));
        const tag = `mobile ${vp.width}x${vp.height} 4x`;
        assert.equal(ambient.mainMatched, true, `${tag} ambient trace bound to active (pid, tid)`);
        assert.ok(ambientAnims >= 6, `${tag} expected >= 6 concurrent ambient compositor animations, got ${ambientAnims}`);
        assert.ok(ambient.implDrawCount >= 12, `${tag} expected >= 12 compositor ScheduledActionDraw frames, got ${ambient.implDrawCount}`);
        assert.deepEqual(ambient.unsupportedProps, [], `${tag} ambient non-composited props`);
        assert.deepEqual(ambient.compositeFailedMasks, [], `${tag} ambient compositeFailed masks`);
        assert.equal(ambient.layouts, 0, `${tag} ambient expected 0 Layout, got ${ambient.layouts}`);
        assert.equal(ambient.paints, 0, `${tag} ambient expected 0 Paint, got ${ambient.paints}`);
        assert.equal(ambient.rafs, 0, `${tag} ambient expected 0 JS rAF, got ${ambient.rafs}`);
        assert.ok(ambient.renderedP95Ms <= 8.33, `${tag} ambient rendered p95 ${ambient.renderedP95Ms}ms > 8.33ms (bmf=${ambient.frameCount}, draws=${ambient.implDrawCount})`);
        assert.ok(ambient.renderedP99Ms <= 16.67, `${tag} ambient rendered p99 ${ambient.renderedP99Ms}ms > 16.67ms (bmf=${ambient.frameCount}, draws=${ambient.implDrawCount})`);
        assert.ok(ambient.frameMaxMs <= 16.67, `${tag} ambient max BeginMainFrame ${ambient.frameMaxMs}ms > 16.67ms`);

        // (B) Full interactive open/close/mid-flight-reverse/toggle/tab/meter/dial/4-mood/pat gauntlet under 4x CPU:
        // asserts 120Hz/60Hz compositor-draw budgets (p95 <= 8.33ms, p99 <= 16.67ms), <= 45% main-thread wakeup ratio,
        // 0 spring rAF, raw BeginMainFrame commit p50 <= 8.33ms & p95 <= 16.67ms, and combined max(draw, BMF) p95 <= 16.67ms.
        const { summary } = await cdp.trace(() => cdp!.eval(`
          const wait = (ms) => new Promise((r) => setTimeout(r, ms));
          const sh = document.getElementById('m-sh'); sh.show(); await wait(420); sh.close(); await wait(420);
          const drw = document.getElementById('m-drw'); drw.show(); await wait(80); drw.close(); await wait(420);
          const sw = document.getElementById('m-sw'); sw.click(); await wait(240); sw.click(); await wait(240);
          document.getElementById('m-cb').click(); await wait(240);
          const tabs = document.getElementById('m-tabs'); tabs.value = 't2'; await wait(260); tabs.value = 't3'; await wait(260);
          document.getElementById('m-mt').value = 78; await wait(240);
          document.getElementById('m-pill').setData({ profiles: [{ bucket_key: 'a:p1', display_name: 'Primary', provider: 'a', updated_ms: Date.now(), constraints: [{ kind: 'rolling_budget', id: 'primary', window_ms: 3_600_000, unit: 'requests', remaining_fraction: 0.24 }] }] });
          await wait(260);
          for (const [mood, tone] of [['idle', 'warn'], ['sleeping', 'warn'], ['attention', 'warn'], ['attention', 'danger'], ['working', 'warn']]) {
            window.__pet.setMood(mood, tone);
            await wait(140);
          }
          window.__pet.el.dataset.patted = 'true';
          await wait(380);
          window.__pet.dispose(); window.__pet = null;
        `));

        assert.equal(summary.mainMatched, true);
        assert.ok(summary.frameCount >= 15, `${tag} expected >= 15 BeginMainFrame commits, got ${summary.frameCount}`);
        assert.ok(summary.implDrawCount >= 100, `${tag} expected >= 100 compositor draws, got ${summary.implDrawCount}`);
        assert.deepEqual(summary.unsupportedProps, [], `${tag} non-composited props`);
        assert.deepEqual(summary.compositeFailedMasks, [], `${tag} compositeFailed masks`);
        assert.equal(summary.rafs, 0, `${tag} expected 0 JS spring rAF, got ${summary.rafs}`);
        // Compositor-thread in-flight frames (every rendered animation frame) stay strictly within 120Hz / 60Hz budgets:
        assert.ok(summary.implDrawP95Ms <= 8.33, `${tag} compositor draw p95 ${summary.implDrawP95Ms}ms > 8.33ms`);
        assert.ok(summary.implDrawP99Ms <= 16.67, `${tag} compositor draw p99 ${summary.implDrawP99Ms}ms > 16.67ms`);
        // True compositor offload: majority of rendered frames never wake CrRendererMain (main-thread animations trip this immediately):
        assert.ok(summary.frameCount <= summary.implDrawCount * 0.45, `${tag} expected <= 45% of draws to wake main, got ${summary.frameCount}/${summary.implDrawCount}`);
        // Raw non-zero BeginMainFrame one-shot state commits (show/close/focus-trap/scroll-lock/setData — never diluted by sub-slices or pure-compositor draws):
        assert.ok(summary.frameP50Ms <= 8.33, `${tag} raw BeginMainFrame commit p50 ${summary.frameP50Ms}ms > 8.33ms`);
        assert.ok(summary.frameP95Ms <= 16.67, `${tag} raw BeginMainFrame commit p95 ${summary.frameP95Ms}ms > 16.67ms (n=${summary.frameCount}, slow=${summary.slowFrames.join(' | ')})`);
        assert.ok(summary.renderedP95Ms <= 16.67, `${tag} combined rendered-frame max(draw, BMF) p95 ${summary.renderedP95Ms}ms > 16.67ms (bmf=${summary.frameCount}, draws=${summary.implDrawCount})`);
      } finally {
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      }
    }
  });

  it('proves 0 idle rAF/Layout/Paint burn, 120ms button loading gate, 0 per-move plot reflow & compositor cat/static dial', async (t) => {
    if (!cdp) { t.skip('Chrome unavailable'); return; }
    // 1. Button 120ms LOADING_DELAY_MS gate + plot cached-rect hover with scroll invalidation + static radial arc dial update.
    const check = await cdp.eval<{
      btnHiddenAt40ms: boolean; btnShownAt190ms: boolean; btnFastNoFlash: boolean;
      plotBcrReads: number; dialUpdated: boolean; dialRemovedLayers: number;
      dialRunningAnims: number; dialSetDataRafs: number; catRunningComposited: number;
    }>(`
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));

      const btn = document.createElement('imp-button'); btn.textContent = 'Save'; stage.appendChild(btn);
      btn.loading = true; await wait(40);
      const btnHiddenAt40ms = !btn.hasAttribute('data-loading-shown') && btn.getAttribute('aria-busy') === 'true';
      await wait(160);
      const btnShownAt190ms = btn.hasAttribute('data-loading-shown');
      btn.loading = false;
      btn.loading = true; await wait(50); btn.loading = false; await wait(160);
      const btnFastNoFlash = !btn.hasAttribute('data-loading-shown');

      const plot = document.createElement('imp-plot');
      plot.style.cssText = 'display:block;inline-size:360px;';
      plot.series = [{ name: 'p95', data: Array.from({ length: 24 }, (_, i) => ({ x: i, y: 4 + (i % 5) })) }];
      stage.appendChild(plot);
      await wait(60);
      const stg = plot.querySelector('.st');
      let plotBcrReads = 0;
      const origBcr = stg.getBoundingClientRect.bind(stg);
      stg.getBoundingClientRect = () => { plotBcrReads++; return origBcr(); };
      const r = origBcr();
      stg.dispatchEvent(new PointerEvent('pointerenter', { bubbles: true }));
      for (let i = 0; i < 30; i++) {
        stg.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, clientX: r.left + 50 + i * 6, clientY: r.top + 60 }));
      }
      // Ancestor/window scroll invalidates cached rect once, then subsequent moves stay cached (1 + 1 = 2 reads across 40 moves).
      window.dispatchEvent(new Event('scroll'));
      for (let i = 0; i < 10; i++) {
        stg.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, clientX: r.left + 60 + i * 6, clientY: r.top + 60 }));
      }
      stg.dispatchEvent(new PointerEvent('pointerleave', { bubbles: true }));

      // Prepare idle scene: visible quota_pill, hidden skeleton, working agents_pet (compositor CSS only, 0 rAF),
      // and verify closed-popover pet is animation:none + attention+patted resolves to swarm-cat-pat-wiggle in FULL motion.
      // When run standalone (--test-name-pattern), let headless Chrome's one-shot ~2.3s startup commit settle first.
      if (performance.now() < 2600) await wait(Math.ceil(2600 - performance.now()));
      stage.replaceChildren();
      const pill = document.createElement('imp-models-quota-pill');
      const pillProfile = (rem) => ({
        profiles: [{
          bucket_key: 'a:p1', display_name: 'Primary', provider: 'a', updated_ms: Date.now(),
          constraints: [{ kind: 'rolling_budget', id: 'primary', window_ms: 3_600_000, unit: 'requests', remaining_fraction: rem }],
        }],
      });
      pill.setData(pillProfile(0.85));
      stage.appendChild(pill);
      const initialDialText = pill.querySelector('[data-part="dial-pct"]')?.textContent?.trim() || '';
      const initialDialDash = pill.querySelector('[data-part="dial-arc"]')?.getAttribute('stroke-dasharray') || '';
      let dialSetDataRafs = 0;
      const origRaf = window.requestAnimationFrame.bind(window);
      window.requestAnimationFrame = (cb) => { dialSetDataRafs++; return origRaf(cb); };
      try {
        pill.setData(pillProfile(0.20));
      } finally {
        window.requestAnimationFrame = origRaf;
      }
      const updatedDialText = pill.querySelector('[data-part="dial-pct"]')?.textContent?.trim() || '';
      const updatedDialDash = pill.querySelector('[data-part="dial-arc"]')?.getAttribute('stroke-dasharray') || '';
      const dialRemovedLayers = pill.querySelectorAll(
        '[data-part="dial-needle-layer"], [data-part="dial-hub-layer"], [data-part="dial-needle"], [data-part="dial-hub"], [data-part="dial-empty"]',
      ).length;
      const dialRunningAnims = pill.getAnimations({ subtree: true }).filter((a) => a.playState === 'running').length;
      const dialUpdated = initialDialText === '15%' && updatedDialText === '80%'
        && initialDialDash === '15 100' && updatedDialDash === '80 100';
      await wait(240);

      const sk = document.createElement('imp-skeleton'); sk.hidden = true; stage.appendChild(sk);
      if (window.__pet) window.__pet.dispose();
      window.__pet = window.__mountPet(stage, 'working');
      await wait(60);
      const closedPopSprite = window.__pet.host.querySelector('imp-popover .swarm-pet-pop-sprite');
      if (closedPopSprite) { closedPopSprite.dataset.quiet = 'false'; closedPopSprite.dataset.mood = 'working'; }
      const closedPopAnim = closedPopSprite ? getComputedStyle(closedPopSprite.querySelector('.swarm-cat-bob')).animationName : 'missing';
      window.__pet.setMood('attention', 'danger');
      window.__pet.el.dataset.patted = 'true';
      const patOverAttn = getComputedStyle(window.__pet.el.querySelector('.swarm-cat-bob')).animationName;
      delete window.__pet.el.dataset.patted;
      window.__pet.setMood('working');
      await wait(60);
      const catRunningComposited = closedPopAnim === 'none' && patOverAttn === 'swarm-cat-pat-wiggle'
        ? window.__pet.host.getAnimations({ subtree: true }).filter((a) => a.playState === 'running').length : -1;
      return {
        btnHiddenAt40ms, btnShownAt190ms, btnFastNoFlash, plotBcrReads,
        dialUpdated, dialRemovedLayers, dialRunningAnims, dialSetDataRafs, catRunningComposited,
      };
    `);

    assert.equal(check.btnHiddenAt40ms, true);
    assert.equal(check.btnShownAt190ms, true);
    assert.equal(check.btnFastNoFlash, true);
    assert.equal(check.plotBcrReads, 2, '1 cached read across 30 moves + 1 fresh read across 10 post-scroll moves');
    assert.equal(check.dialUpdated, true, 'quota_pill static radial arc dial reflects setData (15% -> 80%)');
    assert.equal(check.dialRemovedLayers, 0, 'removed dial-needle/hub/empty layers must stay absent');
    assert.equal(check.dialRunningAnims, 0, 'static radial arc dial update runs 0 animations');
    assert.equal(check.dialSetDataRafs, 0, 'quota_pill setData schedules 0 requestAnimationFrame callbacks');
    assert.ok(check.catRunningComposited >= 1, 'working cat runs pure CSS compositor keyframes');

    // 2. 1.2s idle settle window: 0 JS rAF, 0 Layout, 0 Paint while cat runs purely on compositor!
    const { summary: idleSummary } = await cdp.trace(() => cdp!.eval('await new Promise((r) => setTimeout(r, 1200));'));
    assert.equal(idleSummary.mainMatched, true);
    assert.equal(idleSummary.rafs, 0, `expected 0 idle rAF wakeups, got ${idleSummary.rafs}`);
    assert.equal(idleSummary.layouts, 0, `expected 0 idle Layout ticks, got ${idleSummary.layouts}`);
    assert.equal(idleSummary.paints, 0, `expected 0 idle Paint ticks, got ${idleSummary.paints}`);
    assert.deepEqual(idleSummary.unsupportedProps, []);
    assert.deepEqual(idleSummary.compositeFailedMasks, []);
  });

  it('collapses motion strictly under prefers-reduced-motion: reduce, data-motion="reduced"|"reduce", and gallery default', async (t) => {
    if (!cdp) { t.skip('Chrome unavailable'); return; }
    const verifyCollapsed = async (): Promise<void> => {
      const out = await cdp!.eval<{
        scale: string; running: string[]; drwClosed: boolean; shClosed: boolean; dlgClosed: boolean;
        popClosed: boolean; dialAnims: number; motionScaleJs: number;
        scopeGuardsOk: string; petGuardsOk: boolean; hiddenDisplayOk: boolean;
      }>(`
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const { getMotionScale } = await import('/ui/core/motion.js');
        const sp = document.createElement('imp-spinner'); sp.setAttribute('label', 'Busy'); stage.appendChild(sp);
        const spH = document.createElement('imp-spinner'); spH.setAttribute('size', 'lg'); spH.hidden = true; stage.appendChild(spH);
        const sk = document.createElement('imp-skeleton'); sk.setAttribute('lines', '2'); stage.appendChild(sk);
        const skH = document.createElement('imp-skeleton'); skH.setAttribute('variant', 'circle'); skH.hidden = true; stage.appendChild(skH);
        const hiddenDisplayOk = getComputedStyle(spH).display === 'none' && getComputedStyle(skH).display === 'none';
        const pr = document.createElement('imp-progress'); pr.setAttribute('aria-label', 'Busy'); stage.appendChild(pr);
        const btn = document.createElement('imp-button'); btn.textContent = 'Run'; btn.loading = true; stage.appendChild(btn);

        // Verify @scope :root reduced-motion selectors match on omnibox, message, composer, feed, select, dialog & swarm-thread.
        const omni = document.createElement('imp-omnibox'); omni.busy = true; stage.appendChild(omni);
        const omniSend = omni.querySelector('.imp-omnibox-send');
        let omniSpin = omni.querySelector('.imp-omnibox-spinner');
        if (!omniSpin && omniSend) { omniSend.setAttribute('aria-busy', 'true'); omniSpin = Object.assign(document.createElement('span'), { className: 'imp-omnibox-spinner' }); omniSend.appendChild(omniSpin); }
        const msg = document.createElement('imp-message'); msg.setAttribute('streaming', ''); stage.appendChild(msg);
        const msgPulse = msg.querySelector('.imp-message-pulse') || Object.assign(document.createElement('span'), { className: 'imp-message-pulse' });
        if (!msgPulse.isConnected) msg.appendChild(msgPulse);
        const comp = document.createElement('imp-composer'); stage.appendChild(comp);
        const compSend = comp.querySelector('.imp-composer-send'); compSend?.setAttribute('data-pressed', '');
        const feed = document.createElement('imp-feed'); stage.appendChild(feed);
        const feedJump = feed.querySelector('.imp-feed-jump') || Object.assign(document.createElement('button'), { className: 'imp-feed-jump' });
        if (!feedJump.isConnected) feed.appendChild(feedJump);
        feedJump.setAttribute('data-pressed', '');
        const sel = document.createElement('imp-select'); sel.setAttribute('aria-label', 'S');
        sel.options = [{ value: 'a', label: 'A' }]; stage.appendChild(sel);
        const selPop = sel.querySelector('.imp-select-popup');
        const dlg0 = document.createElement('imp-dialog'); dlg0.title = 'D0'; stage.appendChild(dlg0);
        const dlgSurf = dlg0.querySelector('.imp-dialog-surface');
        const thrLtr = document.createElement('div'); thrLtr.className = 'swarm-thread'; stage.appendChild(thrLtr);
        const thrRtl = document.createElement('div'); thrRtl.className = 'swarm-thread'; thrRtl.dir = 'rtl'; stage.appendChild(thrRtl);
        const rmToast = document.createElement('imp-toast'); rmToast.setAttribute('message', 'RM'); rmToast.setAttribute('duration', '0'); stage.appendChild(rmToast);
        const scopeDetail = {
          omni: !!omniSpin && getComputedStyle(omniSpin).animationName === 'none',
          msg: getComputedStyle(msgPulse).animationName === 'none',
          comp: !!compSend && getComputedStyle(compSend).transitionDuration === '0s' && getComputedStyle(compSend).transform === 'none',
          feed: getComputedStyle(feedJump).transitionDuration === '0s' && getComputedStyle(feedJump).transform === 'none',
          sel: !!selPop && getComputedStyle(selPop).transform === 'none' && getComputedStyle(selPop).transitionProperty === 'opacity',
          dlg: !!dlgSurf && getComputedStyle(dlgSurf).transform === 'none' && getComputedStyle(dlgSurf).transitionProperty === 'opacity',
          toast: getComputedStyle(rmToast).transform === 'none' && getComputedStyle(rmToast).transitionProperty === 'opacity',
          thrLtr: getComputedStyle(thrLtr).animationName === 'none',
          thrRtl: getComputedStyle(thrRtl).animationName === 'none',
        };
        const scopeGuardsOk = Object.values(scopeDetail).every(Boolean) ? 'ok' : JSON.stringify(scopeDetail);

        if (window.__pet) { window.__pet.dispose(); window.__pet = null; }
        const rmPet = window.__mountPet(stage, 'working');
        const bob = rmPet.el.querySelector('.swarm-cat-bob');
        const tail = rmPet.el.querySelector('.swarm-cat-tail-layer');
        const wNone = getComputedStyle(bob).animationName === 'none' && getComputedStyle(tail).animationName === 'none';
        rmPet.setMood('attention', 'danger'); // explicit data-quiet="false" pre-observer test
        const dNone = getComputedStyle(bob).animationName === 'none';
        rmPet.setMood('attention', 'warn');
        const aNone = getComputedStyle(bob).animationName === 'none';
        const popSprite = rmPet.host.querySelector('imp-popover .swarm-pet-pop-sprite');
        let closedPopNone = false;
        if (popSprite) {
          popSprite.dataset.quiet = 'false'; popSprite.dataset.mood = 'working';
          const pb = popSprite.querySelector('.swarm-cat-bob');
          closedPopNone = Boolean(pb) && getComputedStyle(pb).animationName === 'none';
        }
        const petGuardsOk = wNone && dNone && aNone && closedPopNone;
        const pill = document.createElement('imp-models-quota-pill');
        const mkPill = (rem) => ({
          profiles: [{
            bucket_key: 'a:p1', display_name: 'P', provider: 'a', updated_ms: Date.now(),
            constraints: [{ kind: 'rolling_budget', id: 'primary', window_ms: 3_600_000, unit: 'requests', remaining_fraction: rem }],
          }],
        });
        pill.setData(mkPill(0.90));
        stage.appendChild(pill);
        pill.setData(mkPill(0.10));
        const dialAnims = pill.getAnimations({ subtree: true }).filter((a) => a.playState === 'running').length;

        const drw = document.createElement('imp-drawer'); drw.title = 'D'; stage.appendChild(drw);
        drw.show(); drw.close();
        const drwClosed = !drw.open && drw.hidden && drw.dataset.state === 'closed';
        const sh = document.createElement('imp-sheet'); sh.title = 'S'; stage.appendChild(sh);
        sh.show(); sh.close();
        const shClosed = !sh.open && sh.hidden && sh.dataset.state === 'closed';
        const dlg = document.createElement('imp-dialog'); dlg.title = 'M'; stage.appendChild(dlg);
        dlg.show(); dlg.close(); await wait(240);
        const dlgClosed = !dlg.open && !dlg.dialogElement?.open;
        const anc = document.createElement('button'); anc.id = 'rm-a'; stage.appendChild(anc);
        const pop = document.createElement('imp-popover'); pop.setAttribute('anchor', '#rm-a'); stage.appendChild(pop);
        pop.show(); pop.hide(); await wait(240);
        const popClosed = !pop.open && !pop.surfaceElement?.matches(':popover-open');

        const running = stage.getAnimations({ subtree: true }).filter((a) => a.playState === 'running')
          .map((a) => a.animationName || a.transitionProperty || 'waapi');
        const scale = getComputedStyle(document.documentElement).getPropertyValue('--imp-motion-scale').trim();
        rmPet.dispose();
        return { scale, running, drwClosed, shClosed, dlgClosed, popClosed, dialAnims, motionScaleJs: getMotionScale(), scopeGuardsOk, petGuardsOk, hiddenDisplayOk };
      `);
      assert.equal(out.scale, '0');
      assert.equal(out.motionScaleJs, 0);
      assert.equal(out.hiddenDisplayOk, true, 'hidden circle skeleton & lg spinner must be display:none');
      assert.equal(out.scopeGuardsOk, 'ok');
      assert.equal(out.petGuardsOk, true, 'agents_pet working/attention-danger/attention-warn & closed-popover animations must stop');
      assert.deepEqual(out.running, []);
      assert.equal(out.dialAnims, 0);
      assert.equal(out.drwClosed, true);
      assert.equal(out.shClosed, true);
      assert.equal(out.dlgClosed, true);
      assert.equal(out.popClosed, true);
    };

    // (a) OS prefers-reduced-motion: reduce (gallery harness default + explicit data-motion="full" override)
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    const galleryDefault = await cdp.eval<string>(`
      const { mountGalleryHarness } = await import('/ui/gallery/harness.js');
      const host = document.createElement('div');
      document.getElementById('stage').replaceChildren(host);
      const h = mountGalleryHarness(host, { fixtures: [] });
      const m = h.getEnv().motion;
      h.dispose();
      document.documentElement.removeAttribute('data-motion');
      document.documentElement.removeAttribute('data-theme-switching');
      document.documentElement.style.removeProperty('--imp-motion-scale');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return m;
    `);
    assert.equal(galleryDefault, 'reduce', 'gallery harness defaults to motion=reduce when OS prefers-reduced-motion: reduce');
    await verifyCollapsed();
    const overrideScale = await cdp.eval<number>(`
      const { getMotionScale } = await import('/ui/core/motion.js');
      document.documentElement.setAttribute('data-motion', 'full');
      const s = getMotionScale();
      document.documentElement.removeAttribute('data-motion');
      return s;
    `);
    assert.equal(overrideScale, 1);

    // (b) data-motion="reduced" and data-motion="reduce" when OS prefers no-preference
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
    await cdp.eval(`await new Promise((r) => setTimeout(r, 50));`);
    for (const val of ['reduced', 'reduce'] as const) {
      await cdp.eval(`document.documentElement.setAttribute('data-motion', '${val}');`);
      await verifyCollapsed();
    }
    // (c) Explicit data-motion="full" still honors user/element --imp-motion-scale: 0, and
    // drawer/sheet closed under reduced motion park their spring off-screen for subsequent full-motion opens.
    const rmEdge = await cdp.eval<{
      fullZeroScale: number; fullZeroReduced: boolean;
      drawerClosedX: number; sheetClosedOff: number;
    }>(`
      const { getMotionScale, isReducedMotion } = await import('/ui/core/motion.js');
      const root = document.documentElement;
      root.setAttribute('data-motion', 'full');
      root.style.setProperty('--imp-motion-scale', '0');
      const fullZeroScale = getMotionScale();
      const fullZeroReduced = isReducedMotion(document.body);
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const drw = document.createElement('imp-drawer'); drw.title = 'D2'; stage.appendChild(drw);
      root.style.removeProperty('--imp-motion-scale');
      drw.show(); // start full-motion WAAPI spring, then flip to reduced motion mid-open and close
      root.style.setProperty('--imp-motion-scale', '0');
      drw.close();
      const drawerClosedX = drw.getAnimations().length === 0 && drw.style.willChange === ''
        ? Math.abs(parseFloat(drw.style.getPropertyValue('--_drawer-x')) || 0) : -1;
      const sh = document.createElement('imp-sheet'); sh.title = 'S2'; stage.appendChild(sh);
      root.style.removeProperty('--imp-motion-scale');
      sh.show();
      root.style.setProperty('--imp-motion-scale', '0');
      sh.close();
      const sheetClosedOff = sh.getAnimations().length === 0 && sh.style.willChange === ''
        ? Math.abs(parseFloat(sh.style.getPropertyValue('--_sheet-y')) || 0) : -1;
      root.style.removeProperty('--imp-motion-scale');
      root.removeAttribute('data-motion');
      return { fullZeroScale, fullZeroReduced, drawerClosedX, sheetClosedOff };
    `);
    assert.equal(rmEdge.fullZeroScale, 0);
    assert.equal(rmEdge.fullZeroReduced, true);
    assert.ok(rmEdge.drawerClosedX >= 180, `expected drawer spring parked off-screen, got ${rmEdge.drawerClosedX}`);
    assert.ok(rmEdge.sheetClosedOff > 0, `expected sheet spring parked off-screen, got ${rmEdge.sheetClosedOff}`);
  });

  it('preserves quota-pill static radial arc stage, in-place rapid updates, and full popover row invalidation', async (t) => {
    if (!cdp) return t.skip('headless Chrome unavailable');
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
    const out = await cdp.eval<{
      stageParts: string[]; dialParts: string[]; removedDialLayers: number;
      rapidUpdatePreservedDom: boolean; rapidUpdateTexts: string[]; rapidUpdateDashes: string[];
      rapidUpdateRunningAnims: number; rapidUpdateRafs: number;
      sameNodeOnNoop: boolean; badgeAfterWindowExpire: string; toneAfterWarn: string; navUrl: string;
    }>(`
      const root = document.documentElement;
      root.removeAttribute('data-motion');
      root.style.removeProperty('--imp-motion-scale');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const pill = document.createElement('imp-models-quota-pill');
      const now = Date.now();
      const mkProfile = (rem, extra = {}) => ({
        bucket_key: 'a:p1',
        display_name: 'Pool A',
        provider: 'a',
        updated_ms: now,
        constraints: [{ kind: 'rolling_budget', id: 'primary', window_ms: 3_600_000, unit: 'requests', remaining_fraction: rem, reset_at_ms: now + 600_000 }],
        ...extra,
      });
      pill.setData({ profiles: [mkProfile(0.90)] }, now);
      stage.appendChild(pill);
      const stageEl = pill.querySelector("[data-part='dial-stage']");
      const dialEl = pill.querySelector("[data-part='dial']");
      const arcEl = pill.querySelector("[data-part='dial-arc']");
      const pctEl = pill.querySelector("[data-part='dial-pct']");
      const stageParts = [...pill.querySelectorAll("[data-part='dial-stage'] > *")].map((n) => n.getAttribute('data-part') || '');
      const dialParts = [...pill.querySelectorAll("[data-part='dial'] > *")].map((n) => n.getAttribute('data-part') || '');
      const removedDialLayers = pill.querySelectorAll(
        "[data-part='dial-needle-layer'], [data-part='dial-hub-layer'], [data-part='dial-needle'], [data-part='dial-hub'], [data-part='dial-empty']",
      ).length;

      // Rapid setData updates (10% -> 90% -> 88%) mutate the static radial arc & percentage in place with 0 rAF / 0 running animations.
      const rapidUpdateTexts = [pctEl?.textContent?.trim() || ''];
      const rapidUpdateDashes = [arcEl?.getAttribute('stroke-dasharray') || ''];
      let rapidUpdateRafs = 0;
      const origRaf = window.requestAnimationFrame.bind(window);
      window.requestAnimationFrame = (cb) => { rapidUpdateRafs++; return origRaf(cb); };
      try {
        pill.setData({ profiles: [mkProfile(0.10)] }, now);
        rapidUpdateTexts.push(pctEl?.textContent?.trim() || '');
        rapidUpdateDashes.push(arcEl?.getAttribute('stroke-dasharray') || '');
        pill.setData({ profiles: [mkProfile(0.12)] }, now);
        rapidUpdateTexts.push(pctEl?.textContent?.trim() || '');
        rapidUpdateDashes.push(arcEl?.getAttribute('stroke-dasharray') || '');
      } finally {
        window.requestAnimationFrame = origRaf;
      }
      const rapidUpdatePreservedDom = pill.querySelector("[data-part='dial-stage']") === stageEl
        && pill.querySelector("[data-part='dial']") === dialEl
        && pill.querySelector("[data-part='dial-arc']") === arcEl
        && pill.querySelector("[data-part='dial-pct']") === pctEl;
      const rapidUpdateRunningAnims = pill.getAnimations({ subtree: true }).filter((a) => a.playState === 'running').length;

      // Popover list signature: identical snapshot keeps DOM identity, while window/dial metadata changes re-render.
      pill.openPopover();
      const row0 = pill.querySelector("[data-bucket-key='a:p1']");
      pill.setData({ profiles: [mkProfile(0.12)] }, now);
      const sameNodeOnNoop = Boolean(row0) && pill.querySelector("[data-bucket-key='a:p1']") === row0;
      pill.setData({
        routing: { quotaDial: 'lsp' },
        profiles: [mkProfile(0.12, {
          meta: JSON.stringify({ dial: { source: 'lsp', ratio: 0.84, label: 'Peak', tsMs: now, warnPct: 70, dangerPct: 90 } }),
        })],
      }, now);
      const badgeAfterWindowExpire = pill.querySelector("[data-bucket-key='a:p1'] imp-badge")?.textContent?.trim() || '';
      const toneAfterWarn = pill.querySelector("[data-bucket-key='a:p1'] imp-badge")?.getAttribute('tone') || '';
      // Change ONLY dial.targetRoute + pool_kind (leaving label/pct/subtitle unchanged) and assert imp-quota-navigate receives new URL.
      let navUrl = '';
      pill.addEventListener('imp-quota-navigate', (ev) => { navUrl = ev.detail?.url || ''; }, { once: true });
      pill.setData({
        routing: { quotaDial: 'lsp' },
        profiles: [mkProfile(0.12, {
          pool_kind: 'slot',
          meta: JSON.stringify({ dial: { source: 'lsp', ratio: 0.84, label: 'Peak', tsMs: now, warnPct: 70, dangerPct: 90, targetRoute: '?view=quota&tab=slots&focus=a:p1' } }),
        })],
      }, now);
      pill.querySelector("[data-bucket-key='a:p1']")?.click();
      pill.closePopover();
      return {
        stageParts, dialParts, removedDialLayers,
        rapidUpdatePreservedDom, rapidUpdateTexts, rapidUpdateDashes, rapidUpdateRunningAnims, rapidUpdateRafs,
        sameNodeOnNoop, badgeAfterWindowExpire, toneAfterWarn, navUrl,
      };
    `);
    assert.deepEqual(out.stageParts, ['dial', 'dial-pct']);
    assert.deepEqual(out.dialParts, ['dial-track', 'dial-arc']);
    assert.equal(out.removedDialLayers, 0);
    assert.equal(out.rapidUpdatePreservedDom, true);
    assert.deepEqual(out.rapidUpdateTexts, ['10%', '90%', '88%']);
    assert.deepEqual(out.rapidUpdateDashes, ['10 100', '90 100', '88 100']);
    assert.equal(out.rapidUpdateRunningAnims, 0);
    assert.equal(out.rapidUpdateRafs, 0);
    assert.equal(out.sameNodeOnNoop, true);
    assert.equal(out.badgeAfterWindowExpire, '84%');
    assert.equal(out.toneAfterWarn, 'warn');
    assert.match(out.navUrl, /tab=slots/);
  });
});
