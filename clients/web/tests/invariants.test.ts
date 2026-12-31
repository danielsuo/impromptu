/**
 * WRITE-PROTECTED UI INVARIANT SUITE (static & pure-Node contracts, <1s, zero LLM).
 *
 * Policy: Modify `clients/web/tests/invariants*.test.ts` ONLY when explicitly changing the
 * underlying user-facing feature or appending a new invariant without weakening
 * existing assertions. Unapproved edits fail closed in `verifiers/pre_push_audit.sh`,
 * `verifiers/doctor.sh`, and the stage gate unless BOTH are set:
 *   IMPROMPTU_UI_INVARIANT_CHANGE=1
 *   IMPROMPTU_UI_INVARIANT_REASON="<concise feature-change or additive justification>"
 * Any change touching `clients/web/tests/invariants*.test.ts` is ineligible for review
 * auto-fast-track and always requires 1/1 reviewer verification.
 *
 * Dynamically scans `clients/web/**` and `plugins/<name>/ui/**` (plus built `dist/` outputs) so
 * newly added components and plugin UIs inherit every contract automatically.
 * Companion browser/CDP behavioral suite: `clients/web/tests/invariants_cdp.test.ts`.
 */

import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, relative, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');
const PLUGINS_DIR = join(REPO_DIR, 'packages');

const SKIP_DIRS = new Set(['dist', 'tests', '__tests__', 'gallery', 'node_modules', 'target']);

function walkFiles(dir: string, ext: string, skipScripts = false): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  const visit = (cur: string): void => {
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      if (ent.isDirectory()) {
        if (SKIP_DIRS.has(ent.name) || (skipScripts && ent.name === 'scripts')) continue;
        visit(join(cur, ent.name));
      } else if (ent.isFile() && ent.name.endsWith(ext)) {
        if (ext === '.ts' && ent.name.endsWith('.d.ts')) continue;
        out.push(join(cur, ent.name));
      }
    }
  };
  visit(dir);
  return out.sort();
}

function pluginUiDirs(): string[] {
  const dirs: string[] = [];
  const agentUi = join(REPO_DIR, 'agent', 'ui');
  if (existsSync(agentUi)) dirs.push(agentUi);
  if (existsSync(PLUGINS_DIR)) {
    for (const d of readdirSync(PLUGINS_DIR, { withFileTypes: true })) {
      if (d.isDirectory() && existsSync(join(PLUGINS_DIR, d.name, 'ui'))) {
        dirs.push(join(PLUGINS_DIR, d.name, 'ui'));
      }
    }
  }
  return dirs.sort();
}

function relPath(abs: string): string {
  return relative(REPO_DIR, abs).split('\\').join('/');
}

function stripCssComments(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\//g, '');
}

const TS_COMMENT_OR_STRING_RE =
  /('(?:\\[\s\S]|[^'\\])*'|"(?:\\[\s\S]|[^"\\])*"|`(?:\\[\s\S]|[^`\\])*`)|\/\*[\s\S]*?\*\/|\/\/[^\n]*/g;

function stripTsComments(src: string): string {
  // Quote-aware comment stripper so string literals like `'/*'` or `'https://'` are preserved.
  return src.replace(TS_COMMENT_OR_STRING_RE, (m, str: string | undefined) =>
    str !== undefined ? str : m.startsWith('/*') ? m.replace(/[^\n]/g, '') : '',
  );
}

interface CssRule {
  readonly selector: string;
  readonly body: string;
  readonly inReducedMotion: boolean;
}

/** Extracts leaf CSS declaration blocks while tracking enclosing `@media (prefers-reduced-motion: reduce)`. */
function extractCssRules(css: string): CssRule[] {
  const rules: CssRule[] = [];
  const stack: string[] = [];
  let buf = '';
  for (let i = 0; i < css.length; i++) {
    const ch = css[i]!;
    if (ch === '{') {
      stack.push(buf.trim().replace(/\s+/g, ' '));
      buf = '';
    } else if (ch === '}') {
      const header = stack.pop() ?? '';
      const body = buf.trim();
      if (header && !header.startsWith('@') && body.includes(':')) {
        const inReducedMotion = stack.some((h) =>
          /^@media\b/i.test(h) && /prefers-reduced-motion\s*:\s*reduce/i.test(h),
        );
        rules.push({ selector: header, body, inReducedMotion });
      }
      buf = '';
    } else {
      buf += ch;
    }
  }
  return rules;
}

const PLUGIN_UI_DIRS = pluginUiDirs();
const ALL_CSS_FILES = [
  ...walkFiles(UI_DIR, '.css'),
  ...PLUGIN_UI_DIRS.flatMap((d) => walkFiles(d, '.css')),
].sort();
const ALL_TS_FILES = [
  ...walkFiles(UI_DIR, '.ts', true),
  ...PLUGIN_UI_DIRS.flatMap((d) => walkFiles(d, '.ts', true)),
].sort();

const CSS_CACHE = new Map<string, string>(
  ALL_CSS_FILES.map((p) => [relPath(p), stripCssComments(readFileSync(p, 'utf8'))]),
);
const TS_CACHE = new Map<string, string>(
  ALL_TS_FILES.map((p) => [relPath(p), stripTsComments(readFileSync(p, 'utf8'))]),
);

function readCss(rel: string): string {
  const hit = CSS_CACHE.get(rel);
  assert.ok(hit !== undefined, `expected CSS file ${rel} to exist`);
  return hit;
}

function readTs(rel: string): string {
  const hit = TS_CACHE.get(rel);
  assert.ok(hit !== undefined, `expected TS file ${rel} to exist`);
  return hit;
}

// Frozen legacy exceptions for compact nested sub-scrollers that predate this suite
// (do NOT add new entries here; give new scrollers overscroll-behavior + -webkit-overflow-scrolling).
const LEGACY_SCROLLER_MISSING_TOUCH = new Set([
  'packages/swarm/ui/activity_preview.css::.swarm-activity-details',
  'packages/swarm/ui/feed.css::.swarm-aux-pre',
  'packages/swarm/ui/reactions.css::.swarm-rx-tabs',
  'packages/workbench/ui/feedback.css::.imp-wb-fb-tools',
  'clients/web/components/error_boundary.css::.imp-eb-stack',
  'clients/web/components/omnibox.css::.imp-omnibox-input > pre',
  'clients/web/components/omnibox.css::.imp-omnibox-list',
  'clients/web/components/plot.css::.tw',
  "clients/web/components/textarea.css:::scope[auto-resize='false'] [data-part='control']",
]);

const LEGACY_SCROLLER_MISSING_OVERSCROLL = new Set([
  'packages/swarm/ui/activity_preview.css::.swarm-activity-details',
  'packages/swarm/ui/feed.css::.swarm-aux-pre',
  'clients/web/components/error_boundary.css::.imp-eb-stack',
  'clients/web/components/omnibox.css::.imp-omnibox-input > pre',
  'clients/web/components/plot.css::.tw',
  "clients/web/components/textarea.css:::scope[auto-resize='false'] [data-part='control']",
]);

// Axis modifiers inherit overscroll-behavior and -webkit-overflow-scrolling from imp-scroll :scope.
const INHERITING_SCROLLER_MODIFIERS = new Set([
  "clients/web/components/scroll.css:::scope[axis='x']",
  "clients/web/components/scroll.css:::scope[axis='both']",
]);

// Only the shared gesture primitive and canvas feedback annotator may register non-passive listeners.
const ALLOWED_NON_PASSIVE_TS = new Set([
  'clients/web/core/gesture.ts',
  'packages/workbench/ui/feedback.ts',
]);

describe('UI static & pure-Node invariants (write-protected)', () => {
  let hook: ReturnType<typeof registerHooks> | null = null;
  let hadHtmlElement = false;

  before(() => {
    assert.ok(ALL_CSS_FILES.length >= 50, `expected dynamic CSS scan across ui/ and packages/*/ui/, got ${ALL_CSS_FILES.length}`);
    assert.ok(ALL_TS_FILES.length >= 80, `expected dynamic TS scan across ui/ and packages/*/ui/, got ${ALL_TS_FILES.length}`);
    assert.ok(PLUGIN_UI_DIRS.length >= 3, `expected >= 3 plugin UI roots, got ${PLUGIN_UI_DIRS.length}`);

    const g = globalThis as Record<string, unknown>;
    hadHtmlElement = 'HTMLElement' in g;
    if (!hadHtmlElement) g['HTMLElement'] = class {};

    hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        if (specifier === '@imp/theme') {
          return nextResolve(pathToFileURL(join(UI_DIR, 'theme', 'dist', 'index.js')).href, context);
        }
        if (specifier.startsWith('@imp/core/')) {
          const sub = specifier.slice('@imp/core/'.length);
          const file = sub.endsWith('.js') ? sub : `${sub}.js`;
          return nextResolve(pathToFileURL(join(UI_DIR, 'core', 'dist', file)).href, context);
        }
        if (specifier.startsWith('@imp/components/')) {
          const sub = specifier.slice('@imp/components/'.length);
          const file = sub.endsWith('.js') ? sub : `${sub}.js`;
          return nextResolve(pathToFileURL(join(UI_DIR, 'components', 'dist', file)).href, context);
        }
        return nextResolve(specifier, context);
      },
    });
  });

  after(() => {
    hook?.deregister();
    if (!hadHtmlElement) delete (globalThis as Record<string, unknown>)['HTMLElement'];
  });

  // INV-SCROLL-01: Native elastic overscroll requires `overscroll-behavior: contain` (never `none`)
  // on html/body, <imp-shell>, and scrollers because Chromium propagates root `none` into nested
  // scrollers; only <imp-scroll> `bounce="false"` and reduced-motion opt-outs may set `none`.
  it('[INV-SCROLL-01] preserves native elastic overscroll, root contain, bounce="false", reduced-motion, and touch momentum', () => {
    assert.equal(existsSync(join(UI_DIR, 'components', 'scroll_bounce.ts')), false, 'synthetic scroll_bounce.ts must stay deleted');
    assert.equal(existsSync(join(UI_DIR, 'components', 'dist', 'scroll_bounce.js')), false, 'dist/scroll_bounce.js must stay deleted');

    const manifest = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    assert.equal('ui/components/scroll_bounce.js' in manifest.assets, false, 'asset_manifest.json must not pack scroll_bounce.js');

    const scrollTs = readTs('clients/web/components/scroll.ts');
    assert.doesNotMatch(scrollTs, /scroll_bounce|attachSpringOverscroll|attachOverscroll/, 'scroll.ts must not attach JS overscroll hijack');
    assert.doesNotMatch(scrollTs, /passive\s*:\s*false/, 'scroll.ts must keep touch/scroll listeners passive');
    assert.doesNotMatch(scrollTs, /preventDefault\s*\(/, 'scroll.ts must not call preventDefault()');
    assert.doesNotMatch(scrollTs, /translate3d|willChange/, 'scroll.ts must not apply synthetic bounce transforms');

    for (const [rel, ts] of TS_CACHE) {
      if (/passive\s*:\s*false/.test(ts)) {
        assert.ok(ALLOWED_NON_PASSIVE_TS.has(rel), `${rel} introduced a non-passive listener (blocks native scrolling)`);
      }
    }

    const baseRules = extractCssRules(readCss('clients/web/theme/base.css'));
    for (const rootSel of ['html', 'body']) {
      const rule = baseRules.find((r) => r.selector === rootSel);
      assert.ok(rule, `clients/web/theme/base.css missing ${rootSel} rule`);
      assert.match(rule.body, /overscroll-behavior(?:-y|-block)?\s*:\s*contain\b/, `clients/web/theme/base.css ${rootSel} must use overscroll-behavior-block: contain`);
    }

    const bootCss = stripCssComments(readFileSync(join(UI_DIR, 'dist', 'boot.css'), 'utf8'));
    assert.doesNotMatch(bootCss, /overscroll-behavior(?:-[xy]|-block|-inline)?\s*:\s*none\b/, 'built clients/web/dist/boot.css must not contain overscroll-behavior: none');
    assert.match(bootCss, /overscroll-behavior-block\s*:\s*contain\b/, 'built clients/web/dist/boot.css must ship overscroll-behavior-block: contain');

    const shellCss = readCss('clients/web/components/shell.css');
    assert.match(shellCss, /overscroll-behavior\s*:\s*contain\b/, 'clients/web/components/shell.css must set overscroll-behavior: contain');
    assert.match(readCss('packages/workbench/ui/shell.css'), /overflow\s*:\s*clip\b/, 'workbench shell must clip root overflow so chrome stays pinned during bounce');

    const scrollCss = readCss('clients/web/components/scroll.css');
    const scrollRules = extractCssRules(scrollCss);
    const scrollScope = scrollRules.find((r) => r.selector === ':scope');
    assert.ok(scrollScope, 'clients/web/components/scroll.css missing :scope rule');
    assert.match(scrollScope.body, /overscroll-behavior\s*:\s*contain\b/);
    assert.match(scrollScope.body, /-webkit-overflow-scrolling\s*:\s*touch\b/);
    assert.match(scrollScope.body, /touch-action\s*:\s*pan-y\b/);
    assert.ok(
      scrollRules.some((r) => r.selector === ":scope[bounce='false']" && /overscroll-behavior\s*:\s*none\b/.test(r.body)),
      'scroll.css must suppress bounce for :scope[bounce=\'false\']',
    );
    assert.ok(
      scrollRules.some((r) => r.inReducedMotion && r.selector === ":root:not([data-motion='full']) :scope" && /overscroll-behavior\s*:\s*none\b/.test(r.body)),
      'scroll.css must suppress bounce under prefers-reduced-motion: reduce unless data-motion="full"',
    );
    assert.ok(
      scrollRules.some((r) => r.selector === ":root:is([data-motion='reduce'], [data-motion='reduced']) :scope" && /overscroll-behavior\s*:\s*none\b/.test(r.body)),
      'scroll.css must suppress bounce under data-motion="reduce" / "reduced"',
    );

    const obNoneViolations: string[] = [];
    const missingTouch: string[] = [];
    const missingOverscroll: string[] = [];
    for (const [rel, css] of CSS_CACHE) {
      for (const rule of extractCssRules(css)) {
        const key = `${rel}::${rule.selector}`;
        if (/overscroll-behavior(?:-[xy]|-block|-inline)?\s*:\s*none\b/.test(rule.body)) {
          const allowedOptOut =
            rel === 'clients/web/components/scroll.css' &&
            (rule.selector === ":scope[bounce='false']" ||
              (rule.inReducedMotion && rule.selector === ":root:not([data-motion='full']) :scope") ||
              rule.selector === ":root:is([data-motion='reduce'], [data-motion='reduced']) :scope");
          if (!allowedOptOut) obNoneViolations.push(key);
        }
        if (/overflow(?:-[xy]|-block|-inline)?\s*:\s*[^;]*\b(?:auto|scroll)\b/.test(rule.body)) {
          if (INHERITING_SCROLLER_MODIFIERS.has(key)) continue;
          if (!/-webkit-overflow-scrolling\s*:\s*touch\b/.test(rule.body) && !LEGACY_SCROLLER_MISSING_TOUCH.has(key)) {
            missingTouch.push(key);
          }
          if (!/overscroll-behavior(?:-[xy]|-block|-inline)?\s*:\s*contain\b/.test(rule.body) && !LEGACY_SCROLLER_MISSING_OVERSCROLL.has(key)) {
            missingOverscroll.push(key);
          }
        }
      }
    }
    assert.deepEqual(obNoneViolations, [], 'unexpected overscroll-behavior: none outside <imp-scroll> opt-outs');
    assert.deepEqual(missingTouch, [], 'scrollable CSS rules missing -webkit-overflow-scrolling: touch');
    assert.deepEqual(missingOverscroll, [], 'scrollable CSS rules missing overscroll-behavior*: contain');

    // Ensure copied/built plugin UI dist/*.css files stay in sync with source touch/overscroll rules.
    for (const pui of PLUGIN_UI_DIRS) {
      const distDir = join(pui, 'dist');
      if (!existsSync(distDir)) continue;
      for (const ent of readdirSync(distDir, { withFileTypes: true })) {
        if (!ent.isFile() || !ent.name.endsWith('.css')) continue;
        const distCss = stripCssComments(readFileSync(join(distDir, ent.name), 'utf8'));
        const distRel = relPath(join(distDir, ent.name));
        assert.doesNotMatch(distCss, /overscroll-behavior(?:-[xy]|-block|-inline)?\s*:\s*none\b/, `${distRel} contains overscroll-behavior: none`);
        const srcRel = relPath(join(pui, ent.name));
        const srcCss = CSS_CACHE.get(srcRel);
        if (srcCss !== undefined) {
          const srcTouch = (srcCss.match(/-webkit-overflow-scrolling\s*:\s*touch\b/g) ?? []).length;
          const distTouch = (distCss.match(/-webkit-overflow-scrolling\s*:\s*touch\b/g) ?? []).length;
          assert.equal(distTouch, srcTouch, `${distRel} is stale relative to ${srcRel} (-webkit-overflow-scrolling: touch count mismatch)`);
        }
      }
    }
  });

  // INV-FOCUS-02: Entering or switching channels/threads on compact (<= 768px) or coarse-pointer
  // viewports must never auto-focus the composer/omnibox or restore overlay-close focus into it.
  it('[INV-FOCUS-02] guards mobile, compact (<=768px), and coarse-pointer viewports against composer auto-focus', async () => {
    for (const [rel, ts] of TS_CACHE) {
      const hasAutofocus = /setAttribute\(\s*['"]autofocus['"]|\.autofocus\s*=/.test(ts);
      if (!hasAutofocus) continue;
      assert.equal(
        rel,
        'packages/swarm/ui/thread.ts',
        `${rel} sets autofocus; only the non-editable thread <aside> container may carry it`,
      );
      assert.match(ts, /createElement\('aside'\)[\s\S]{0,160}tabIndex\s*=\s*-1[\s\S]{0,80}setAttribute\('autofocus'/);
    }

    const helpers = (await import('../components/dist/omnibox_helpers.js')) as {
      SUPPRESS_AUTO_FOCUS_MEDIA: string;
      shouldSuppressAutoFocus: (view?: {
        innerWidth?: number;
        matchMedia?: (q: string) => { matches: boolean };
      } | null) => boolean;
    };
    assert.match(helpers.SUPPRESS_AUTO_FOCUS_MEDIA, /\(pointer:\s*coarse\)/);
    assert.match(helpers.SUPPRESS_AUTO_FOCUS_MEDIA, /\(max-width:\s*768px\)/);
    assert.equal(helpers.shouldSuppressAutoFocus(null), false);
    assert.equal(helpers.shouldSuppressAutoFocus({ innerWidth: 443, matchMedia: () => ({ matches: true }) }), true);
    assert.equal(helpers.shouldSuppressAutoFocus({ innerWidth: 768, matchMedia: () => ({ matches: false }) }), true);
    assert.equal(helpers.shouldSuppressAutoFocus({ innerWidth: 1024, matchMedia: () => ({ matches: true }) }), true);
    assert.equal(helpers.shouldSuppressAutoFocus({ innerWidth: 1440, matchMedia: () => ({ matches: false }) }), false);

    assert.match(readTs('clients/web/core/focus.ts'), /\bsetFocusRestoreGuard\b/);
    for (const rel of ['clients/web/components/omnibox.ts', 'clients/web/components/composer.ts', 'packages/workbench/ui/shell.ts']) {
      assert.match(readTs(rel), /\binstallComposerFocusRestoreGuard\s*\(\s*\)/, `${rel} must install the composer focus-restore guard`);
    }
    for (const rel of [
      'clients/web/components/nav_stack.ts',
      'packages/swarm/ui/bus.ts',
      'packages/swarm/ui/thread.ts',
      'packages/swarm/ui/channel_crud.ts',
      'packages/workbench/ui/shell.ts',
    ]) {
      assert.match(readTs(rel), /\bshouldSuppressAutoFocus\s*\(/, `${rel} must gate navigation/restore focus with shouldSuppressAutoFocus`);
    }
  });

  // INV-COMPOSER-03: Multi-line composer and omnibox inputs keep native scrollbars visually hidden
  // across Firefox/standard (`scrollbar-width: none`) and WebKit/Blink (`::-webkit-scrollbar`).
  it('[INV-COMPOSER-03] hides multi-line scrollbars on <imp-composer> and <imp-omnibox> inputs', () => {
    for (const [rel, sel] of [
      ['clients/web/components/composer.css', '.imp-composer-input'],
      ['clients/web/components/omnibox.css', '.imp-omnibox-input'],
    ] as const) {
      const rules = extractCssRules(readCss(rel));
      assert.ok(
        rules.some((r) => r.selector === sel && /scrollbar-width\s*:\s*none\b/.test(r.body)),
        `${rel} ${sel} must declare scrollbar-width: none`,
      );
      assert.ok(
        rules.some((r) => r.selector === `${sel}::-webkit-scrollbar` && /display\s*:\s*none\b/.test(r.body)),
        `${rel} ${sel}::-webkit-scrollbar must declare display: none`,
      );
    }

    for (const [rel, css] of CSS_CACHE) {
      for (const rule of extractCssRules(css)) {
        if (/\.imp-(?:composer|omnibox)-input(?![\w-])/.test(rule.selector) && !rule.selector.includes('>')) {
          assert.doesNotMatch(
            rule.body,
            /scrollbar-width\s*:\s*(?:auto|thin)\b/,
            `${rel} (${rule.selector}) must not re-enable visible composer/omnibox scrollbars`,
          );
        }
      }
    }
  });

  // INV-COMPOSER-04: Ordered-list block triggers preserve explicit start indices and keep markers
  // inside the omnibox scrollbox so `1. ` / `10. ` are never clipped or corrupted.
  it('[INV-COMPOSER-04] preserves ordered-list markdown triggers, start indices, and unclipped inside markers', async () => {
    const md = (await import('../components/dist/omnibox_markdown.js')) as {
      matchBlockMarkdownTrigger: (text: string, opts: { allowQuote: boolean }) => unknown;
      parseMarkdownBlocks: (text: string) => unknown;
    };
    assert.deepEqual(md.matchBlockMarkdownTrigger('1. ', { allowQuote: true }), { kind: 'ol', raw: '1. ', start: 1 });
    assert.deepEqual(md.matchBlockMarkdownTrigger('10. ', { allowQuote: true }), { kind: 'ol', raw: '10. ', start: 10 });
    assert.equal(md.matchBlockMarkdownTrigger('01. ', { allowQuote: true }), null);
    assert.equal(md.matchBlockMarkdownTrigger('see 1. ', { allowQuote: true }), null);
    assert.deepEqual(md.parseMarkdownBlocks('10. first\n11. second'), [
      { kind: 'ol', start: 10, items: [[{ kind: 'text', text: 'first' }], [{ kind: 'text', text: 'second' }]] },
    ]);

    const omniCss = readCss('clients/web/components/omnibox.css');
    assert.match(omniCss, /\.imp-omnibox-input\s*>\s*ul\s*\{[^}]*list-style\s*:\s*disc\s+inside\b/);
    assert.match(omniCss, /\.imp-omnibox-input\s*>\s*ol\s*\{[^}]*list-style\s*:\s*decimal\s+inside\b/);
  });

  // INV-FEED-05: Bottom-pin uses a generous near-bottom threshold, and message footers never render
  // spurious raw internal `msg-*`/`node-*`/`post-*`/`thread-*` IDs as trailing `about` chips.
  it('[INV-FEED-05] keeps bottom-pin threshold and filters spurious msg-*/node-*/post-*/thread-* footer chips', async () => {
    const scroll = (await import('../components/dist/scroll.js')) as { BOTTOM_THRESHOLD_PX: number };
    assert.equal(scroll.BOTTOM_THRESHOLD_PX, 24);

    const graph = (await import('../../../packages/swarm/ui/dist/graph.js')) as {
      visibleAboutRefs: (
        msg: { id: string; body: string; replyTo: string | null; rootId: string | null; about: readonly string[] },
        knowledge?: ReadonlyMap<string, unknown>,
      ) => readonly string[];
    };
    const knowledge = new Map<string, unknown>([['node-doc-1', { id: 'node-doc-1' }]]);
    const refs = graph.visibleAboutRefs(
      {
        id: 'msg-self',
        body: 'See about:task-inline for details.',
        replyTo: 'msg-parent',
        rootId: 'msg-root',
        about: [
          'msg-self',
          'msg-parent',
          'msg-root',
          'msg-01a299f8-79f2-7596-9ff4-9cacef555505',
          'node:msg-1234',
          'node-1797886288601-18',
          'post-99',
          'thread-7',
          'task-inline',
          'node:task-55',
          'task-55',
          'kn-000123',
          'goal-4',
          'node-doc-1',
        ],
      },
      knowledge,
    );
    assert.deepEqual(refs, ['task-55', 'kn-000123', 'goal-4', 'node-doc-1']);

    const msgBodyTs = readTs('packages/swarm/ui/message_body.ts');
    assert.match(msgBodyTs, /\bvisibleAboutRefs\s*\(/, 'message_body.ts must filter trailing about chips through visibleAboutRefs');
    assert.doesNotMatch(msgBodyTs, /\bmsg\.about\.(?:map|forEach|filter)\b/, 'message_body.ts must not iterate raw msg.about directly');
    for (const rel of ['packages/swarm/ui/feed.ts', 'packages/swarm/ui/thread.ts']) {
      assert.doesNotMatch(readTs(rel), /\bmsg\.about\b/, `${rel} must not bypass visibleAboutRefs with raw msg.about`);
    }
  });

  // INV-SECURITY-06: Zero raw HTML injection sinks or dynamic code evaluation across source and
  // compiled UI modules, and fail-closed markdown/link URL scheme sanitization.
  it('[INV-SECURITY-06] forbids unsafe HTML/eval sinks and blocks dangerous markdown URL schemes', async () => {
    const sinkRe = /\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/;
    const evalRe = /\bnew\s+Function\b|(?<![.\w])eval\s*\(/;
    const violations: string[] = [];

    for (const [rel, ts] of TS_CACHE) {
      if (sinkRe.test(ts)) violations.push(`${rel}: unsafe HTML sink`);
      for (const line of ts.split('\n')) {
        // Allow the typed `CompiledWhen.eval(get: ...)` interface method signature in clients/web/core/key.ts.
        if (rel === 'clients/web/core/key.ts' && /\binterface\s+CompiledWhen\b/.test(line)) continue;
        if (evalRe.test(line)) violations.push(`${rel}: dynamic eval/Function`);
      }
    }

    const distRoots = [
      join(UI_DIR, 'core', 'dist'),
      join(UI_DIR, 'components', 'dist'),
      join(UI_DIR, 'theme', 'dist'),
      ...PLUGIN_UI_DIRS.map((d) => join(d, 'dist')),
    ];
    for (const root of distRoots) {
      if (!existsSync(root)) continue;
      const scanJs = (cur: string): void => {
        for (const ent of readdirSync(cur, { withFileTypes: true })) {
          const p = join(cur, ent.name);
          if (ent.isDirectory()) scanJs(p);
          else if (ent.isFile() && ent.name.endsWith('.js')) {
            const raw = readFileSync(p, 'utf8');
            if (sinkRe.test(raw) && sinkRe.test(stripTsComments(raw))) {
              violations.push(`${relPath(p)}: unsafe HTML sink in dist`);
            }
          }
        }
      };
      scanJs(root);
    }
    assert.deepEqual(violations, []);

    const { sanitizeMarkdownUrl } = (await import('../components/dist/markdown.js')) as {
      sanitizeMarkdownUrl: (raw: string, forImage?: boolean) => string | null;
    };
    const { isSafeUrl } = (await import('../core/dist/format.js')) as {
      isSafeUrl: (raw: string) => boolean;
    };
    for (const bad of [
      '',
      '   ',
      'javascript:alert(1)',
      'JAVASCRIPT:alert(1)',
      'java&#x09;script:alert(1)',
      '&#106;avascript:alert(1)',
      'vbscript:msgbox(1)',
      'data:text/html,<script>alert(1)</script>',
      'data:image/svg+xml,<svg onload=alert(1)>',
      'file:///etc/passwd',
      '//evil.example/x',
      '/\\evil.example/x',
      '\\evil.example/x',
      'https://example.com/\u0000x',
    ]) {
      assert.equal(sanitizeMarkdownUrl(bad, false), null, `link URL must be rejected: ${JSON.stringify(bad)}`);
      assert.equal(sanitizeMarkdownUrl(bad, true), null, `image URL must be rejected: ${JSON.stringify(bad)}`);
    }
    assert.equal(isSafeUrl('javascript:void(0)'), false);
    assert.equal(sanitizeMarkdownUrl('mailto:user@example.com', true), null, 'mailto: forbidden for images');
    assert.equal(sanitizeMarkdownUrl('#anchor', true), null, 'fragment forbidden for images');
    assert.equal(sanitizeMarkdownUrl('https://example.com/a', false), 'https://example.com/a');
    assert.equal(sanitizeMarkdownUrl('http://example.com/a', true), 'http://example.com/a');
    assert.equal(sanitizeMarkdownUrl('/api/attachments/1', true), '/api/attachments/1');
    assert.equal(sanitizeMarkdownUrl('./doc.md', false), './doc.md');
    assert.equal(sanitizeMarkdownUrl('#anchor', false), '#anchor');
    assert.equal(sanitizeMarkdownUrl('mailto:user@example.com', false), 'mailto:user@example.com');
  });

  // INV-DOM-07: Live feeds, scroll containers, and activity previews preserve mounted DOM identity
  // instead of wiping whole trees on updates, and floating controls honor overlay preservation.
  it('[INV-DOM-07] preserves mounted DOM identity (no unsafe container wipes) and overlay-preservation hooks', () => {
    const feedTs = readTs('clients/web/components/feed.ts');
    assert.match(feedTs, /if\s*\(\s*next\s*!==\s*e\.content\s*\)/, 'feed.ts must skip replaceChildren when rendered node identity is unchanged');
    assert.doesNotMatch(feedTs, /\.replaceChildren\(\s*\)/, 'feed.ts must not wipe its mounted container via replaceChildren()');

    for (const rel of [
      'clients/web/components/scroll.ts',
      'packages/swarm/ui/activity_preview.ts',
      'packages/swarm/ui/feed.ts',
      'packages/swarm/ui/thread.ts',
    ]) {
      assert.doesNotMatch(readTs(rel), /\.replaceChildren\(\s*\)/, `${rel} must update in place rather than calling replaceChildren()`);
    }
    assert.doesNotMatch(readTs('clients/web/components/markdown.ts'), /\bthis\.replaceChildren\s*\(/, 'markdown.ts must patch blocks instead of wiping host');

    for (const [rel, ts] of TS_CACHE) {
      assert.doesNotMatch(
        ts,
        /\bdocument\.(?:body|documentElement)\.replaceChildren\s*\(/,
        `${rel} must never wipe document.body or document.documentElement`,
      );
    }
    for (const rel of ['clients/web/components/composer.ts', 'clients/web/components/omnibox.ts', 'clients/web/components/popover.ts']) {
      assert.match(readTs(rel), /data-imp-preserve-overlays/, `${rel} must honor [data-imp-preserve-overlays]`);
    }
  });

  // INV-THEME-08: All component/plugin styling flows through `--imp-*` theme tokens (no hardcoded
  // hex or raw color functions), avoids `100vw` horizontal-overflow traps, and excludes gallery assets.
  it('[INV-THEME-08] enforces theme-token color hygiene, zero 100vw overflow traps, and clean asset manifest', () => {
    const hexRe = /#[0-9a-fA-F]{3,8}\b/;
    const rawColorFnRe = /\b(?:rgb|rgba|hsl|hsla|oklch|oklab|hwb|lch|lab)\s*\(/;
    const colorViolations: string[] = [];
    const vwViolations: string[] = [];

    for (const [rel, css] of CSS_CACHE) {
      const isTokenPalette =
        rel === 'clients/web/theme/tokens.css' ||
        rel === 'clients/web/theme/scales.css' ||
        rel.startsWith('clients/web/theme/themes/');
      if (!isTokenPalette) {
        const hx = css.match(hexRe);
        if (hx) colorViolations.push(`${rel}: hardcoded hex ${hx[0]}`);
        if (!rel.startsWith('clients/web/theme/')) {
          const fn = css.match(rawColorFnRe);
          if (fn) colorViolations.push(`${rel}: raw color function ${fn[0]}`);
        }
      }
      if (/\b100vw\b/.test(css)) vwViolations.push(rel);
    }
    for (const [rel, ts] of TS_CACHE) {
      if (rel === 'clients/web/theme/theme.ts') continue;
      const hx = ts.match(hexRe);
      if (hx) colorViolations.push(`${rel}: hardcoded hex ${hx[0]}`);
    }
    assert.deepEqual(colorViolations, [], 'use --imp-* theme tokens instead of raw colors');
    assert.deepEqual(vwViolations, [], 'avoid 100vw (causes horizontal overflow when scrollbars are present); use 100% / 100dvi');

    const manifest = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    const leaked = Object.keys(manifest.assets).filter((k) => k.includes('gallery') || k.includes('fixture'));
    assert.deepEqual(leaked, [], 'dev gallery/fixture assets must never be packed into asset_manifest.json');
  });
});
