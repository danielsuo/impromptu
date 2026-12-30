// Static, structural, pure-algorithm, CSS/token, LOC, gzip, and manifest tests for Phase 2 M4-B:
// <imp-omnibox>, <imp-feed>, <imp-message>, and <imp-composer>.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/')) {
      const base = specifier.slice(5).replace(/\.js$/, '');
      const p = resolve(dirname(fileURLToPath(import.meta.url)), '..', `${base}.ts`);
      if (existsSync(p)) return { url: pathToFileURL(p).href, shortCircuit: true };
    }
    if ((specifier.startsWith('./') || specifier.startsWith('../')) && context.parentURL) {
      const base = specifier.replace(/\.js$/, '');
      const p = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
      if (existsSync(p)) return { url: pathToFileURL(p).href, shortCircuit: true };
    }
    return nextResolve(specifier, context);
  },
});
if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}
const {
  ENTER_NEWLINE_MEDIA, ImpOmnibox, clearOmniboxPersistence, getOmniboxFrecency, isImeComposing, isOmniboxFocusStroke,
  loadTargetDraft, matchTrigger, prefersEnterNewline, recordOmniboxFrecency, resolveEnterKeyAction,
  resolveEnterKeyHint, saveTargetDraft, scoreFuzzyQuery, watchEnterNewline,
} = await import('../components/omnibox.ts');
const {
  OMNIBOX_FILTER_PILLS, buildPageSearchTagItems, createOmniboxVersionedCache,
  createScopeFilterOps, deleteTextareaRange, groupAndCapOmniboxResults, isInsideMarkdownCode,
  isRangeAfterText, matchOmniboxTrigger, matchSearchTagBackspaceRange, matchTokenBackspaceRange,
  normalizeApplicableSearchQuery, parsePageSearchQuery, pickInitialOmniboxIndex,
  recoverFilterFocus, registerPageSearch, resolveOmniboxInlineInsert, sanitizeNodeSearchTag,
  scoreOmniboxCandidate, scorePageSearchCandidate, setOmniboxPersistenceHost,
  spliceOmniboxInsert, splitOmniboxLabelSpans,
} = await import('../components/omnibox_helpers.ts');
const {
  attachOmniboxMarkdownEditor, isSafeMarkdownUrl, matchBlockMarkdownTrigger, matchFenceOpenLine,
  matchInlineMarkdownTrigger, parseInlineMarkdown, parseMarkdownBlocks,
} = await import('../components/omnibox_markdown.ts');
const { ImpMessage, normalizeMessageTime } = await import('../components/message.ts');
const { attachMessageSelectScope, attachSurfaceLongPress, isUnoccupiedSurface, selectMessageBody, syncMessageAuthor } = await import('../components/message_helpers.ts');
const { hasIcon } = await import('../components/icon.ts');
const { formatDate } = await import('../core/format.ts');
const { eventToStroke } = await import('../core/key.ts');

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const ROOT_DIR = resolve(UI_DIR, '..', '..');
const M4B = ['omnibox', 'feed', 'message', 'composer'] as const;
const MAX_TOTAL_LOC = 1_700;
const MAX_MODULE_GZ_BYTES = 12 * 1024;

function definedThemeTokens(): Set<string> {
  const out = new Set<string>();
  for (const rel of [
    'theme/scales.css', 'theme/tokens.css', 'theme/base.css',
    'theme/themes/default.css', 'theme/themes/warm-paper.css', 'theme/themes/terminal.css',
  ]) {
    const src = readFileSync(join(UI_DIR, rel), 'utf8');
    for (const m of src.matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) out.add(m[1]!);
  }
  // Runtime layout reserved insets defined by clients/web/SPEC.md and clients/web/core/floating.ts.
  for (const rt of ['--imp-reserve-bottom', '--imp-reserve-top', '--imp-reserve-start', '--imp-reserve-end', '--imp-vk-inset', '--imp-transform-origin']) {
    out.add(rt);
  }
  return out;
}

describe('Phase 2 M4-B — static boundaries, LOC, bundle size & prod manifest', () => {
  it('enforces <= 1,700 total TS LOC, <= 12 KiB/module gz, 0 Shadow DOM/innerHTML/any/@ts-*/domain symbols', () => {
    let totalLoc = 0;
    const forbidden = [
      /\battachShadow\b/, /\bshadowRoot\b/, /\binnerHTML\b/, /\bouterHTML\b/,
      /\binsertAdjacentHTML\b/, /\bdocument\.write\b/, /\beval\s*\(/, /\bnew\s+Function\b/,
      /@ts-(?:ignore|expect-error|nocheck)/, /:\s*any\b/, /\bas\s+any\b/,
      /\bwindow\.(?:IMP|TMUX|__IMP)/, /\bfetch\s*\(/, /\bXMLHttpRequest\b/, /\bEventSource\b/,
      /\b(?:channel_read|channel_post|task_create|kanban|swarm|board_id|task_id)\b/i,
      /\bfetch\s*\(|new\s+(?:WebSocket|EventSource)\b/,
    ];
    for (const name of [...M4B, 'omnibox_helpers', 'omnibox_markdown', 'omnibox_search', 'message_helpers'] as const) {
      const tsPath = join(UI_DIR, 'components', `${name}.ts`);
      const ts = readFileSync(tsPath, 'utf8');
      for (const re of forbidden) assert.equal(re.test(ts), false, `${name}.ts matched forbidden ${re}`);
    }
    for (const helper of ['omnibox_helpers', 'omnibox_markdown', 'omnibox_search', 'message_helpers'] as const) {
      const jsPath = join(UI_DIR, 'components', 'dist', `${helper}.js`);
      assert.ok(existsSync(jsPath), `missing ${jsPath}`);
      const gz = gzipSync(readFileSync(jsPath), { level: 9 }).byteLength;
      assert.ok(gz <= MAX_MODULE_GZ_BYTES, `${helper}.js gz ${gz}B exceeds ${MAX_MODULE_GZ_BYTES}B`);
    }
    for (const name of M4B) {
      const tsPath = join(UI_DIR, 'components', `${name}.ts`);
      const jsPath = join(UI_DIR, 'components', 'dist', `${name}.js`);
      const fixPath = join(UI_DIR, 'gallery', 'fixtures', `${name}.fixture.ts`);
      assert.ok(existsSync(tsPath), `missing ${tsPath}`);
      assert.ok(existsSync(jsPath), `missing ${jsPath}`);
      assert.ok(existsSync(fixPath), `missing ${fixPath}`);
      const ts = readFileSync(tsPath, 'utf8');
      totalLoc += ts.split('\n').length - (ts.endsWith('\n') ? 1 : 0);
      const gz = gzipSync(readFileSync(jsPath), { level: 9 }).byteLength;
      assert.ok(gz <= MAX_MODULE_GZ_BYTES, `${name}.js gz ${gz}B exceeds ${MAX_MODULE_GZ_BYTES}B`);
    }
    assert.ok(totalLoc <= MAX_TOTAL_LOC, `total M4-B TS LOC ${totalLoc} exceeds ${MAX_TOTAL_LOC}`);
  });

  it('enforces @layer components + @scope (imp-<name>), 100% defined --imp-* tokens, 0 raw colors/physical/transition:all/!important', () => {
    const tokens = definedThemeTokens();
    const rawColor = /#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch|oklab|lch|lab)\s*\(/;
    const physical = /(?<!-)\b(?:margin|padding|border|inset)-(?:left|right|top|bottom)\b|(?<![-\w])(?:left|right|top|bottom)\s*:|\btext-align\s*:\s*(?:left|right)\b|(?<!-)\b(?:width|height|min-width|max-width|min-height|max-height)\s*:/;
    for (const name of M4B) {
      const css = readFileSync(join(UI_DIR, 'components', `${name}.css`), 'utf8');
      const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '');
      assert.match(stripped, /@layer\s+components\s*\{/, `${name}.css must wrap in @layer components`);
      assert.ok(stripped.includes(`@scope (imp-${name})`), `${name}.css must wrap in @scope (imp-${name})`);
      assert.equal(rawColor.test(stripped), false, `${name}.css contains raw color literal`);
      assert.equal(physical.test(stripped), false, `${name}.css contains physical CSS property`);
      assert.equal(/transition\s*:\s*all\b/.test(stripped), false, `${name}.css contains transition: all`);
      assert.equal(/!important/.test(stripped), false, `${name}.css contains !important`);
      assert.match(stripped, /@media\s*\(forced-colors:\s*active\)/, `${name}.css must support forced-colors`);
      assert.match(stripped, /@media\s*\(prefers-reduced-motion:\s*reduce\)/, `${name}.css must support prefers-reduced-motion`);
      assert.match(stripped, /@media\s*\(any-pointer:\s*coarse\)/, `${name}.css must support coarse touch targets`);
      for (const m of stripped.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
        assert.ok(tokens.has(m[1]!), `${name}.css references undefined token ${m[1]}`);
      }
      const ts = readFileSync(join(UI_DIR, 'components', `${name}.ts`), 'utf8')
        + (name === 'omnibox' ? '\n' + readFileSync(join(UI_DIR, 'components', 'omnibox_helpers.ts'), 'utf8') : '');
      const tsCls = new Set(
        Array.from(ts.matchAll(new RegExp(`\\bimp-${name}-[a-z0-9-]+`, 'g')), (m) => m[0])
          .filter((c) => !ts.includes(`${c}\${`)),
      );
      const cssCls = new Set(Array.from(stripped.matchAll(new RegExp(`\\.(imp-${name}-[a-z0-9-]+)`, 'g')), (m) => m[1]!));
      assert.deepStrictEqual([...tsCls].sort(), [...cssCls].sort(), `${name} TS<->CSS class set mismatch`);
    }
  });

  it('ships all 4 component JS+CSS assets and 0 gallery/fixture entries in prod asset_manifest.json', () => {
    const manifest = JSON.parse(readFileSync(join(ROOT_DIR, 'clients/web/dist/asset_manifest.json'), 'utf8')) as {
      readonly assets: Readonly<Record<string, unknown>>;
    };
    const paths = Object.keys(manifest.assets);
    for (const p of paths) {
      assert.equal(/gallery|\.fixture\./i.test(p), false, `dev fixture leaked into prod manifest: ${p}`);
    }
    for (const name of M4B) {
      assert.ok(paths.some((p) => p.endsWith(`components/${name}.css`) || p.endsWith(`/${name}.css`)), `missing ${name}.css in manifest`);
      assert.ok(paths.some((p) => p.endsWith(`components/dist/${name}.js`) || p.endsWith(`components/${name}.js`)), `missing ${name}.js in manifest`);
    }
    assert.ok(manifest.assets['ui/components/message_helpers.js'], 'missing ui/components/message_helpers.js in manifest');
    assert.ok(manifest.assets['ui/components/omnibox_search.js'], 'missing ui/components/omnibox_search.js in manifest');
    const embedded = readFileSync(join(ROOT_DIR, 'clients/web/dist/embedded_assets.in'), 'utf8');
    assert.ok(embedded.includes('"ui/components/message_helpers.js"'), 'missing ui/components/message_helpers.js in embedded_assets.in');
    assert.ok(embedded.includes('"ui/components/omnibox_search.js"'), 'missing ui/components/omnibox_search.js in embedded_assets.in');
  });
});

describe('Phase 2 M4-B — pure ranking, trigger, frecency, draft, IME & timestamp contracts', () => {
  it('ranks exact > prefix > word-boundary > initials > substring and applies decaying frecency', () => {
    clearOmniboxPersistence();
    const q = 'th';
    const prefix = scoreFuzzyQuery(q, { id: 'a', label: 'Theme Settings' })!;
    const wordBound = scoreFuzzyQuery(q, { id: 'b', label: 'Toggle Theme' })!;
    const initials = scoreFuzzyQuery(q, { id: 'c', label: 'Toggle Help' })!;
    const substr = scoreFuzzyQuery(q, { id: 'd', label: 'Gather Diagnostics' })!;
    const none = scoreFuzzyQuery('zzz', { id: 'e', label: 'Toggle Theme' });
    assert.ok(prefix > wordBound, `prefix ${prefix} > wordBound ${wordBound}`);
    assert.ok(wordBound > initials, `wordBound ${wordBound} > initials ${initials}`);
    assert.ok(initials > substr, `initials ${initials} > substr ${substr}`);
    assert.equal(none, null);

    const t0 = 1_700_000_000_000;
    for (let i = 0; i < 4; i++) recordOmniboxFrecency('cmd:view.theme', t0);
    const fresh = getOmniboxFrecency('cmd:view.theme', t0);
    const stale = getOmniboxFrecency('cmd:view.theme', t0 + 7 * 86_400_000);
    assert.ok(fresh > stale && stale > 0, `expected decaying frecency: fresh=${fresh}, stale=${stale}`);
    const boosted = scoreFuzzyQuery(q, { id: 'b', label: 'Toggle Theme' }, fresh)!;
    const cold = scoreFuzzyQuery(q, { id: 'b2', label: 'Toggle Threads' }, 0)!;
    assert.ok(boosted > cold && boosted > substr);
    clearOmniboxPersistence();
  });

  it('parses strictly leading ?, >, #, / and caret-local @ (and optional inline /) while keeping prose, headings, :, and mid-text >/# quiet', () => {
    const all = new Set(['?', '>', '#', '/', '@'] as const);
    assert.deepEqual(matchTrigger('?', 1, all), { trigger: '?', query: '', start: 0, end: 1 });
    assert.deepEqual(matchTrigger('?quota', 6, all), { trigger: '?', query: 'quota', start: 0, end: 6 });
    assert.deepEqual(matchTrigger('?  agent row', 12, all), { trigger: '?', query: 'agent row', start: 0, end: 12 });
    assert.deepEqual(matchTrigger('?#unread', 8, all), { trigger: '?', query: '#unread', start: 0, end: 8 });
    assert.deepEqual(matchTrigger('>', 1, all), { trigger: '>', query: '', start: 0, end: 1 });
    assert.deepEqual(matchTrigger('>ops', 4, all), { trigger: '>', query: 'ops', start: 0, end: 4 });
    assert.deepEqual(matchTrigger('> ops', 5, all), { trigger: '>', query: 'ops', start: 0, end: 5 });
    assert.deepEqual(matchTrigger('>  imp::flywheel', 16, all), { trigger: '>', query: 'imp::flywheel', start: 0, end: 16 });
    assert.deepEqual(matchTrigger('>tasks', 6, all), { trigger: '>', query: 'tasks', start: 0, end: 6 });
    assert.deepEqual(matchTrigger('#', 1, all), { trigger: '#', query: '', start: 0, end: 1 });
    assert.deepEqual(matchTrigger('#unread', 7, all), { trigger: '#', query: 'unread', start: 0, end: 7 });
    assert.deepEqual(matchTrigger('#waiting:', 9, all), { trigger: '#', query: 'waiting:', start: 0, end: 9 });
    assert.deepEqual(matchTrigger('#waiting:me', 11, all), { trigger: '#', query: 'waiting:me', start: 0, end: 11 });
    assert.deepEqual(matchTrigger('#area:ui', 8, all), { trigger: '#', query: 'area:ui', start: 0, end: 8 });
    assert.deepEqual(matchTrigger('#role:eng/reviewer', 18, all), { trigger: '#', query: 'role:eng/reviewer', start: 0, end: 18 });
    assert.deepEqual(matchTrigger('#waiting:@alice', 15, all), { trigger: '#', query: 'waiting:@alice', start: 0, end: 15 });
    assert.deepEqual(matchTrigger('/th', 3, all), { trigger: '/', query: 'th', start: 0, end: 3 });
    assert.deepEqual(matchTrigger('@mi', 3, all), { trigger: '@', query: 'mi', start: 0, end: 3 });
    assert.deepEqual(matchTrigger('ping @mira now', 10, all), { trigger: '@', query: 'mira', start: 5, end: 10 });
    assert.deepEqual(matchTrigger('#foo @mira', 10, all), { trigger: '@', query: 'mira', start: 5, end: 10 });
    for (const quiet of [
      '',
      'hello world',
      'how are you?',
      'foo ?bar',
      ' ?leading-space',
      '?line1\nline2',
      '# ',
      '# heading',
      '# Heading',
      '##',
      '## Subheading',
      '###sub',
      '#foo bar',
      ' #foo',
      '#!/bin/sh',
      'a#b',
      'foo#bar',
      'https://example.com#anchor',
      'https://x#y',
      '#line1\nline2',
      'line1\n#unread',
      'see #spec',
      ':foo',
      ':split',
      'x > y',
      'a>b',
      ' >ops',
      '>line1\nline2',
      '> quote 1\n> quote 2',
      'line1\n>ops',
      'user@example.com',
      'https://example.com/th',
      'http://x:8080',
      '/line1\nline2',
      'hi /sum',
    ]) {
      assert.equal(matchTrigger(quiet, quiet.length, all, false), null, `expected quiet for ${JSON.stringify(quiet)}`);
    }
    // Without a registered '>' or '#' provider (or in inlineSlash composer mode), leading '>' and '#' stay quiet.
    const noGoOrTag = new Set(['?', '/', '@'] as const);
    for (const s of ['>', '>ops', '> quote', '#', '#foo', '#waiting:me', '#area:ui']) {
      assert.equal(matchTrigger(s, s.length, noGoOrTag, false), null, `expected quiet without provider for ${JSON.stringify(s)}`);
      assert.equal(matchTrigger(s, s.length, all, true), null, `expected quiet in composer for ${JSON.stringify(s)}`);
    }
    assert.deepEqual(matchTrigger('hi /sum', 7, all, true), { trigger: '/', query: 'sum', start: 3, end: 7 });
    // Leading '/' with inlineSlash=true is token-delimited so picked '/summarize ' closes & allows '@mira'.
    assert.deepEqual(matchTrigger('/', 1, all, true), { trigger: '/', query: '', start: 0, end: 1 });
    assert.deepEqual(matchTrigger('/sum', 4, all, true), { trigger: '/', query: 'sum', start: 0, end: 4 });
    assert.equal(matchTrigger('/summarize ', 11, all, true), null);
    assert.deepEqual(matchTrigger('/summarize @mira', 16, all, true), { trigger: '@', query: 'mira', start: 11, end: 16 });
    // Leading '/' with inlineSlash=false (<imp-omnibox>) preserves multi-word command filtering.
    assert.deepEqual(matchTrigger('/toggle theme', 13, all, false), { trigger: '/', query: 'toggle theme', start: 0, end: 13 });
  });

  it('matches macOS Cmd+Shift+P (Shift+Meta+p) & Linux/Win Ctrl+Shift+p and verifies all M4-B icon glyphs', () => {
    const macStroke = eventToStroke({ key: 'P', code: 'KeyP', metaKey: true, shiftKey: true, ctrlKey: false, altKey: false } as KeyboardEvent);
    const winStroke = eventToStroke({ key: 'P', code: 'KeyP', metaKey: false, shiftKey: true, ctrlKey: true, altKey: false } as KeyboardEvent);
    assert.equal(macStroke, 'Shift+Meta+p');
    assert.equal(winStroke, 'Ctrl+Shift+p');
    assert.equal(isOmniboxFocusStroke(macStroke!, true), true);
    assert.equal(isOmniboxFocusStroke(winStroke!, false), true);
    assert.equal(isOmniboxFocusStroke(macStroke!, false), false);
    assert.equal(isOmniboxFocusStroke(winStroke!, true), false);

    for (const name of M4B) {
      for (const rel of [`components/${name}.ts`, `gallery/fixtures/${name}.fixture.ts`]) {
        const src = readFileSync(join(UI_DIR, rel), 'utf8');
        for (const m of src.matchAll(/(?:makeIcon\([^,)]+,\s*|makeBadge\((?:[^,)]+,){4}\s*|icon:\s*)'([a-z0-9-]+)'/g)) {
          assert.equal(hasIcon(m[1]!), true, `${rel} references unregistered icon glyph '${m[1]}'`);
        }
      }
    }
  });

  it('isolates per-target drafts, guards prototype keys, detects IME composition & formats ISO timestamps', () => {
    clearOmniboxPersistence();
    saveTargetDraft('imp.omnibox.drafts.v2', 'default:thread-a', 'draft for A');
    saveTargetDraft('imp.omnibox.drafts.v2', 'default:thread-b', 'draft for B');
    saveTargetDraft('imp.omnibox.drafts.v2', 'default:', 'root draft');
    saveTargetDraft('imp.omnibox.drafts.v2', '__proto__', 'polluted');
    assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'default:thread-a'), 'draft for A');
    assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'default:thread-b'), 'draft for B');
    assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'default:'), 'root draft');
    assert.equal(({} as Record<string, unknown>)['polluted'], undefined);
    saveTargetDraft('imp.omnibox.drafts.v2', 'default:thread-a', '');
    assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'default:thread-a'), '');
    clearOmniboxPersistence();

    // Ephemeral hosts (persist: false) keep drafts/frecency strictly in memory with zero localStorage I/O.
    const prevStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    let storageTouches = 0;
    Object.defineProperty(globalThis, 'localStorage', {
      configurable: true,
      value: {
        getItem: () => { storageTouches += 1; return '{"default:":"leaked"}'; },
        setItem: () => { storageTouches += 1; },
        removeItem: () => { storageTouches += 1; },
      },
    });
    try {
      setOmniboxPersistenceHost({ persist: false });
      assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'default:'), '');
      saveTargetDraft('imp.omnibox.drafts.v2', 'demo:general', 'ephemeral draft');
      assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'demo:general'), 'ephemeral draft');
      recordOmniboxFrecency('demo:cmd', 1_700_000_000_000);
      assert.ok(getOmniboxFrecency('demo:cmd', 1_700_000_000_000) > 0);
      clearOmniboxPersistence();
      assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'demo:general'), '');
      assert.equal(storageTouches, 0, 'persist: false must never read or write localStorage');
    } finally {
      setOmniboxPersistenceHost({ persist: true });
      if (prevStorage) Object.defineProperty(globalThis, 'localStorage', prevStorage);
      else delete (globalThis as Record<string, unknown>)['localStorage'];
    }

    assert.equal(isImeComposing({ isComposing: true, keyCode: 13, key: 'Enter' } as KeyboardEvent), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 229, key: 'Enter' } as KeyboardEvent), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 13, key: 'Process' } as KeyboardEvent), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 13, key: 'Enter' } as KeyboardEvent, true), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 13, key: 'Enter' } as KeyboardEvent, false), false);

    const ts = normalizeMessageTime(Date.UTC(2026, 5, 1, 16, 24, 0));
    assert.equal(ts.iso, '2026-06-01T16:24:00.000Z');
    assert.ok(ts.label.length > 0);
    // Deterministic calendar-day boundary checks via opts ({ now, locale, tz }).
    const msgTodayNow = Date.UTC(2026, 11, 29, 0, 0, 1);
    const msgSameDay = normalizeMessageTime(Date.UTC(2026, 11, 29, 23, 59, 59), { now: msgTodayNow, locale: 'en-US', tz: 'utc' });
    assert.equal(msgSameDay.iso, '2026-12-29T23:59:59.000Z');
    assert.match(msgSameDay.label, /^11:59:59\s*PM$/);
    const msgPrevDay = normalizeMessageTime(Date.UTC(2026, 11, 28, 23, 59, 59), { now: msgTodayNow, locale: 'en-US', tz: 'utc' });
    assert.equal(msgPrevDay.iso, '2026-12-28T23:59:59.000Z');
    assert.match(msgPrevDay.label, /^Mon,\s*Dec\s+28$/);
    assert.ok(!msgPrevDay.label.includes('2026'));
    const msgPriorYear = normalizeMessageTime(Date.UTC(2025, 11, 31, 14, 43, 0), { now: Date.UTC(2026, 0, 1, 0, 0, 1), locale: 'en-US', tz: 'utc' });
    assert.equal(msgPriorYear.iso, '2025-12-31T14:43:00.000Z');
    assert.match(msgPriorYear.label, /^Wed,\s*Dec\s+31,\s*2025$/);
    const msgFutureSkew = normalizeMessageTime(Date.UTC(2026, 11, 30, 0, 5, 0), { now: msgTodayNow, locale: 'en-US', tz: 'utc' });
    assert.match(msgFutureSkew.label, /^12:05:00\s*AM$/);
    // Invalid `now` falls back cleanly to Date.now() without throwing.
    const msgBadNow = normalizeMessageTime(Date.UTC(2026, 5, 1, 16, 24, 0), { now: Number.NaN, locale: 'en-US', tz: 'utc' });
    assert.equal(msgBadNow.iso, '2026-06-01T16:24:00.000Z');
    assert.ok(msgBadNow.label.length > 0);
    assert.deepEqual(normalizeMessageTime(''), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime('just now'), { iso: '', label: 'just now' });
    // Out-of-range finite numeric timestamps (|raw| > 8.64e15) never throw RangeError.
    assert.deepEqual(normalizeMessageTime(1e16), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(-1e16), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(Number.MAX_VALUE), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(Number.NaN), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(Number.POSITIVE_INFINITY), { iso: '', label: '' });
  });

  it('supports ? search, > Go & # Tags triggers, 5 filter pills, multi-token scoring, match spans, category grouping & versioned cache', () => {
    const allowed = new Set(['?', '>', '#', '/', '@'] as const);
    assert.deepEqual(matchOmniboxTrigger('?split dual', 11, allowed), { trigger: '?', query: 'split dual', start: 0, end: 11 });
    assert.deepEqual(matchOmniboxTrigger('> imp::flywheel', 15, allowed), { trigger: '>', query: 'imp::flywheel', start: 0, end: 15 });
    assert.deepEqual(matchOmniboxTrigger('#area:ui', 8, allowed), { trigger: '#', query: 'area:ui', start: 0, end: 8 });
    // Even if an untyped caller passes legacy triggers in the allowed set, they stay inert.
    const legacyAllowed = new Set(['?', '>', '#', '/', '@', ':', '']) as unknown as ReadonlySet<'?' | '>' | '#' | '/' | '@'>;
    for (const s of [':split', 'plain search', 'http://x:8080', '# Heading', '##spec', 'see #spec']) {
      assert.equal(matchOmniboxTrigger(s, s.length, legacyAllowed), null, `legacy/prose trigger must stay inert: ${s}`);
    }
    assert.deepEqual(OMNIBOX_FILTER_PILLS.map((p) => p.trig), ['?', '>', '#', '/', '@']);
    assert.deepEqual(OMNIBOX_FILTER_PILLS.map((p) => p.label), ['? Search', '> Go', '# Tags', '/ Commands', '@ Mentions']);

    // '>' and '#' act as word boundaries so '>imp::flywheel' and '#waiting:me' score strongly on bare queries.
    const goScored = scoreOmniboxCandidate('imp::flywheel', { id: 'go:ch', label: '>imp::flywheel', category: 'Channels' });
    assert.ok(goScored !== null && goScored.score >= 600, `expected word-boundary score >= 600, got ${goScored?.score}`);
    assert.deepEqual(goScored!.spans, [{ start: 1, end: 14 }]);
    const tagScored = scoreOmniboxCandidate('waiting:me', { id: 'tag:chat:waiting:me', label: '#waiting:me', category: 'Chat tags' });
    assert.ok(tagScored !== null && tagScored.score >= 600, `expected # word-boundary score >= 600, got ${tagScored?.score}`);
    assert.deepEqual(tagScored!.spans, [{ start: 1, end: 11 }]);

    const scored = scoreOmniboxCandidate(
      'split dual',
      {
        id: 'layout.split',
        label: 'Split Workbench',
        description: 'Open feed and thread side by side',
        category: 'Layouts',
        keywords: ['dual', 'panes'],
      },
    );
    assert.ok(scored !== null && scored.score > 0);
    assert.ok(scored!.spans.length > 0);
    const segs = splitOmniboxLabelSpans('Split Workbench', scored!.spans);
    assert.equal(segs.some((s) => s.hit && s.text.toLowerCase() === 'split'), true);
    assert.equal(
      scoreOmniboxCandidate('split missing', { id: 'x', label: 'Settings' }),
      null,
    );

    const grouped = groupAndCapOmniboxResults(
      Array.from({ length: 12 }, (_, i) => ({
        item: { id: `c${i}`, label: `Command ${i}`, category: i < 7 ? 'Commands' : 'Layouts' },
        score: 100 - i,
        spans: [],
        groupStart: true,
        groupLabel: 'Stale',
      })),
      { maxPerCategory: 4, maxTotal: 20 },
    );
    assert.equal(grouped.filter((r) => r.item.category === 'Commands').length, 4);
    assert.equal(grouped.filter((r) => r.item.category === 'Layouts').length, 4);
    assert.equal(grouped.filter((r) => r.groupStart).length, 2);
    assert.equal(grouped.every((r) => r.groupLabel === r.item.category), true);
    const singleGroup = groupAndCapOmniboxResults([
      { item: { id: 's0', label: 'Only', category: 'Commands' }, score: 10, spans: [], groupStart: true, groupLabel: 'Stale' },
    ]);
    assert.equal(singleGroup[0]?.groupStart, undefined);
    assert.equal(singleGroup[0]?.groupLabel, undefined);

    let builds = 0;
    let ver = 3;
    const cache = createOmniboxVersionedCache<string>(
      () => {
        builds += 1;
        return [`v${builds}`];
      },
      () => ver,
    );
    assert.deepEqual(cache(), ['v1']);
    assert.deepEqual(cache(), ['v1']);
    ver = 4;
    assert.deepEqual(cache(), ['v2']);
  });

  it('auto-matches inline/block markdown, preserves snake_case & safe URLs, and keeps /command & >command literal (task-6264)', () => {
    // Safe URL policy: https/http/mailto/single-slash allowed; javascript/data/protocol-relative rejected.
    assert.equal(isSafeMarkdownUrl('https://example.com/a_b'), true);
    assert.equal(isSafeMarkdownUrl('http://localhost:7700/'), true);
    assert.equal(isSafeMarkdownUrl('mailto:hi@example.com'), true);
    assert.equal(isSafeMarkdownUrl('/docs/readme'), true);
    assert.equal(isSafeMarkdownUrl('javascript:alert(1)'), false);
    assert.equal(isSafeMarkdownUrl('JAVASCRIPT:void(0)'), false);
    assert.equal(isSafeMarkdownUrl('data:text/html,<svg/onload=alert(1)>'), false);
    assert.equal(isSafeMarkdownUrl('//evil.example/phish'), false);

    // Inline triggers.
    assert.equal(matchInlineMarkdownTrigger('**bold**')?.tag, 'strong');
    assert.equal(matchInlineMarkdownTrigger('hello **bold text**')?.text, 'bold text');
    assert.equal(matchInlineMarkdownTrigger('hello __bold__')?.tag, 'strong');
    assert.equal(matchInlineMarkdownTrigger('foo__bar__'), null, 'mid-word __ must not match');
    assert.equal(matchInlineMarkdownTrigger('*em*')?.tag, 'em');
    assert.equal(matchInlineMarkdownTrigger('**bold*'), null, 'typing **bold** must not prematurely trigger *italic*');
    assert.equal(matchInlineMarkdownTrigger('_em_')?.tag, 'em');
    assert.equal(matchInlineMarkdownTrigger('see _note_')?.text, 'note');
    assert.equal(matchInlineMarkdownTrigger('snake_case_'), null, 'snake_case must never trigger _italic_');
    assert.equal(matchInlineMarkdownTrigger('foo_bar_baz'), null, 'snake_case_names must stay plain text');
    assert.equal(matchInlineMarkdownTrigger('https://example.com/a_b_c'), null, 'URL underscores must stay plain text');
    assert.equal(matchInlineMarkdownTrigger('~~gone~~')?.tag, 's');
    assert.equal(matchInlineMarkdownTrigger('`code`')?.tag, 'code');
    assert.equal(matchInlineMarkdownTrigger('```'), null, 'triple backtick must not trigger inline code');
    const lk = matchInlineMarkdownTrigger('see [docs](https://example.com)');
    assert.equal(lk?.tag, 'a');
    assert.equal(lk?.text, 'docs');
    assert.equal(lk?.href, 'https://example.com');
    assert.equal(matchInlineMarkdownTrigger('[xss](javascript:alert(1))'), null);

    // Block triggers & fenced code opener.
    assert.equal(matchBlockMarkdownTrigger('- ', { allowQuote: true })?.kind, 'ul');
    assert.equal(matchBlockMarkdownTrigger('* ', { allowQuote: true })?.kind, 'ul');
    assert.equal(matchBlockMarkdownTrigger('1. ', { allowQuote: true })?.kind, 'ol');
    assert.equal(matchBlockMarkdownTrigger('# ', { allowQuote: true })?.kind, 'h1');
    assert.equal(matchBlockMarkdownTrigger('## ', { allowQuote: true })?.kind, 'h2');
    assert.equal(matchBlockMarkdownTrigger('### ', { allowQuote: true })?.kind, 'h3');
    assert.equal(matchBlockMarkdownTrigger('> ', { allowQuote: true })?.kind, 'blockquote');
    assert.equal(matchBlockMarkdownTrigger('> ', { allowQuote: false }), null);
    assert.equal(matchBlockMarkdownTrigger('>theme', { allowQuote: true }), null);
    assert.deepEqual(matchFenceOpenLine('```'), { lang: '' });
    assert.deepEqual(matchFenceOpenLine('```ts'), { lang: 'ts' });
    assert.equal(matchFenceOpenLine('```not lang'), null);

    // Parse blocks & inline round-trip invariants.
    assert.deepEqual(parseInlineMarkdown('snake_case_names stay plain'), [{ kind: 'text', text: 'snake_case_names stay plain' }]);
    const blocks = parseMarkdownBlocks('# Title\n- **a** and _b_\n```ts\nconst **raw** = 1;\n```\n> quote');
    assert.equal(blocks[0]?.kind, 'h1');
    assert.equal(blocks[1]?.kind, 'ul');
    assert.equal(blocks[2]?.kind, 'pre');
    assert.equal(blocks[2]?.lang, 'ts');
    assert.equal(blocks[2]?.code, 'const **raw** = 1;');
    assert.equal(blocks[3]?.kind, 'blockquote');
    // Leading /command and >command remain strictly literal text.
    const cmdBlocks = parseMarkdownBlocks('/say **raw**');
    assert.deepEqual(cmdBlocks, [{ kind: 'p', inlines: [{ kind: 'text', text: '/say **raw**' }] }]);
    const palBlocks = parseMarkdownBlocks('>theme');
    assert.deepEqual(palBlocks, [{ kind: 'p', inlines: [{ kind: 'text', text: '>theme' }] }]);
  });

  it('task-6336: <imp-feed> has zero synthetic JS overscroll wrappers, cancelOverscroll, or non-passive touch listeners', () => {
    const feedTs = readFileSync(join(UI_DIR, 'components', 'feed.ts'), 'utf8');
    const feedCss = readFileSync(join(UI_DIR, 'components', 'feed.css'), 'utf8');
    assert.equal(/imp-feed-clip|imp-feed-bounce|overscrollClip|overscrollTarget|cancelOverscroll/.test(feedTs), false);
    assert.equal(/imp-feed-clip|imp-feed-bounce/.test(feedCss), false);
    assert.equal(/passive\s*:\s*false/.test(feedTs), false);
  });

  it('task-31: resolves mobile/coarse-pointer Enter to newline + enterkeyhint="enter", preserves desktop/Mod+Enter/IME & dynamic media changes', () => {
    const base = {
      key: 'Enter', shiftKey: false, metaKey: false, ctrlKey: false, altKey: false, isComposing: false, keyCode: 13,
    };
    // Desktop fine-pointer: bare Enter submits, Shift+Enter inserts newline, Cmd/Ctrl+Enter submits.
    assert.equal(resolveEnterKeyAction(base, { enterNewline: false }), 'submit');
    assert.equal(resolveEnterKeyAction({ ...base, shiftKey: true }, { enterNewline: false }), 'newline');
    assert.equal(resolveEnterKeyAction({ ...base, metaKey: true }, { enterNewline: false }), 'submit');
    assert.equal(resolveEnterKeyAction({ ...base, ctrlKey: true }, { enterNewline: false }), 'submit');
    assert.equal(resolveEnterKeyAction({ ...base, metaKey: true, ctrlKey: true }, { enterNewline: false }), 'none');
    assert.equal(resolveEnterKeyAction({ ...base, metaKey: true, shiftKey: true }, { enterNewline: false }), 'none');
    assert.equal(resolveEnterKeyAction({ ...base, altKey: true }, { enterNewline: false }), 'none');
    assert.equal(resolveEnterKeyAction({ ...base, key: 'a' }, { enterNewline: false }), 'none');

    // Mobile / coarse-pointer (or submit-key="mod-enter"): bare Enter & Shift+Enter insert newline; Cmd/Ctrl+Enter submits.
    assert.equal(resolveEnterKeyAction(base, { enterNewline: true }), 'newline');
    assert.equal(resolveEnterKeyAction({ ...base, shiftKey: true }, { enterNewline: true }), 'newline');
    assert.equal(resolveEnterKeyAction({ ...base, metaKey: true }, { enterNewline: true }), 'submit');
    assert.equal(resolveEnterKeyAction({ ...base, ctrlKey: true }, { enterNewline: true }), 'submit');
    assert.equal(resolveEnterKeyAction({ ...base, metaKey: true, ctrlKey: true }, { enterNewline: true }), 'none');
    assert.equal(resolveEnterKeyAction({ ...base, ctrlKey: true, shiftKey: true }, { enterNewline: true }), 'none');
    assert.equal(resolveEnterKeyAction({ ...base, altKey: true }, { enterNewline: true }), 'none');

    // IME composition (isComposing, keyCode 229, Process, active session) never submits or inserts synthetic newline on any device.
    for (const enterNewline of [false, true]) {
      for (const mods of [{}, { ctrlKey: true }, { metaKey: true }]) {
        assert.equal(resolveEnterKeyAction({ ...base, ...mods, isComposing: true }, { enterNewline }), 'none');
        assert.equal(resolveEnterKeyAction({ ...base, ...mods, keyCode: 229 }, { enterNewline }), 'none');
        assert.equal(resolveEnterKeyAction({ ...base, ...mods, key: 'Process' }, { enterNewline }), 'none');
        assert.equal(resolveEnterKeyAction({ ...base, ...mods }, { enterNewline, composing: true }), 'none');
      }
    }

    // enterkeyhint mapping: never 'send' when bare Enter inserts newline.
    assert.equal(resolveEnterKeyHint({ enterNewline: false }), 'send');
    assert.equal(resolveEnterKeyHint({ enterNewline: true }), 'enter');
    assert.equal(resolveEnterKeyHint({ enterNewline: false, popupAction: true }), 'go');
    assert.equal(resolveEnterKeyHint({ enterNewline: true, popupAction: true }), 'go');
    assert.equal(resolveEnterKeyHint({ enterNewline: true, popupAction: false }), 'enter');

    // Media query contract covers coarse primary pointer, no-hover touch, and compact (<768px) touch without matching desktop touch laptops.
    assert.ok(ENTER_NEWLINE_MEDIA.includes('(pointer: coarse)'));
    assert.ok(ENTER_NEWLINE_MEDIA.includes('(hover: none) and (any-pointer: coarse)'));
    assert.ok(ENTER_NEWLINE_MEDIA.includes('(max-width: 767.98px) and (any-pointer: coarse)'));
    assert.equal(ENTER_NEWLINE_MEDIA.split(',').map((s) => s.trim()).includes('(any-pointer: coarse)'), false);

    // prefersEnterNewline & watchEnterNewline handle missing matchMedia, live flips, and AbortSignal teardown.
    assert.equal(prefersEnterNewline(null), false);
    assert.equal(prefersEnterNewline({}), false);
    let matches = false;
    const seenQueries: string[] = [];
    const listeners = new Set<() => void>();
    const fakeView = {
      matchMedia: (q: string) => {
        seenQueries.push(q);
        return {
          matches,
          addEventListener: (_type: 'change', fn: () => void, opts?: AddEventListenerOptions) => {
            listeners.add(fn);
            opts?.signal?.addEventListener('abort', () => listeners.delete(fn), { once: true });
          },
        };
      },
    };
    const ac = new AbortController();
    let flips = 0;
    watchEnterNewline(fakeView, () => { flips++; }, ac.signal);
    assert.equal(prefersEnterNewline(fakeView), false);
    matches = true;
    for (const fn of listeners) fn();
    assert.equal(prefersEnterNewline(fakeView), true);
    assert.equal(flips, 1);
    ac.abort();
    assert.equal(listeners.size, 0);
    assert.ok(seenQueries.every((q) => q === ENTER_NEWLINE_MEDIA));

    // All message composer surfaces share the helper (no hardcoded enterkeyhint="send" or unguarded bare-Enter submit).
    for (const rel of ['components/omnibox.ts', 'components/composer.ts']) {
      const src = readFileSync(join(UI_DIR, rel), 'utf8');
      assert.equal(/setAttribute\(\s*['"]enterkeyhint['"]\s*,\s*['"]send['"]/.test(src), false, `${rel} hardcodes enterkeyhint="send"`);
      assert.ok(src.includes('resolveEnterKeyAction('), `${rel} must use resolveEnterKeyAction`);
      assert.ok(src.includes('watchEnterNewline('), `${rel} must watch dynamic media changes`);
    }
    const wbOmni = readFileSync(join(ROOT_DIR, 'packages/workbench/ui/omnibox.ts'), 'utf8');
    assert.ok(wbOmni.includes('resolveEnterKeyAction('), 'workbench/ui/omnibox.ts must gate attachment/slash Enter via resolveEnterKeyAction');
  });

  it('task-39: preserves ordered-list start numbers, rejects leading-zero/oversized/mid-line triggers, and keeps list markers inside scrollbox', () => {
    assert.deepEqual(matchBlockMarkdownTrigger('1. ', { allowQuote: true }), { kind: 'ol', raw: '1. ', start: 1 });
    assert.deepEqual(matchBlockMarkdownTrigger('2. ', { allowQuote: true }), { kind: 'ol', raw: '2. ', start: 2 });
    assert.deepEqual(matchBlockMarkdownTrigger('10. ', { allowQuote: true }), { kind: 'ol', raw: '10. ', start: 10 });
    assert.deepEqual(matchBlockMarkdownTrigger('0. ', { allowQuote: true }), { kind: 'ol', raw: '0. ', start: 0 });
    assert.equal(matchBlockMarkdownTrigger('01. ', { allowQuote: true }), null);
    assert.equal(matchBlockMarkdownTrigger('1234567890. ', { allowQuote: true }), null);
    assert.equal(matchBlockMarkdownTrigger('see 1. ', { allowQuote: true }), null);

    assert.deepEqual(parseMarkdownBlocks('1. foo\n2. bar'), [
      { kind: 'ol', items: [[{ kind: 'text', text: 'foo' }], [{ kind: 'text', text: 'bar' }]] },
    ]);
    assert.deepEqual(parseMarkdownBlocks('10. foo\n11. bar'), [
      { kind: 'ol', start: 10, items: [[{ kind: 'text', text: 'foo' }], [{ kind: 'text', text: 'bar' }]] },
    ]);
    assert.deepEqual(parseMarkdownBlocks('1. foo\n5. bar\n01. baz'), [
      { kind: 'ol', items: [[{ kind: 'text', text: 'foo' }]] },
      { kind: 'ol', start: 5, items: [[{ kind: 'text', text: 'bar' }]] },
      { kind: 'p', inlines: [{ kind: 'text', text: '01. baz' }] },
    ]);

    const omniCss = readFileSync(join(UI_DIR, 'components', 'omnibox.css'), 'utf8');
    assert.match(omniCss, /\.imp-omnibox-input\s*>\s*ul\s*\{\s*list-style:\s*disc inside;/);
    assert.match(omniCss, /\.imp-omnibox-input\s*>\s*ol\s*\{\s*list-style:\s*decimal inside;/);
  });

  it('task-75: resolves Backspace token-body deletion ranges for all active triggers and rejects non-tokens/code', () => {
    const omni = new Set(['?', '>', '#', '/', '@'] as const);
    const comp = new Set(['@', '/'] as const);
    const apply = (s: string, caret = s.length, allowed: ReadonlySet<'?' | '>' | '#' | '/' | '@'> = omni, inlineSlash = false): string | null => {
      const r = matchTokenBackspaceRange(s, caret, caret, allowed, inlineSlash);
      return r ? `${s.slice(0, r.start)}${s.slice(r.end)}` : null;
    };

    // Active omnibox triggers: @, /, ? (including hyphenated, dotted, and namespaced identifiers).
    assert.equal(apply('@worker'), '@');
    assert.equal(apply('@w'), '@');
    assert.equal(apply('@worker-task-1'), '@');
    assert.equal(apply('@role:worker'), '@');
    assert.equal(apply('@imp::flywheel'), '@');
    assert.equal(apply('hi @worker-task-1'), 'hi @');
    assert.equal(apply('hi\u00a0@worker'), 'hi\u00a0@');
    assert.equal(apply('line1\n@worker'), 'line1\n@');
    assert.equal(apply('1. @worker'), '1. @');
    assert.equal(apply('hi @worker there', 10), 'hi @ there');
    assert.equal(apply('hi @worker, thanks', 10), 'hi @, thanks');
    assert.equal(apply('hi @worker: thanks', 10), 'hi @: thanks');
    assert.equal(apply('hi @worker. done', 10), 'hi @. done');
    assert.equal(apply('/help'), '/');
    assert.equal(apply('/mark-read'), '/');
    assert.equal(apply('/theme dark', 6), '/ dark');
    assert.equal(apply('?split'), '?');
    assert.equal(apply('?imp::flywheel'), '?');
    assert.equal(apply('>ops'), '>');
    assert.equal(apply('>imp::flywheel'), '>');
    assert.equal(apply('#unread'), '#');
    assert.equal(apply('#waiting:me'), '#');
    assert.equal(apply('#area:ui'), '#');
    assert.equal(apply('#waiting:role:eng/reviewer'), '#');
    assert.equal(apply('#waiting:@alice'), '#');
    // Inline slash is active only in <imp-composer> (inlineSlash = true).
    assert.equal(apply('see /help', 9, omni, false), null);
    assert.equal(apply('see /help', 9, comp, true), 'see /');
    assert.equal(apply('hi @role:lead', 13, comp, true), 'hi @');
    assert.equal(apply('?split', 6, comp, true), null);
    assert.equal(apply('>ops', 4, omni, true), null);
    assert.equal(apply('#unread', 7, omni, true), null);
    // Unregistered @, >, and # providers stay inert in standalone omnibox.
    assert.equal(apply('@worker', 7, new Set(['?', '/'] as const)), null);
    assert.equal(apply('>ops', 4, new Set(['?', '/'] as const)), null);
    assert.equal(apply('#unread', 7, new Set(['?', '/'] as const)), null);

    // Bare trigger (second Backspace), trailing space, trailing punctuation, and arguments delete 1 char normally.
    for (const s of ['', '@', '/', '?', '>', '#', 'hi @', '@worker ', '@worker\u00a0', '/help ', '?split ', '>ops ', '> ops', '> quoted', '#unread ', '#waiting:', '# Heading', '#foo bar', '@worker,', '@worker.', '@worker:', '/theme dark', '?split dual', '? split', '1. ', '- ', '> ', '# ']) {
      assert.equal(apply(s), null, `expected normal Backspace for ${JSON.stringify(s)}`);
    }
    // Mid-token caret and non-collapsed selection stay untouched.
    assert.equal(apply('@worker', 4), null);
    assert.equal(apply('@worker-task-1', 7), null);
    assert.equal(apply('@role:worker', 5), null);
    assert.equal(apply('@imp::flywheel', 4), null);
    assert.equal(apply('@a.b', 2), null);
    assert.equal(apply('/foo/bar', 4), null);
    assert.equal(matchTokenBackspaceRange('@worker', 4, 7, omni), null);
    assert.equal(matchTokenBackspaceRange('@worker', 0, 7, omni), null);

    // Emails, URLs, paths, doubled sigils, and retired/inert legacy trigger (:) stay untouched.
    const legacy = new Set(['?', '>', '#', '/', '@', ':']) as unknown as ReadonlySet<'?' | '>' | '#' | '/' | '@'>;
    for (const s of ['user@example.com', 'https://a.b/path', 'https://x#y', 'foo#bar', 'http://x:8080', 'foo/bar', './foo', '../bar', '/usr/local/bin', '//comment', '@@worker', '???', '>>>', '///', '##sub', '###', '/help\nmore', '>ops\nmore', '#unread\nmore', 'line1\n#unread', ':split']) {
      assert.equal(apply(s, s.length, legacy, false), null, `expected non-match (omnibox) for ${JSON.stringify(s)}`);
      assert.equal(apply(s, s.length, legacy, true), null, `expected non-match (composer) for ${JSON.stringify(s)}`);
    }

    // Markdown inline code spans (closed & unclosed same-line) and fenced code blocks (``` / ~~~).
    assert.equal(apply('`@worker`'), null);
    assert.equal(apply('`@worker'), null);
    assert.equal(apply('`foo @worker'), null);
    assert.equal(apply('`foo @worker`', 12), null);
    assert.equal(apply('``foo @worker'), null);
    assert.equal(apply('```\n@worker'), null);
    assert.equal(apply('```ts\n@worker\n```', 13), null);
    assert.equal(apply('~~~\n/help', 9, comp, true), null);
    assert.equal(apply('`a` @worker'), '`a` @');
    assert.equal(apply('``a`b`` @worker'), '``a`b`` @');
    assert.equal(apply('it`s\n@worker'), 'it`s\n@');
    assert.equal(apply('```\ncode\n```\n@worker'), '```\ncode\n```\n@');
    assert.equal(isInsideMarkdownCode('foo `bar\n@worker`', 9), true);
    assert.equal(isInsideMarkdownCode('plain text', 5), false);

    // DOM text-boundary guard & textarea deletion helper (execCommand preferred, setRangeText fallback).
    const txt = (v: string, prev: unknown = null) => ({ nodeType: 3, nodeValue: v, previousSibling: prev });
    assert.equal(isRangeAfterText({ startContainer: txt('@worker'), startOffset: 7 } as unknown as Range), true);
    assert.equal(isRangeAfterText({ startContainer: txt(' hi', txt('@worker')), startOffset: 0 } as unknown as Range), true);
    assert.equal(isRangeAfterText({ startContainer: txt(' hi', null), startOffset: 0 } as unknown as Range), false);
    assert.equal(isRangeAfterText({ startContainer: txt('\u200B'), startOffset: 1 } as unknown as Range), false);
    assert.equal(isRangeAfterText({ startContainer: txt('\u200Bfoo'), startOffset: 1 } as unknown as Range), false);
    assert.equal(isRangeAfterText({ startContainer: { nodeType: 1, childNodes: [{ nodeType: 1 }] }, startOffset: 1 } as unknown as Range), false);
    assert.equal(isRangeAfterText({ startContainer: { nodeType: 1, childNodes: [txt('@worker')] }, startOffset: 1 } as unknown as Range), true);

    const makeTa = (execOk: boolean) => {
      const ta = {
        value: 'hi @worker',
        selectionStart: 10,
        selectionEnd: 10,
        ownerDocument: null as unknown as Document,
        setSelectionRange(s: number, e: number) { ta.selectionStart = s; ta.selectionEnd = e; },
        setRangeText(rep: string, s: number, e: number) {
          ta.value = `${ta.value.slice(0, s)}${rep}${ta.value.slice(e)}`;
          ta.selectionStart = ta.selectionEnd = s + rep.length;
        },
      };
      ta.ownerDocument = {
        activeElement: ta,
        execCommand(cmd: string) {
          if (!execOk || cmd !== 'delete') return false;
          ta.setRangeText('', ta.selectionStart, ta.selectionEnd);
          return true;
        },
      } as unknown as Document;
      return ta;
    };
    const taExec = makeTa(true);
    assert.equal(deleteTextareaRange(taExec as unknown as HTMLTextAreaElement, 4, 10), true);
    assert.equal(taExec.value, 'hi @');
    assert.equal(taExec.selectionStart, 4);
    const taFallback = makeTa(false);
    assert.equal(deleteTextareaRange(taFallback as unknown as HTMLTextAreaElement, 4, 10), false);
    assert.equal(taFallback.value, 'hi @');
    assert.equal(taFallback.selectionStart, 4);
  });

  it('task-79: separates unoccupied message-row surface from text glyphs/interactive children and cancels long-press cleanly', async () => {
    type Rect = { left: number; top: number; right: number; bottom: number; width: number; height: number };
    const mkRect = (left: number, top: number, right: number, bottom: number): Rect => ({
      left, top, right, bottom, width: right - left, height: bottom - top,
    });
    const matchSimple = (el: FakeEl, raw: string): boolean => {
      const s = raw.trim();
      if (!s) return false;
      if (s === '*') return true;
      if (s.includes('>')) {
        const [pSel, cSel] = s.split('>') as [string, string];
        return Boolean(el.parentElement && matchSimple(el.parentElement, pSel) && matchSimple(el, cSel));
      }
      if (s === '[contenteditable]:not([contenteditable="false"])') {
        return el.attrs.has('contenteditable') && el.attrs.get('contenteditable') !== 'false';
      }
      const attrEq = /^\[([^=\]]+)="([^"]*)"\]$/.exec(s);
      if (attrEq) return el.attrs.get(attrEq[1]!) === attrEq[2];
      const tagAttr = /^([a-z0-9-]+)?\[([^=\]]+)\]$/.exec(s);
      if (tagAttr) return (!tagAttr[1] || el.tag === tagAttr[1]) && el.attrs.has(tagAttr[2]!);
      if (s.startsWith('.')) return el.classes.has(s.slice(1));
      return el.tag === s.toLowerCase();
    };
    type Listener = (ev: Record<string, unknown>) => void;
    class FakeBus {
      private readonly map = new Map<string, Set<Listener>>();
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let set = this.map.get(type);
        if (!set) { set = new Set(); this.map.set(type, set); }
        set.add(fn);
        opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
      }
      emit(type: string, init: Record<string, unknown> = {}): { defaultPrevented: boolean; stopped: boolean } {
        let defaultPrevented = false;
        let stopped = false;
        let stopImm = false;
        const ev: Record<string, unknown> = {
          ...init,
          preventDefault: () => { defaultPrevented = true; },
          stopPropagation: () => { stopped = true; },
          stopImmediatePropagation: () => { stopped = true; stopImm = true; },
        };
        for (const fn of Array.from(this.map.get(type) ?? [])) {
          fn(ev);
          if (stopImm) break;
        }
        return { defaultPrevented, stopped };
      }
      count(type: string): number { return this.map.get(type)?.size ?? 0; }
    }
    class FakeText {
      readonly nodeType = 3;
      readonly nodeValue: string;
      readonly rects: Rect[];
      parentElement: FakeEl | null = null;
      constructor(nodeValue: string, rects: Rect[]) {
        this.nodeValue = nodeValue;
        this.rects = rects;
      }
    }
    class FakeEl extends FakeBus {
      readonly nodeType = 1;
      readonly ownerDocument: FakeDoc;
      readonly tag: string;
      readonly rects: Rect[];
      readonly classes = new Set<string>();
      readonly attrs = new Map<string, string>();
      readonly dataset: Record<string, string> = {};
      readonly childNodes: Array<FakeEl | FakeText> = [];
      parentElement: FakeEl | null = null;
      isConnected = true;
      constructor(
        ownerDocument: FakeDoc,
        tag: string,
        rects: Rect[] = [],
        opts?: { cls?: string; attrs?: Record<string, string> },
      ) {
        super();
        this.ownerDocument = ownerDocument;
        this.tag = tag;
        this.rects = rects;
        if (opts?.cls) for (const c of opts.cls.split(/\s+/)) if (c) this.classes.add(c);
        if (opts?.attrs) for (const [k, v] of Object.entries(opts.attrs)) this.attrs.set(k, v);
      }
      add<T extends FakeEl | FakeText>(child: T): T {
        child.parentElement = this;
        this.childNodes.push(child);
        return child;
      }
      contains(node: unknown): boolean {
        let cur = node as FakeEl | FakeText | null;
        while (cur) {
          if (cur === this) return true;
          cur = cur.parentElement;
        }
        return false;
      }
      matches(sel: string): boolean { return sel.split(',').some((part) => matchSimple(this, part)); }
      closest(sel: string): FakeEl | null {
        let cur: FakeEl | null = this;
        while (cur) {
          if (cur.matches(sel)) return cur;
          cur = cur.parentElement;
        }
        return null;
      }
      getClientRects(): Rect[] { return this.rects; }
    }
    let selText = '';
    let selAnchor: unknown = null;
    let selCleared = 0;
    const win = Object.assign(new FakeBus(), {
      getSelection: () => ({
        isCollapsed: selText.length === 0,
        rangeCount: selText.length > 0 || selAnchor ? 1 : 0,
        anchorNode: selAnchor,
        focusNode: selAnchor,
        toString: () => selText,
        removeAllRanges: () => { selText = ''; selAnchor = null; selCleared += 1; },
      }),
    });
    class FakeDoc extends FakeBus {
      hidden = false;
      readonly defaultView = win;
      createRange(): { setStart: (n: FakeText, o: number) => void; setEnd: (n: FakeText, o: number) => void; getClientRects: () => Rect[] } {
        let cur: FakeText | null = null;
        return {
          setStart: (n) => { cur = n; },
          setEnd: () => undefined,
          getClientRects: () => cur?.rects ?? [],
        };
      }
    }

    const doc = new FakeDoc();
    const host = new FakeEl(doc, 'div', [mkRect(0, 0, 400, 300)]);
    const row = host.add(new FakeEl(doc, 'article', [mkRect(0, 0, 400, 140)], { cls: 'row' }));
    const header = row.add(new FakeEl(doc, 'div', [mkRect(50, 8, 380, 28)], { cls: 'imp-message-header' }));
    const author = header.add(new FakeEl(doc, 'span', [mkRect(50, 8, 110, 28)], { cls: 'imp-message-author' }));
    const authorBadge = header.add(new FakeEl(doc, 'imp-badge', [mkRect(114, 10, 152, 26)], { cls: 'imp-message-author-badge', attrs: { 'data-part': 'author-badge' } }));
    const avatar = row.add(new FakeEl(doc, 'imp-avatar', [mkRect(12, 8, 36, 32)], { cls: 'imp-message-avatar' }));
    const prov = header.add(new FakeEl(doc, 'span', [mkRect(160, 8, 210, 28)], { attrs: { 'data-part': 'provenance' } }));
    const md = row.add(new FakeEl(doc, 'imp-markdown', [mkRect(50, 32, 380, 110)], { cls: 'imp-message-body' }));
    const p = md.add(new FakeEl(doc, 'p', [mkRect(50, 32, 380, 72)]));
    // Wrapped 2-line paragraph: line 1 full-ish (50..340), line 2 short (50..130).
    p.add(new FakeText('  Hello wrapped\nshort  ', [mkRect(50, 32, 340, 50), mkRect(50, 52, 130, 70)]));
    const link = p.add(new FakeEl(doc, 'a', [mkRect(140, 52, 180, 70)], { attrs: { href: 'https://example.com' } }));
    const code = md.add(new FakeEl(doc, 'imp-code-block', [mkRect(50, 80, 380, 108)]));
    const atts = row.add(new FakeEl(doc, 'div', [mkRect(50, 112, 380, 136)], { attrs: { 'data-slot': 'attachments' } }));
    const attItem = atts.add(new FakeEl(doc, 'div', [mkRect(50, 112, 120, 136)]));
    const outside = new FakeEl(doc, 'div', [mkRect(0, 200, 100, 220)]);

    const hit = (t: unknown, x: number, y: number): boolean =>
      isUnoccupiedSurface(row as unknown as Element, t as EventTarget, x, y);

    // Unoccupied surfaces -> true.
    assert.equal(hit(row, 4, 20), true, 'row padding');
    assert.equal(hit(header, 300, 18), true, 'header trailing gap');
    assert.equal(hit(p, 260, 60), true, 'trailing whitespace beside short wrapped line 2');
    assert.equal(hit(md, 200, 76), true, 'gap between paragraph and code block');
    assert.equal(hit(atts, 240, 124), true, 'empty space beside attachment');

    // Text glyphs (incl. padding) & distinct/interactive targets -> false.
    assert.equal(hit(p, 100, 40), false, 'line 1 text glyph');
    assert.equal(hit(p, 100, 60), false, 'line 2 text glyph');
    assert.equal(hit(p, 133, 60), false, 'within horizontal text jitter pad');
    assert.equal(hit(p, 142, 60), false, 'inline link child rect');
    assert.equal(hit(link, 160, 60), false, 'link element');
    assert.equal(hit(author, 80, 18), false, 'author label');
    assert.equal(hit(authorBadge, 130, 18), false, 'author badge');
    assert.equal(hit(avatar, 24, 20), false, 'avatar');
    assert.equal(hit(prov, 180, 18), false, 'provenance chip');
    assert.equal(hit(code, 200, 90), false, 'code block');
    assert.equal(hit(attItem, 80, 120), false, 'attachment child');
    assert.equal(hit(outside, 10, 210), false, 'outside root');
    assert.equal(hit(row, Number.NaN, 10), false, 'non-finite coords');

    // Delegated long-press lifecycle.
    const ac = new AbortController();
    const fired: Array<{ x: number; y: number; pt: string }> = [];
    const handle = attachSurfaceLongPress(host as unknown as HTMLElement, {
      signal: ac.signal,
      rowSelector: '.row',
      pressingDataKey: 'rxPressing',
      delayMs: 25,
      moveSlopPx: 9,
      contextMenuGuardMs: 0,
      postSuppressMs: 200,
      onLongPress: (ev) => fired.push({ x: ev.clientX, y: ev.clientY, pt: ev.pointerType }),
    });
    const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
    const down = (target: FakeEl, x: number, y: number, extra: Record<string, unknown> = {}): void => {
      const init = { target, clientX: x, clientY: y, pointerId: 1, pointerType: 'touch', isPrimary: true, button: 0, ...extra };
      doc.emit('pointerdown', init);
      host.emit('pointerdown', init);
    };

    // Ignored: mouse, text glyph, author.
    down(row, 4, 20, { pointerType: 'mouse' });
    down(p, 100, 40);
    down(author, 80, 18);
    assert.equal(row.dataset['rxPressing'], undefined);
    assert.equal(host.emit('selectstart').defaultPrevented, false, 'text hold must not block selectstart');
    await sleep(40);
    assert.equal(fired.length, 0);

    // Cancelled: slop, scroll, second finger, multi-touch touchstart, pointercancel, selectionchange, blur.
    down(row, 4, 20, { pointerId: 2 });
    assert.equal(row.dataset['rxPressing'], 'true');
    doc.emit('pointermove', { pointerId: 2, clientX: 4, clientY: 32 });
    assert.equal(row.dataset['rxPressing'], undefined);

    down(row, 4, 20, { pointerId: 3 });
    doc.emit('scroll');
    assert.equal(row.dataset['rxPressing'], undefined);

    down(row, 4, 20, { pointerId: 4 });
    down(row, 10, 20, { pointerId: 5, isPrimary: false });
    assert.equal(row.dataset['rxPressing'], undefined);

    down(row, 4, 20, { pointerId: 6 });
    doc.emit('touchstart', { touches: [{}, {}] });
    assert.equal(row.dataset['rxPressing'], undefined);

    down(row, 4, 20, { pointerId: 7 });
    doc.emit('pointercancel', { pointerId: 7 });
    assert.equal(row.dataset['rxPressing'], undefined);

    down(row, 4, 20, { pointerId: 8 });
    selText = 'Hello'; selAnchor = p;
    doc.emit('selectionchange');
    assert.equal(row.dataset['rxPressing'], undefined);
    selText = ''; selAnchor = null;

    down(row, 4, 20, { pointerId: 9 });
    win.emit('blur');
    assert.equal(row.dataset['rxPressing'], undefined);
    await sleep(40);
    assert.equal(fired.length, 0);

    // Fires on trailing whitespace of short <p> line, preserves out-of-host caret, suppresses selectstart/contextmenu/ghost click.
    selAnchor = outside;
    down(p, 260, 60, { pointerId: 10 });
    assert.equal(host.emit('selectstart').defaultPrevented, true);
    assert.equal(host.emit('contextmenu').defaultPrevented, true);
    await sleep(40);
    assert.deepEqual(fired, [{ x: 260, y: 60, pt: 'touch' }]);
    assert.equal(selCleared, 0, 'out-of-host selection must stay untouched');
    // Stray in-host selection while still holding after fire is cleared.
    selText = 'short'; selAnchor = p;
    doc.emit('selectionchange');
    assert.equal(selCleared, 1);
    assert.equal(row.dataset['rxPressing'], 'true', 'stays owned until pointerup');
    doc.emit('pointerup', { pointerId: 10 });
    assert.equal(row.dataset['rxPressing'], undefined);
    assert.equal(host.emit('contextmenu').defaultPrevented, true, 'post-lift contextmenu suppressed');
    assert.equal(host.emit('click').defaultPrevented, true, 'single ghost click suppressed');
    assert.equal(host.emit('click').defaultPrevented, false, 'subsequent click passes through');
    handle.clearClickSuppression();

    ac.abort();
    assert.equal(doc.count('pointermove'), 0);
    assert.equal(host.count('pointerdown'), 0);
  });

  it('syncMessageAuthor upgrades author/avatar to isolated buttons, preserves DOM, and reverts cleanly', () => {
    type Listener = (ev: Record<string, unknown>) => void;
    class NodeEl {
      readonly tagName: string;
      readonly ownerDocument: Doc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly children: NodeEl[] = [];
      readonly listeners = new Map<string, Set<Listener>>();
      parentElement: NodeEl | null = null;
      className = '';
      textContent = '';
      type = '';
      constructor(tag: string, doc: Doc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get parentNode(): NodeEl | null { return this.parentElement; }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      insertBefore(ch: NodeEl, ref: NodeEl | null): NodeEl {
        ch.remove();
        ch.parentElement = this;
        const i = ref ? this.children.indexOf(ref) : -1;
        if (i >= 0) this.children.splice(i, 0, ch); else this.children.push(ch);
        return ch;
      }
      appendChild(ch: NodeEl): NodeEl { return this.insertBefore(ch, null); }
      replaceChild(next: NodeEl, old: NodeEl): NodeEl {
        const i = this.children.indexOf(old);
        if (i >= 0) { old.parentElement = null; next.remove(); next.parentElement = this; this.children[i] = next; }
        return old;
      }
      remove(): void {
        if (!this.parentElement) return;
        const i = this.parentElement.children.indexOf(this);
        if (i >= 0) this.parentElement.children.splice(i, 1);
        this.parentElement = null;
      }
      addEventListener(t: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        let s = this.listeners.get(t);
        if (!s) { s = new Set(); this.listeners.set(t, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => s!.delete(fn), { once: true });
      }
      dispatch(t: string, extra: Record<string, unknown> = {}): { stopped: boolean; prevented: boolean } {
        const ev: Record<string, unknown> = {
          ...extra,
          stopped: false,
          prevented: false,
          stopPropagation() { ev['stopped'] = true; },
          preventDefault() { ev['prevented'] = true; },
        };
        let cur: NodeEl | null = this;
        while (cur && !ev['stopped']) {
          for (const fn of [...(cur.listeners.get(t) ?? [])]) fn(ev);
          cur = cur.parentElement;
        }
        return { stopped: Boolean(ev['stopped']), prevented: Boolean(ev['prevented']) };
      }
    }
    class Doc {
      createElement(tag: string): NodeEl { return new NodeEl(tag, this); }
    }
    const doc = new Doc();
    const row = doc.createElement('article');
    const host = row.appendChild(doc.createElement('imp-message'));
    const av = host.appendChild(doc.createElement('imp-avatar'));
    av.className = 'imp-message-avatar';
    const head = host.appendChild(doc.createElement('div'));
    const span = head.appendChild(doc.createElement('span'));
    span.className = 'imp-message-author';
    span.dataset['part'] = 'author';

    let rowHits = 0;
    let activations = 0;
    row.addEventListener('click', () => { rowHits++; });
    row.addEventListener('keydown', () => { rowHits++; });
    row.addEventListener('keyup', () => { rowHits++; });

    const ac = new AbortController();
    const run = (el: NodeEl, author: string, active: boolean): NodeEl =>
      syncMessageAuthor(
        host as unknown as HTMLElement,
        av as unknown as HTMLElement,
        el as unknown as HTMLElement,
        author,
        active,
        ac.signal,
        () => { activations++; },
      ) as unknown as NodeEl;

    // Non-interactive (e.g. system/store) keeps plain span and unwrapped avatar.
    const inert = run(span, 'system', false);
    assert.equal(inert, span);
    assert.equal(inert.tagName, 'SPAN');
    assert.equal(av.parentElement, host);

    // Interactive upgrades both controls and preserves DOM identity across steady-state SSE syncs.
    const btn = run(inert, 'alice', true);
    const avBtn = av.parentElement!;
    assert.equal(btn.tagName, 'BUTTON');
    assert.equal(btn.type, 'button');
    assert.equal(btn.getAttribute('aria-label'), 'View alice profile');
    assert.equal(avBtn.tagName, 'BUTTON');
    assert.equal(avBtn.dataset['part'], 'avatar-btn');
    assert.equal(avBtn.getAttribute('aria-label'), 'View alice profile');
    assert.equal(av.getAttribute('aria-hidden'), 'true');
    assert.equal(run(btn, 'alice', true), btn, 'steady-state sync preserves author button node');
    assert.equal(av.parentElement, avBtn, 'steady-state sync preserves avatar wrapper node');

    // Click, Enter, and Space activate once without bubbling to parent message row.
    assert.equal(btn.dispatch('click').stopped, true);
    assert.equal(av.dispatch('click').stopped, true);
    assert.deepEqual(btn.dispatch('keydown', { key: 'Enter' }), { stopped: true, prevented: true });
    assert.deepEqual(btn.dispatch('keydown', { key: 'Enter', repeat: true }), { stopped: true, prevented: true });
    assert.deepEqual(avBtn.dispatch('keydown', { key: ' ' }), { stopped: true, prevented: true });
    assert.deepEqual(avBtn.dispatch('keyup', { key: ' ' }), { stopped: true, prevented: true });
    assert.deepEqual(btn.dispatch('keydown', { key: 'Enter', isComposing: true }), { stopped: false, prevented: false });
    assert.equal(activations, 4);
    assert.equal(rowHits, 1, 'only the ignored composing keydown bubbles to parent row');

    // Empty author or disabling reverts cleanly to non-interactive span + unwrapped avatar.
    const reverted = run(btn, '', true);
    assert.equal(reverted.tagName, 'SPAN');
    assert.equal(reverted.textContent, 'Unknown');
    assert.equal(av.parentElement, host);
    assert.equal(av.getAttribute('aria-hidden'), null);
    ac.abort();
    assert.equal(btn.listeners.get('click')?.size ?? 0, 0);

    // <imp-message> observes and trims `author-badge` and removes it when blank.
    assert.ok(ImpMessage.observedAttributes.includes('author-badge'));
    const attrs = new Map<string, string>();
    const stub = Object.assign(Object.create(ImpMessage.prototype) as InstanceType<typeof ImpMessage>, {
      getAttribute: (k: string) => attrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
    });
    assert.equal(stub.authorBadge, '');
    stub.authorBadge = '  Agent  ';
    assert.equal(stub.authorBadge, 'Agent');
    assert.equal(attrs.get('author-badge'), 'Agent');
    stub.authorBadge = '   ';
    assert.equal(stub.authorBadge, '');
    assert.equal(attrs.has('author-badge'), false);
  });

  it('task-234: scopes platform Mod+A and native Select All selectionchange to message body with 0 re-entrancy or leaks', () => {
    const css = readFileSync(join(UI_DIR, 'components', 'message.css'), 'utf8');
    assert.match(css, /\.imp-message-body\s*\{[^}]*user-select:\s*contain;/);
    assert.match(css, /:scope\s*>\s*\[data-slot='actions'\]\s*\{[^}]*user-select:\s*none;/);
    assert.match(css, /\.imp-message-footer\s*\{[^}]*user-select:\s*none;/);

    type Listener = (ev: Record<string, unknown>) => void;
    const toAttr = (k: string): string => `data-${k.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`;
    class Emitter {
      readonly listeners = new Map<string, Set<Listener>>();
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let s = this.listeners.get(type);
        if (!s) { s = new Set(); this.listeners.set(type, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => { s!.delete(fn); if (!s!.size) this.listeners.delete(type); }, { once: true });
      }
      emit(type: string, init: Record<string, unknown> = {}): Record<string, unknown> {
        const ev: Record<string, unknown> = {
          type, defaultPrevented: false,
          preventDefault() { ev['defaultPrevented'] = true; },
          ...init,
        };
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
        return ev;
      }
      count(): number {
        let n = 0;
        for (const s of this.listeners.values()) n += s.size;
        return n;
      }
    }
    class FNode {
      readonly nodeType: number;
      readonly tagName: string;
      readonly ownerDocument: FDoc;
      readonly childNodes: FNode[] = [];
      readonly attrs = new Map<string, string>();
      readonly style: Record<string, string> = {};
      readonly dataset: Record<string, string>;
      parentElement: FNode | null = null;
      nodeValue: string | null;
      className = '';
      hidden = false;
      inert = false;
      disabled = false;
      type = '';
      constructor(doc: FDoc, nodeType: number, tag: string, text: string | null = null) {
        this.ownerDocument = doc;
        this.nodeType = nodeType;
        this.tagName = tag.toUpperCase();
        this.nodeValue = text;
        const attrs = this.attrs;
        this.dataset = new Proxy<Record<string, string>>({}, {
          get: (_t, p) => (typeof p === 'string' ? attrs.get(toAttr(p)) : undefined),
          set: (_t, p, v) => { if (typeof p === 'string') attrs.set(toAttr(p), String(v)); return true; },
        });
      }
      get isConnected(): boolean { return this.ownerDocument.contains(this); }
      get classList() { return { contains: (c: string) => this.className.split(/\s+/).includes(c) }; }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      append<T extends FNode>(...kids: T[]): T {
        for (const k of kids) { k.parentElement = this; this.childNodes.push(k); }
        return kids[0]!;
      }
      contains(n: FNode | null): boolean {
        for (let c = n; c; c = c.parentElement) if (c === this) return true;
        return false;
      }
      matches(sel: string): boolean {
        if (this.nodeType !== 1) return false;
        return sel.split(',').some((raw) => {
          const s = raw.trim();
          if (s.startsWith('[') && s.endsWith(']')) return this.attrs.has(s.slice(1, -1));
          return this.tagName === s.toUpperCase();
        });
      }
      closest(sel: string): FNode | null {
        for (let c: FNode | null = this; c; c = c.parentElement) if (c.matches(sel)) return c;
        return null;
      }
      querySelectorAll(sel: string): FNode[] {
        const out: FNode[] = [];
        const walk = (n: FNode): void => {
          for (const ch of n.childNodes) { if (ch.matches(sel)) out.push(ch); walk(ch); }
        };
        walk(this);
        return out;
      }
    }
    const pointPath = (n: FNode, off: number): number[] => {
      const p: number[] = [];
      for (let c: FNode = n; c.parentElement; c = c.parentElement) p.unshift(c.parentElement.childNodes.indexOf(c));
      p.push(off);
      return p;
    };
    const cmpPt = (an: FNode, ao: number, bn: FNode, bo: number): number => {
      const a = pointPath(an, ao), b = pointPath(bn, bo);
      const len = Math.min(a.length, b.length);
      for (let i = 0; i < len; i++) if (a[i]! !== b[i]!) return a[i]! < b[i]! ? -1 : 1;
      return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
    };
    class FRange {
      startContainer!: FNode; startOffset = 0; endContainer!: FNode; endOffset = 0;
      setStart(n: FNode, o: number): void { this.startContainer = n; this.startOffset = o; }
      setEnd(n: FNode, o: number): void { this.endContainer = n; this.endOffset = o; }
      setStartBefore(n: FNode): void { const p = n.parentElement!; this.setStart(p, p.childNodes.indexOf(n)); }
      setEndAfter(n: FNode): void { const p = n.parentElement!; this.setEnd(p, p.childNodes.indexOf(n) + 1); }
      comparePoint(n: FNode, o: number): number {
        if (cmpPt(n, o, this.startContainer, this.startOffset) < 0) return -1;
        if (cmpPt(n, o, this.endContainer, this.endOffset) > 0) return 1;
        return 0;
      }
    }
    class FDoc extends Emitter {
      readonly body: FNode;
      readonly defaultView: Emitter & { getSelection: () => typeof sel; getComputedStyle: (el: FNode) => Record<string, string> };
      activeElement: FNode | null;
      constructor() {
        super();
        this.body = new FNode(this, 1, 'body');
        this.activeElement = this.body;
        const win = Object.assign(new Emitter(), {
          getSelection: () => sel,
          getComputedStyle: (el: FNode) => el.style,
        });
        this.defaultView = win;
      }
      el(tag: string, attrs: Record<string, string> = {}, style: Record<string, string> = {}): FNode {
        const n = new FNode(this, 1, tag);
        for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
        Object.assign(n.style, style);
        return n;
      }
      txt(s: string): FNode { return new FNode(this, 3, '#text', s); }
      contains(n: FNode | null): boolean { return this.body.contains(n); }
      createRange(): FRange { return new FRange(); }
    }

    let syncFire = true;
    let setCalls = 0;
    let curRange: FRange | null = null;
    const sel = {
      anchorNode: null as FNode | null, anchorOffset: 0,
      focusNode: null as FNode | null, focusOffset: 0,
      get rangeCount(): number { return curRange ? 1 : 0; },
      get isCollapsed(): boolean { return !curRange || (curRange.startContainer === curRange.endContainer && curRange.startOffset === curRange.endOffset); },
      getRangeAt: (_i: number): FRange => curRange!,
      setBaseAndExtent(an: FNode, ao: number, fn: FNode, fo: number): void {
        setCalls++;
        this.anchorNode = an; this.anchorOffset = ao; this.focusNode = fn; this.focusOffset = fo;
        const r = new FRange();
        if (cmpPt(an, ao, fn, fo) <= 0) { r.setStart(an, ao); r.setEnd(fn, fo); }
        else { r.setStart(fn, fo); r.setEnd(an, ao); }
        curRange = r;
        if (syncFire) doc.emit('selectionchange');
      },
      removeAllRanges(): void { curRange = null; this.anchorNode = null; this.focusNode = null; if (syncFire) doc.emit('selectionchange'); },
    };
    const doc = new FDoc();
    const mkMsg = (author: string, bodyText: string, extra?: { wrappedNone?: boolean }) => {
      const wrap = doc.el('div');
      wrap.className = 'imp-feed-item';
      const art = doc.el('article', {}, extra?.wrappedNone ? { userSelect: 'none' } : {});
      const msg = doc.el('imp-message');
      const head = doc.el('div', { 'data-imp-chrome': '', 'data-part': 'header' });
      const headTxt = head.append(doc.txt(author));
      const md = doc.el('imp-markdown', { 'data-imp-chrome': '', 'data-part': 'markdown' }, extra?.wrappedNone ? { userSelect: 'text' } : {});
      const bodyTxt = md.append(doc.txt(bodyText));
      const act = doc.el('button', { 'data-slot': 'actions' });
      act.append(doc.txt('Copy'));
      const foot = doc.el('div', { 'data-imp-chrome': '', 'data-part': 'footer' });
      foot.append(doc.txt('2 replies'));
      msg.append(head, md, act, foot);
      art.append(msg);
      wrap.append(art);
      return { wrap, msg, headTxt, md, bodyTxt, act };
    };

    const m1 = mkMsg('Alice', 'First body', { wrappedNone: true });
    const m2 = mkMsg('Bob', 'Second body');
    const compactWrap = doc.el('div', { 'data-imp-select-scope': '' }, { userSelect: 'none' });
    const compactMd = doc.el('imp-markdown', {}, { userSelect: 'text' });
    const compactTxt = compactMd.append(doc.txt('Compact reply'));
    const compactRef = doc.el('button'); compactRef.append(doc.txt('ref-1'));
    compactWrap.append(compactMd, compactRef);
    const omni = doc.el('imp-omnibox');
    const omniCe = doc.el('div', { contenteditable: 'true' });
    const omniTxt = omniCe.append(doc.txt('draft'));
    omni.append(omniCe);
    const outsideBtn = doc.el('button');
    outsideBtn.append(doc.txt('Nav'));
    doc.body.append(m1.wrap, m2.wrap, compactWrap, omni);

    const withPlatform = (platform: string, fn: () => void): void => {
      const prev = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
      Object.defineProperty(globalThis, 'navigator', { value: { platform, userAgent: platform }, configurable: true });
      try { fn(); } finally {
        if (prev) Object.defineProperty(globalThis, 'navigator', prev);
        else delete (globalThis as Record<string, unknown>)['navigator'];
      }
    };

    // Ref-counted per-document attach: duplicate signal and second signal share one listener set.
    const ac1 = new AbortController(), ac2 = new AbortController();
    attachMessageSelectScope(doc as unknown as Document, ac1.signal);
    const baseDoc = doc.count(), baseWin = doc.defaultView.count();
    attachMessageSelectScope(doc as unknown as Document, ac1.signal);
    attachMessageSelectScope(doc as unknown as Document, ac2.signal);
    assert.equal(doc.count(), baseDoc);
    assert.equal(doc.defaultView.count(), baseWin);

    // Platform Mod+A: macOS/iOS uses Cmd+A (ignores Ctrl+A); Linux/Windows uses Ctrl+A (ignores Meta+A).
    sel.setBaseAndExtent(m2.bodyTxt, 2, m2.bodyTxt, 2);
    withPlatform('MacIntel', () => {
      const ctrl = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(ctrl['defaultPrevented'], false);
      assert.equal(sel.isCollapsed, true);
      const cmd = doc.emit('keydown', { key: 'a', ctrlKey: false, metaKey: true, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(cmd['defaultPrevented'], true);
      assert.equal(curRange?.startContainer, m2.bodyTxt);
      assert.equal(curRange?.startOffset, 0);
      assert.equal(curRange?.endOffset, 'Second body'.length);
    });
    sel.setBaseAndExtent(m2.bodyTxt, 1, m2.bodyTxt, 4);
    withPlatform('Linux x86_64', () => {
      const meta = doc.emit('keydown', { key: 'a', ctrlKey: false, metaKey: true, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(meta['defaultPrevented'], false);
      const ctrl = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(ctrl['defaultPrevented'], true);
      assert.equal(curRange?.startOffset, 0);
      assert.equal(curRange?.endOffset, 'Second body'.length);
    });

    // Native OS/menu Select All from first message under user-select:none chrome (ending inside trailing omnibox).
    sel.setBaseAndExtent(m1.bodyTxt, 0, m1.bodyTxt, 5);
    setCalls = 0;
    sel.setBaseAndExtent(m1.bodyTxt, 0, omniTxt, 5);
    doc.emit('selectionchange'); // duplicate async notification must be a no-op
    assert.equal(setCalls, 2, '1 native selectAll + 1 clamp, zero re-entrancy');
    assert.equal(curRange?.startContainer, m1.bodyTxt);
    assert.equal(curRange?.endContainer, m1.bodyTxt);
    assert.equal(curRange?.endOffset, 'First body'.length);

    // Native Select All inside compact [data-imp-select-scope] excludes user-select:none ref chip.
    sel.setBaseAndExtent(compactTxt, 2, compactTxt, 6);
    sel.setBaseAndExtent(m1.bodyTxt, 0, compactTxt, 'Compact reply'.length);
    assert.equal(curRange?.startContainer, compactTxt);
    assert.equal(curRange?.endContainer, compactTxt);
    assert.equal(curRange?.endOffset, 'Compact reply'.length);

    // Single-handle drag from m1 into middle of m2 stays unclamped; subsequent Mod+A clamps to anchor message (never whole page).
    sel.setBaseAndExtent(m1.bodyTxt, 0, m1.bodyTxt, 5);
    sel.setBaseAndExtent(m1.bodyTxt, 0, m2.bodyTxt, 4);
    assert.equal(curRange?.endContainer, m2.bodyTxt);
    assert.equal(curRange?.endOffset, 4);
    withPlatform('Linux x86_64', () => {
      const ev = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: m1.wrap });
      assert.equal(ev['defaultPrevented'], true);
      assert.equal(curRange?.startContainer, m1.bodyTxt);
      assert.equal(curRange?.endContainer, m1.bodyTxt);
      assert.equal(curRange?.endOffset, 'First body'.length);
    });

    // Mouse drag across entire document stays unclamped; Shift+click stays unclamped.
    sel.setBaseAndExtent(m2.bodyTxt, 1, m2.bodyTxt, 1);
    doc.emit('pointerdown', { pointerType: 'mouse', button: 0, clientX: 10, clientY: 10, target: m2.bodyTxt });
    sel.setBaseAndExtent(m1.bodyTxt, 0, compactTxt, 'Compact reply'.length);
    assert.equal(curRange?.startContainer, m1.bodyTxt);
    assert.equal(curRange?.endContainer, compactTxt);
    doc.emit('pointerup', { pointerType: 'mouse', button: 0, clientX: 10, clientY: 10, target: compactTxt });

    // Tabbing to m2's .imp-feed-item overrides stale caret in m1; focusing outside blocks whole-page Select All while omnibox stays native.
    sel.setBaseAndExtent(m1.bodyTxt, 2, m1.bodyTxt, 2);
    doc.activeElement = m2.wrap;
    doc.emit('focusin', { target: m2.wrap });
    withPlatform('Linux x86_64', () => {
      const ev = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: m2.wrap });
      assert.equal(ev['defaultPrevented'], true);
      assert.equal(curRange?.startContainer, m2.bodyTxt);

      doc.body.append(outsideBtn);
      doc.activeElement = outsideBtn;
      doc.emit('focusin', { target: outsideBtn });
      const outEv = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: outsideBtn });
      assert.equal(outEv['defaultPrevented'], true);

      doc.activeElement = omniCe;
      doc.emit('focusin', { target: omniCe });
      sel.setBaseAndExtent(omniTxt, 0, omniTxt, 5);
      const edEv = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: omniCe });
      assert.equal(edEv['defaultPrevented'], false);
      assert.equal(curRange?.startContainer, omniTxt);
    });

    // Shift+click extension outside the message stays unclamped.
    doc.activeElement = doc.body;
    sel.setBaseAndExtent(m1.bodyTxt, 0, m1.bodyTxt, 0);
    doc.emit('pointerdown', { pointerType: 'mouse', button: 0, shiftKey: true, clientX: 50, clientY: 90, target: outsideBtn });
    doc.emit('pointerup', { pointerType: 'mouse', button: 0, shiftKey: true, clientX: 50, clientY: 90, target: outsideBtn });
    sel.setBaseAndExtent(m1.bodyTxt, 0, outsideBtn.childNodes[0]!, 3);
    assert.equal(curRange?.endContainer, outsideBtn.childNodes[0]!);

    // Direct helper returns false on empty message body and true when selectable text exists.
    syncFire = false;
    const emptyMsg = doc.body.append(doc.el('imp-message'));
    assert.equal(selectMessageBody(emptyMsg as unknown as HTMLElement), false);
    assert.equal(selectMessageBody(m1.msg as unknown as HTMLElement), true);
    assert.equal(curRange?.startContainer, m1.bodyTxt);

    // Zero leaked listeners once the final signal aborts.
    ac1.abort();
    assert.equal(doc.count(), baseDoc);
    ac2.abort();
    assert.equal(doc.count(), 0);
    assert.equal(doc.defaultView.count(), 0);
  });

  it('task-470: closes all Mod+A & native Select All escape paths (header/padding/gutter, pane/feed/body focus, split-pane edges, contextmenu/focusin, SSE rebuild, Escape & modals)', () => {
    type Listener = (ev: Record<string, unknown>) => void;
    const toAttr = (k: string): string => `data-${k.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`;
    class Emitter {
      readonly listeners = new Map<string, Set<Listener>>();
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let s = this.listeners.get(type);
        if (!s) { s = new Set(); this.listeners.set(type, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => { s!.delete(fn); if (!s!.size) this.listeners.delete(type); }, { once: true });
      }
      emit(type: string, init: Record<string, unknown> = {}): Record<string, unknown> {
        const ev: Record<string, unknown> = {
          type, defaultPrevented: false, immediateStopped: false,
          preventDefault() { ev['defaultPrevented'] = true; },
          stopPropagation() { ev['stopped'] = true; },
          stopImmediatePropagation() { ev['immediateStopped'] = true; },
          ...init,
        };
        for (const fn of [...(this.listeners.get(type) ?? [])]) {
          fn(ev);
          if (ev['immediateStopped']) break;
        }
        return ev;
      }
      count(): number {
        let n = 0;
        for (const s of this.listeners.values()) n += s.size;
        return n;
      }
    }
    class FNode {
      readonly nodeType: number;
      readonly tagName: string;
      readonly ownerDocument: FDoc;
      readonly childNodes: FNode[] = [];
      readonly attrs = new Map<string, string>();
      readonly style: Record<string, string> = {};
      readonly dataset: Record<string, string>;
      parentElement: FNode | null = null;
      nodeValue: string | null;
      className = '';
      hidden = false;
      inert = false;
      disabled = false;
      type = '';
      constructor(doc: FDoc, nodeType: number, tag: string, text: string | null = null) {
        this.ownerDocument = doc;
        this.nodeType = nodeType;
        this.tagName = tag.toUpperCase();
        this.nodeValue = text;
        const attrs = this.attrs;
        this.dataset = new Proxy<Record<string, string>>({}, {
          get: (_t, p) => (typeof p === 'string' ? attrs.get(toAttr(p)) : undefined),
          set: (_t, p, v) => { if (typeof p === 'string') attrs.set(toAttr(p), String(v)); return true; },
        });
      }
      get isConnected(): boolean { return this.ownerDocument.contains(this); }
      get classList() { return { contains: (c: string) => this.className.split(/\s+/).includes(c) }; }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      append<T extends FNode>(...kids: T[]): T {
        for (const k of kids) { k.parentElement = this; this.childNodes.push(k); }
        return kids[0]!;
      }
      replaceChildren(...kids: FNode[]): void {
        for (const c of this.childNodes) c.parentElement = null;
        this.childNodes.length = 0;
        for (const k of kids) { k.parentElement = this; this.childNodes.push(k); }
      }
      remove(): void {
        if (!this.parentElement) return;
        const i = this.parentElement.childNodes.indexOf(this);
        if (i >= 0) this.parentElement.childNodes.splice(i, 1);
        this.parentElement = null;
      }
      contains(n: FNode | null): boolean {
        for (let c = n; c; c = c.parentElement) if (c === this) return true;
        return false;
      }
      matches(sel: string): boolean {
        if (this.nodeType !== 1) return false;
        return sel.split(',').some((raw) => {
          const s = raw.trim();
          if (!s) return false;
          // Support simple compound selectors like tag[attr="val"], .cls, [attr], tag.
          const parts = s.match(/(?:[a-zA-Z0-9_-]+|\.[a-zA-Z0-9_-]+|\[[^\]]+\])/g);
          if (!parts || parts.join('') !== s) return false;
          return parts.every((p) => {
            if (p.startsWith('.')) return this.classList.contains(p.slice(1));
            if (p.startsWith('[')) {
              const inner = p.slice(1, -1);
              const eq = inner.indexOf('=');
              if (eq < 0) return this.attrs.has(inner);
              const k = inner.slice(0, eq).trim();
              const v = inner.slice(eq + 1).trim().replace(/^['"]|['"]$/g, '');
              return this.attrs.get(k) === v;
            }
            return this.tagName === p.toUpperCase();
          });
        });
      }
      closest(sel: string): FNode | null {
        for (let c: FNode | null = this; c; c = c.parentElement) if (c.matches(sel)) return c;
        return null;
      }
      querySelectorAll(sel: string): FNode[] {
        const out: FNode[] = [];
        const walk = (n: FNode): void => {
          for (const ch of n.childNodes) { if (ch.matches(sel)) out.push(ch); walk(ch); }
        };
        walk(this);
        return out;
      }
      querySelector(sel: string): FNode | null { return this.querySelectorAll(sel)[0] ?? null; }
    }
    const pointPath = (n: FNode, off: number): number[] => {
      const p: number[] = [];
      for (let c: FNode = n; c.parentElement; c = c.parentElement) p.unshift(c.parentElement.childNodes.indexOf(c));
      p.push(off);
      return p;
    };
    const cmpPt = (an: FNode, ao: number, bn: FNode, bo: number): number => {
      const a = pointPath(an, ao), b = pointPath(bn, bo);
      const len = Math.min(a.length, b.length);
      for (let i = 0; i < len; i++) if (a[i]! !== b[i]!) return a[i]! < b[i]! ? -1 : 1;
      return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
    };
    class FRange {
      startContainer!: FNode; startOffset = 0; endContainer!: FNode; endOffset = 0;
      setStart(n: FNode, o: number): void { this.startContainer = n; this.startOffset = o; }
      setEnd(n: FNode, o: number): void { this.endContainer = n; this.endOffset = o; }
      setStartBefore(n: FNode): void { const p = n.parentElement!; this.setStart(p, p.childNodes.indexOf(n)); }
      setEndAfter(n: FNode): void { const p = n.parentElement!; this.setEnd(p, p.childNodes.indexOf(n) + 1); }
      comparePoint(n: FNode, o: number): number {
        if (cmpPt(n, o, this.startContainer, this.startOffset) < 0) return -1;
        if (cmpPt(n, o, this.endContainer, this.endOffset) > 0) return 1;
        return 0;
      }
    }
    class FDoc extends Emitter {
      readonly body: FNode;
      readonly documentElement: FNode;
      readonly defaultView: Emitter & { getSelection: () => typeof sel; getComputedStyle: (el: FNode) => Record<string, string> };
      activeElement: FNode | null;
      constructor() {
        super();
        this.documentElement = new FNode(this, 1, 'html');
        this.body = new FNode(this, 1, 'body');
        this.documentElement.append(this.body);
        this.activeElement = this.body;
        this.defaultView = Object.assign(new Emitter(), {
          getSelection: () => sel,
          getComputedStyle: (el: FNode) => el.style,
        });
      }
      el(tag: string, attrs: Record<string, string> = {}, style: Record<string, string> = {}, cls = ''): FNode {
        const n = new FNode(this, 1, tag);
        n.className = cls;
        for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
        Object.assign(n.style, style);
        return n;
      }
      txt(s: string): FNode { return new FNode(this, 3, '#text', s); }
      contains(n: FNode | null): boolean { return this.body.contains(n); }
      createRange(): FRange { return new FRange(); }
      querySelectorAll(selStr: string): FNode[] { return this.body.querySelectorAll(selStr); }
      querySelector(selStr: string): FNode | null { return this.body.querySelector(selStr); }
    }

    let curRange: FRange | null = null;
    const sel = {
      anchorNode: null as FNode | null, anchorOffset: 0,
      focusNode: null as FNode | null, focusOffset: 0,
      get rangeCount(): number { return curRange ? 1 : 0; },
      get isCollapsed(): boolean { return !curRange || (curRange.startContainer === curRange.endContainer && curRange.startOffset === curRange.endOffset); },
      getRangeAt: (_i: number): FRange => curRange!,
      setBaseAndExtent(an: FNode, ao: number, fn: FNode, fo: number): void {
        this.anchorNode = an; this.anchorOffset = ao; this.focusNode = fn; this.focusOffset = fo;
        const r = new FRange();
        if (cmpPt(an, ao, fn, fo) <= 0) { r.setStart(an, ao); r.setEnd(fn, fo); }
        else { r.setStart(fn, fo); r.setEnd(an, ao); }
        curRange = r;
        doc.emit('selectionchange');
      },
      removeAllRanges(): void { curRange = null; this.anchorNode = null; this.focusNode = null; doc.emit('selectionchange'); },
    };

    const doc = new FDoc();
    // Visually-hidden skip link & sr-only announcer (mirrors real <imp-shell> / focus.ts).
    const skip = doc.el('a', { 'data-part': 'skip-link' }, { clipPath: 'inset(50%)' });
    skip.append(doc.txt('Skip to main content'));
    const topbar = doc.el('header');
    const topTxt = topbar.append(doc.txt('Chat'));

    // Desktop split Chat + Thread panes.
    const chatPane = doc.el('imp-pane', { 'data-pane-id': 'pane-chat' });
    const chatSec = doc.el('section', { 'data-imp-select-surface': '', 'data-surface': 'swarm.feed' }, {}, 'swarm-feed');
    const chatFeed = doc.el('imp-feed');
    chatSec.append(chatFeed);
    chatPane.append(chatSec);

    const threadPane = doc.el('imp-pane', { 'data-pane-id': 'pane-chat-detail' });
    const threadSec = doc.el('aside', { 'data-imp-select-surface': '', 'data-surface': 'swarm.thread' }, {}, 'swarm-thread');
    const threadHdr = doc.el('header');
    const threadHdrTxt = threadHdr.append(doc.txt('Thread'));
    const threadFeed = doc.el('imp-feed');
    threadSec.append(threadHdr, threadFeed);
    threadPane.append(threadSec);

    const mkFullRow = (key: string, author: string, bodyText: string) => {
      const wrap = doc.el('div', { 'data-key': key }, {}, 'imp-feed-item');
      const art = doc.el('article', { 'data-imp-select-row': '', 'data-message-id': key }, { userSelect: 'none' }, 'swarm-entry');
      const msg = doc.el('imp-message');
      const head = doc.el('div', { 'data-imp-chrome': '', 'data-part': 'header' });
      head.append(doc.txt(author));
      const md = doc.el('imp-markdown', { 'data-imp-chrome': '', 'data-part': 'markdown' }, { userSelect: 'text' });
      const bodyTxt = md.append(doc.txt(bodyText));
      const prov = doc.el('div', { 'data-part': 'message-provenance' });
      prov.append(doc.txt('task-1'));
      msg.append(head, md);
      art.append(msg, prov);
      wrap.append(art);
      return { wrap, art, msg, head, md, bodyTxt, prov };
    };
    const mkCompactRow = (key: string, bodyText: string) => {
      const wrap = doc.el('div', { 'data-key': key }, {}, 'imp-feed-item');
      const art = doc.el('article', { 'data-imp-select-row': '', 'data-compact': 'true', 'data-message-id': key }, { userSelect: 'none' }, 'swarm-entry');
      const gutter = doc.el('time', {}, { userSelect: 'none' }, 'swarm-compact-time');
      gutter.append(doc.txt('12:01'));
      const body = doc.el('div', { 'data-imp-select-scope': '' }, {}, 'swarm-msg-body');
      const md = doc.el('imp-markdown', {}, { userSelect: 'text' });
      const bodyTxt = md.append(doc.txt(bodyText));
      const pendingBadge = doc.el('imp-badge', { 'data-imp-chrome': '', 'data-part': 'pending-badge' });
      pendingBadge.append(doc.txt('Queued'));
      const rx = doc.el('div', {}, {}, 'swarm-reactions');
      rx.append(doc.txt('👍 1'));
      body.append(md, pendingBadge);
      art.append(gutter, body, rx);
      wrap.append(art);
      return { wrap, art, gutter, body, md, bodyTxt, rx };
    };

    const c1 = mkFullRow('m-1', 'Alice', 'Chat first');
    const c2 = mkCompactRow('m-2', 'Chat compact second');
    chatFeed.append(c1.wrap, c2.wrap);

    const t1 = mkFullRow('t-1', 'Bob', 'Thread root');
    const t2 = mkFullRow('t-2', 'Cara', 'Thread last');
    threadFeed.append(t1.wrap, t2.wrap);

    const filterBox = doc.el('imp-filter-box');
    const filterInput = doc.el('input');
    filterBox.append(filterInput);
    const liveSr = doc.el('div', { 'data-focus-live': 'polite' }, { clipPath: 'inset(50%)' });
    liveSr.append(doc.txt('Announcement'));
    doc.body.append(skip, topbar, chatPane, threadPane, filterBox, liveSr);

    const withLinux = (fn: () => void): void => {
      const prev = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
      Object.defineProperty(globalThis, 'navigator', { value: { platform: 'Linux x86_64', userAgent: 'Linux' }, configurable: true });
      try { fn(); } finally {
        if (prev) Object.defineProperty(globalThis, 'navigator', prev);
        else delete (globalThis as Record<string, unknown>)['navigator'];
      }
    };

    const ac = new AbortController();
    attachMessageSelectScope(doc as unknown as Document, ac.signal);

    withLinux(() => {
      // 1. Clicking message padding/header/provenance or compact gutter clears selection, yet Mod+A selects strictly that message.
      doc.activeElement = doc.body;
      doc.emit('pointerdown', { pointerType: 'mouse', button: 0, clientX: 5, clientY: 5, target: c1.head });
      sel.removeAllRanges(); // browser clears selection on user-select:none header click
      doc.emit('pointerup', { pointerType: 'mouse', button: 0, clientX: 5, clientY: 5, target: c1.head });
      const ev1 = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(ev1['defaultPrevented'], true, 'Mod+A after clicking message header must clamp to message');
      assert.equal(curRange?.startContainer, c1.bodyTxt);
      assert.equal(curRange?.endContainer, c1.bodyTxt);

      // Repeated Mod+A stays strictly on c1.
      const ev1b = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(ev1b['defaultPrevented'], true);
      assert.equal(curRange?.startContainer, c1.bodyTxt);
      assert.equal(curRange?.endContainer, c1.bodyTxt);

      // Clicking compact row gutter/padding/reactions targets the compact row body.
      doc.emit('pointerdown', { pointerType: 'mouse', button: 0, clientX: 5, clientY: 5, target: c2.gutter });
      sel.removeAllRanges();
      doc.emit('pointerup', { pointerType: 'mouse', button: 0, clientX: 5, clientY: 5, target: c2.gutter });
      const ev2 = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(ev2['defaultPrevented'], true, 'Mod+A after clicking compact gutter must select compact body');
      assert.equal(curRange?.startContainer, c2.bodyTxt);
      assert.equal(curRange?.endContainer, c2.bodyTxt);

      // 2. Clicking empty Chat/Thread surface or focusing pane/feed/body suppresses whole-page Mod+A (never selects entire view).
      doc.emit('pointerdown', { pointerType: 'mouse', button: 0, clientX: 2, clientY: 2, target: chatSec });
      sel.removeAllRanges();
      doc.emit('pointerup', { pointerType: 'mouse', button: 0, clientX: 2, clientY: 2, target: chatSec });
      doc.activeElement = chatPane;
      doc.emit('focusin', { target: chatPane });
      const emptyPaneEv = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: chatPane });
      assert.equal(emptyPaneEv['defaultPrevented'], true, 'Mod+A with pane focused and no targeted message must suppress whole-page Select All');
      assert.equal(sel.rangeCount, 0);

      doc.activeElement = doc.body;
      const bodyEv = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(bodyEv['defaultPrevented'], true, 'Mod+A with document.body focused on active Chat view must suppress whole-page Select All');
      assert.equal(sel.rangeCount, 0);

      // 3. Container focusin + right-click contextmenu inside Thread pane never drops lastScope.
      doc.activeElement = threadSec;
      doc.emit('pointerdown', { pointerType: 'mouse', button: 2, clientX: 20, clientY: 20, target: t2.bodyTxt });
      sel.setBaseAndExtent(t2.bodyTxt, 0, t2.bodyTxt, 6);
      doc.emit('contextmenu', { target: t2.bodyTxt });
      doc.emit('focusin', { target: threadSec }); // ancestor container focusin after contextmenu
      // Native Select All expanding from topbar through t2 (last message, clipped skip-link & liveSr exist outside!).
      sel.setBaseAndExtent(topTxt, 0, t2.bodyTxt, 'Thread last'.length);
      assert.equal(curRange?.startContainer, t2.bodyTxt, 'native Select All on last split-pane message must clamp despite skip-link/sr-only chrome');
      assert.equal(curRange?.endContainer, t2.bodyTxt);
      assert.equal(curRange?.endOffset, 'Thread last'.length);

      // 4. Native Select All scoped only to Thread pane (first message in Thread) clamps to t1.
      sel.setBaseAndExtent(t1.bodyTxt, 1, t1.bodyTxt, 5);
      sel.setBaseAndExtent(threadHdrTxt, 0, t2.bodyTxt, 'Thread last'.length);
      assert.equal(curRange?.startContainer, t1.bodyTxt);
      assert.equal(curRange?.endContainer, t1.bodyTxt);

      // 5. SSE row rebuild inside same .imp-feed-item[data-key="t-1"] re-resolves lastScope cleanly.
      const t1Rebuilt = mkFullRow('t-1', 'Bob', 'Thread root rebuilt');
      t1.wrap.replaceChildren(t1Rebuilt.art);
      const sseEv = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: threadSec });
      assert.equal(sseEv['defaultPrevented'], true, 'Mod+A after SSE row rebuild must re-resolve scope by feed item key');
      assert.equal(curRange?.startContainer, t1Rebuilt.bodyTxt);
      assert.equal(curRange?.endContainer, t1Rebuilt.bodyTxt);

      // 6. Escape clears active message selection cleanly.
      const escEv = doc.emit('keydown', { key: 'Escape', ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, target: threadSec });
      assert.equal(escEv['defaultPrevented'], true, 'Escape must clear active message selection');
      assert.equal(sel.rangeCount, 0);

      // 7. Native whole-page Select All (via selectionchange or body selectstart) with no targeted message clears instead of selecting entire Chat+Thread view.
      doc.emit('pointerdown', { pointerType: 'mouse', button: 0, clientX: 1, clientY: 1, target: chatSec });
      doc.emit('pointerup', { pointerType: 'mouse', button: 0, clientX: 1, clientY: 1, target: chatSec });
      const ssEmpty = doc.emit('selectstart', { target: doc.body });
      assert.equal(ssEmpty['defaultPrevented'], true, 'body selectstart with no message targeted must be suppressed');
      sel.setBaseAndExtent(topTxt, 0, t2.bodyTxt, 'Thread last'.length);
      assert.equal(sel.rangeCount, 0, 'native whole-page Select All with no message targeted must clear');

      // 7b. Native body selectstart while a message is targeted (e.g. execCommand('selectAll') with trailing unfocused contenteditable) clamps directly, even under <imp-split data-detail-hidden="true">.
      const split = doc.el('imp-split', { 'data-detail-hidden': 'true' });
      doc.body.append(split);
      split.append(chatPane);
      sel.setBaseAndExtent(c1.bodyTxt, 0, c1.bodyTxt, 4);
      const ssMsg = doc.emit('selectstart', { target: doc.body });
      assert.equal(ssMsg['defaultPrevented'], true, 'body selectstart on active message under <imp-split data-detail-hidden> must clamp');
      assert.equal(curRange?.startContainer, c1.bodyTxt);
      assert.equal(curRange?.endOffset, 'Chat first'.length);

      // 8. <imp-filter-box> / <input> remains 100% untouched.
      doc.activeElement = filterInput;
      doc.emit('focusin', { target: filterInput });
      const fbEv = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: filterInput });
      assert.equal(fbEv['defaultPrevented'], false);

      // 9. Inactive Chat/Thread panes (user navigated to non-message view) leave Mod+A 100% native.
      chatPane.setAttribute('data-pane-inactive', 'true');
      threadPane.setAttribute('data-pane-inactive', 'true');
      doc.activeElement = doc.body;
      const otherViewEv = doc.emit('keydown', { key: 'a', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: doc.body });
      assert.equal(otherViewEv['defaultPrevented'], false, 'inactive message panes must not block Select All on other views');
    });

    ac.abort();
    assert.equal(doc.count(), 0);
    assert.equal(doc.defaultView.count(), 0);
  });

  it('task-222: parses/sanitizes # search tags, builds AND-narrowed completions, splices & Backspaces to #', () => {
    // Sanitization preserves real tags (incl. namespaces) and drops secret/internal/invalid tags.
    assert.equal(sanitizeNodeSearchTag('UI'), 'ui');
    assert.equal(sanitizeNodeSearchTag('#Status:In_Progress'), 'status:in_progress');
    assert.equal(sanitizeNodeSearchTag('priority:1'), 'priority:1');
    assert.equal(sanitizeNodeSearchTag('channel:imp::flywheel'), 'channel:imp::flywheel');
    assert.equal(sanitizeNodeSearchTag('role:eng/reviewer'), 'role:eng/reviewer');
    for (const bad of [
      '', '#', '##dup', 'status:', 'has space', '_hidden', 'wl:lease', 'internal:flag',
      'secret', 'secret:abc', 'env:api_key', 'token:xyz', 'password:1', 'auth:bearer',
      'state:raw', 'telemetry:cpu', 'quota:pool', 'hook:pre', 'ui_state', 'redacted',
      'foo:private-key', 'custom:blocked',
    ]) {
      assert.equal(sanitizeNodeSearchTag(bad, { prefixes: ['custom:'] }), null, `expected excluded: ${bad}`);
    }

    // Query parsing: caret-aware active # token vs committed tags vs plain-prefix token.
    const pHash = parsePageSearchQuery('#unread #st layout', 11);
    assert.deepEqual(pHash.tags, ['unread']);
    assert.equal(pHash.text, 'layout');
    assert.deepEqual(pHash.activeTag, { query: 'st', full: 'st', start: 8, end: 11 });
    assert.equal(pHash.plainToken, null);

    const pCommitted = parsePageSearchQuery('#unread #UI #unread layout', -1);
    assert.deepEqual(pCommitted.tags, ['unread', 'ui']);
    assert.equal(pCommitted.text, 'layout');
    assert.equal(pCommitted.activeTag, null);
    assert.equal(normalizeApplicableSearchQuery('#'), '');
    assert.equal(normalizeApplicableSearchQuery('  #unread  #UI  layout '), '#unread #ui layout');

    const pPlain = parsePageSearchQuery('#ui unr', 7);
    assert.deepEqual(pPlain.tags, ['ui']);
    assert.equal(pPlain.text, 'unr');
    assert.equal(pPlain.textWithoutPlain, '');
    assert.deepEqual(pPlain.plainToken, { text: 'unr', start: 4, end: 7 });

    // Live AND-narrowed completions + plain-prefix non-hijacking selection.
    const items = [
      { id: 'm1', label: 'Fix layout grid', tags: ['unread', 'ui', 'status:in_progress'] },
      { id: 'm2', label: 'Fix layout header', tags: ['ui'] },
      { id: 'm3', label: 'Discuss unread badge copy', tags: ['bug'] },
      { id: 'm4', label: 'Ship review', tags: ['unread', 'waiting:agent:alice', 'waiting:role:eng/reviewer'] },
    ];
    const declared = [
      { tag: 'unread', description: 'Unread', icon: 'inbox', alwaysShow: true },
      { tag: 'working', description: 'Working', icon: 'bot', alwaysShow: true },
    ];
    const matchesText = (it: (typeof items)[number], t: string) => scoreOmniboxCandidate(t, it, 0, 0, true) !== null;

    const allTags = buildPageSearchTagItems(items, parsePageSearchQuery('#', 1), { declared, matchesText });
    const byTag = new Map(allTags.map((o) => [o.tagToken, o.badge]));
    assert.equal(byTag.get('unread'), '2');
    assert.equal(byTag.get('ui'), '2');
    assert.equal(byTag.get('working'), '0', 'alwaysShow facet stays selectable at 0');
    assert.equal(allTags[0]!.tagToken, 'unread');
    assert.equal(allTags[0]!.preferPassive, false);

    // Namespace match handles #waiting:@alice -> #waiting:agent:alice and #status: prefix.
    const waitAt = buildPageSearchTagItems(items, parsePageSearchQuery('#waiting:@alice', 15), { declared, matchesText });
    assert.deepEqual(waitAt.map((o) => o.tagToken), ['waiting:agent:alice']);
    const statusTags = buildPageSearchTagItems(items, parsePageSearchQuery('#status:', 8), { declared, matchesText });
    assert.deepEqual(statusTags.map((o) => o.tagToken), ['status:in_progress']);

    // Stacking #unread narrows #ui count to 1 and omits already-committed #unread.
    const stacked = buildPageSearchTagItems(items, parsePageSearchQuery('#unread #', 9), { declared, matchesText });
    assert.equal(stacked.some((o) => o.tagToken === 'unread'), false);
    assert.equal(stacked.find((o) => o.tagToken === 'ui')?.badge, '1');
    assert.equal(stacked.some((o) => o.tagToken === 'bug'), false);

    // Multi-token AND scoring: #unread #ui layout matches only m1.
    const qAnd = parsePageSearchQuery('#unread #ui layout', 18);
    assert.deepEqual(items.filter((it) => scorePageSearchCandidate(qAnd, it) !== null).map((it) => it.id), ['m1']);

    // Plain `unread` surfaces #unread alongside literal m3 without hijacking initial selection.
    const qPlain = parsePageSearchQuery('unread', 6);
    const plainOpts = buildPageSearchTagItems(items, qPlain, { declared, matchesText });
    assert.deepEqual(plainOpts.map((o) => [o.label, o.badge, o.preferPassive]), [['#unread', '2', true]]);
    const ranked = [...plainOpts, ...items]
      .map((it) => ({ item: it, res: scorePageSearchCandidate(qPlain, it) }))
      .filter((x): x is { item: (typeof plainOpts)[number] | (typeof items)[number]; res: NonNullable<typeof x.res> } => x.res !== null)
      .map((x) => ({ item: x.item, score: x.res.score, spans: x.res.spans }));
    const grouped = groupAndCapOmniboxResults(ranked, { preserveOrder: true });
    assert.deepEqual(grouped.map((r) => r.item.id), ['tag:unread', 'm3']);
    assert.equal(pickInitialOmniboxIndex(grouped), 1, 'literal text match stays initially selected');
    assert.equal(pickInitialOmniboxIndex(grouped.slice(0, 1)), 0, 'falls back to tag option when no literal hit');

    // Inline splice avoids double spaces mid-query and works via resolveOmniboxInlineInsert only in search mode.
    assert.deepEqual(spliceOmniboxInsert('#unr layout', 0, 4, '#unread', true), { next: '#unread layout', pos: 8 });
    assert.deepEqual(spliceOmniboxInsert('#unread #u', 8, 10, '#ui', true), { next: '#unread #ui ', pos: 12 });
    const m = { trigger: '?' as const, query: 'unread', start: 0, end: 6 };
    assert.deepEqual(resolveOmniboxInlineInsert('unread', m, plainOpts[0]!, true), { next: '#unread ', pos: 8, trigger: '#' });
    assert.equal(resolveOmniboxInlineInsert('unread', m, plainOpts[0]!, false), null);

    // Whole-token Backspace back to # (search-only; dock/composer stays inert).
    const bs = (s: string, c = s.length): string | null => {
      const r = matchSearchTagBackspaceRange(s, c, c);
      return r ? `${s.slice(0, r.start)}${s.slice(r.end)}` : null;
    };
    assert.equal(bs('#unread'), '#');
    assert.equal(bs('#status:in_progress'), '#');
    assert.equal(bs('#waiting:role:eng/reviewer'), '#');
    assert.equal(bs('#waiting:@alice'), '#');
    assert.equal(bs('#channel:imp::flywheel'), '#');
    assert.equal(bs('#unread #ui'), '#unread #');
    assert.equal(bs('#unread layout', 7), '# layout');
    for (const no of ['', '#', '# ', '#unread ', '#unread\u00a0', '#status:', '##foo', 'foo#bar', '`#unread`', '`#unread', '@worker', '/help']) {
      assert.equal(bs(no), null, `expected normal Backspace for ${JSON.stringify(no)}`);
    }
    assert.equal(bs('#unread', 4), null);
    assert.equal(bs('#status:in_progress', 7), null);
    assert.equal(bs('#waiting:@alice', 8), null);
    assert.equal(matchSearchTagBackspaceRange('#unread', 2, 7), null);
    assert.equal(matchTokenBackspaceRange('#unread', 7, 7, new Set(['?', '/', '@'] as const), false), null);

    // CSS uses white-space: pre and tabular-nums on .imp-omnibox-cat.
    const css = readFileSync(join(UI_DIR, 'components', 'omnibox.css'), 'utf8');
    assert.match(css, /:scope\[mode='search'\]\s+\.imp-omnibox-input\s*\{[^}]*white-space:\s*pre;/);
    assert.match(css, /\.imp-omnibox-cat\s*\{[^}]*font-variant-numeric:\s*tabular-nums/);
  });

  it('task-6764: <imp-feed> batches scroll reads before writes, defers row measurement to ResizeObserver, and evicts before inserting', () => {
    const feedTs = readFileSync(join(UI_DIR, 'components', 'feed.ts'), 'utf8');
    const onScroll = feedTs.slice(feedTs.indexOf('private _onScroll('), feedTs.indexOf('private _onResize('));
    assert.ok(onScroll.length > 0);
    // _lead() and scrollHeight must be read before _setPinned() / _renderWindow() writes.
    assert.ok(onScroll.indexOf('this._lead()') < onScroll.indexOf('this._setPinned('), '_lead() read before _setPinned()');
    assert.ok(onScroll.indexOf('sc.scrollHeight') < onScroll.indexOf('this._setPinned('), 'scrollHeight read before _setPinned()');
    // When ResizeObserver is active, async scroll ticks return before synchronous _measureBatch().
    const roGuard = onScroll.indexOf('if (!sync && this._ro)');
    assert.ok(roGuard >= 0 && roGuard < onScroll.indexOf('this._measureBatch('), 'ResizeObserver guard precedes _measureBatch()');
    // _renderWindow evicts departing rows before the insertBefore loop so kept rows never reparent on scroll-down.
    const renderWin = feedTs.slice(feedTs.indexOf('private _renderWindow('), feedTs.indexOf('private _patchEntry('));
    const evictIdx = renderWin.indexOf('e.wrap.remove()');
    const insertIdx = renderWin.indexOf('log.insertBefore(e.wrap');
    assert.ok(evictIdx >= 0 && insertIdx >= 0 && evictIdx < insertIdx, 'departing rows evicted before insertBefore');
    assert.match(renderWin, /observe\(wrap,\s*\{\s*box:\s*'border-box'\s*\}\)/);
    // Pending rAF window update is cancelled on disconnect.
    assert.match(feedTs, /disconnectedCallback\(\): void \{ this\._cancelWin\(\);/);
  });

  it('task-373: delimits omnibox placeholder sigils with ` · `, patches separator spans in place, and drops ::before', async () => {
    const helpers = await import('../components/omnibox_helpers.ts') as Record<string, unknown>;
    const syncPh = helpers['syncOmniboxPlaceholder'] as ((el: HTMLElement, text: string) => void) | undefined;
    const attachPh = helpers['attachOmniboxPlaceholder'] as ((inp: HTMLElement & { placeholder: string }) => HTMLElement) | undefined;
    assert.equal(typeof syncPh, 'function', 'syncOmniboxPlaceholder must be exported from omnibox_helpers.ts');
    assert.equal(typeof attachPh, 'function', 'attachOmniboxPlaceholder must be exported from omnibox_helpers.ts');

    const omniTs = readFileSync(join(UI_DIR, 'components', 'omnibox.ts'), 'utf8');
    assert.match(omniTs, /const DEFAULT_PLACEHOLDER = 'Message \\u00b7 \? \\u00b7 > \\u00b7 # \\u00b7 \/ \\u00b7 @';/);
    const expectedMsg = 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
    const expectedReply = 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
    assert.equal(expectedMsg.length, 27);
    assert.equal(expectedReply.length, 25);

    const css = readFileSync(join(UI_DIR, 'components', 'omnibox.css'), 'utf8');
    assert.doesNotMatch(css, /\.imp-omnibox-input\[data-empty\]::before/, 'must remove legacy ::before placeholder to prevent double rendering');
    assert.match(css, /\.imp-omnibox-placeholder-sep\s*\{[^}]*color:\s*color-mix\(in ok(?:lab|lch),\s*var\(--imp-fg-muted\)\s+\d+%,\s*transparent\)/);
    assert.match(css, /@media\s*\(forced-colors:\s*active\)[\s\S]*\.imp-omnibox-placeholder-sep[\s\S]*color:\s*GrayText;/);

    // Minimal DOM stub verifying in-place node reuse (preserveDom), zero innerHTML, and direct inp.placeholder sync.
    class FakeNode {
      nodeType: number;
      parentNode: FakeEl | null = null;
      constructor(nodeType: number) { this.nodeType = nodeType; }
      remove(): void {
        if (!this.parentNode) return;
        const idx = this.parentNode.childNodes.indexOf(this);
        if (idx >= 0) this.parentNode.childNodes.splice(idx, 1);
        this.parentNode = null;
      }
    }
    class FakeText extends FakeNode {
      data: string;
      constructor(data: string) { super(3); this.data = data; }
    }
    class FakeEl extends FakeNode {
      tagName: string;
      className = '';
      dataset: Record<string, string> = {};
      attrs = new Map<string, string>();
      childNodes: FakeNode[] = [];
      ownerDocument: FakeDoc;
      constructor(tag: string, doc: FakeDoc) { super(1); this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get lastChild(): FakeNode | null { return this.childNodes[this.childNodes.length - 1] ?? null; }
      get textContent(): string {
        return this.childNodes.map((c) => (c instanceof FakeText ? c.data : (c as FakeEl).textContent)).join('');
      }
      set textContent(v: string) {
        for (const c of this.childNodes) c.parentNode = null;
        this.childNodes = [];
        if (v) this.appendChild(new FakeText(v));
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      toggleAttribute(k: string, force?: boolean): boolean {
        const on = force ?? !this.attrs.has(k);
        if (on) this.attrs.set(k, ''); else this.attrs.delete(k);
        return on;
      }
      appendChild<T extends FakeNode>(n: T): T { n.parentNode = this; this.childNodes.push(n); return n; }
      replaceChild<T extends FakeNode>(next: T, old: FakeNode): FakeNode {
        const idx = this.childNodes.indexOf(old);
        assert.ok(idx >= 0);
        old.parentNode = null;
        next.parentNode = this;
        this.childNodes[idx] = next;
        return old;
      }
    }
    class FakeDoc {
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createTextNode(data: string): FakeText { return new FakeText(data); }
    }

    const doc = new FakeDoc();
    const inp = doc.createElement('div') as unknown as FakeEl & { placeholder: string };
    Object.defineProperty(inp, 'placeholder', {
      configurable: true,
      get: () => inp.getAttribute('data-placeholder') ?? '',
      set: (v: string) => { if (v) inp.setAttribute('data-placeholder', v); else inp.removeAttribute('data-placeholder'); },
    });
    inp.placeholder = expectedMsg;
    const ph = attachPh!(inp as unknown as HTMLElement & { placeholder: string }) as unknown as FakeEl;
    assert.equal(ph.getAttribute('aria-hidden'), 'true');
    assert.equal(ph.dataset['part'], 'placeholder');
    assert.equal(ph.className, 'imp-omnibox-placeholder');
    assert.equal(ph.textContent, expectedMsg);
    assert.equal(inp.placeholder, expectedMsg);
    assert.equal(inp.getAttribute('data-placeholder'), expectedMsg);
    assert.equal(ph.childNodes.length, 11);
    const snap = [...ph.childNodes];
    const seps = snap.filter((n): n is FakeEl => n instanceof FakeEl);
    assert.equal(seps.length, 5);
    for (const s of seps) {
      assert.equal(s.className, 'imp-omnibox-placeholder-sep');
      assert.equal(s.dataset['part'], 'placeholder-sep');
      assert.equal(s.textContent, ' \u00b7 ');
      assert.equal(s.hasAttribute('data-spaced'), true);
    }

    // Message -> Reply reuses every single text node and separator span in place.
    inp.placeholder = expectedReply;
    assert.equal(ph.textContent, expectedReply);
    assert.equal(ph.childNodes.length, 11);
    for (let i = 0; i < snap.length; i++) assert.strictEqual(ph.childNodes[i], snap[i], `node ${i} must be preserved in place`);

    // Plain placeholder (zero middle dots) collapses to a single reused text node.
    inp.placeholder = 'Search this page\u2026';
    assert.equal(ph.textContent, 'Search this page\u2026');
    assert.equal(ph.childNodes.length, 1);
    assert.strictEqual(ph.childNodes[0], snap[0]);

    // Unspaced custom middle dot is still styled as a separator without data-spaced.
    inp.placeholder = 'Note\u00b7draft';
    assert.equal(ph.textContent, 'Note\u00b7draft');
    assert.equal(ph.childNodes.length, 3);
    const bareSep = ph.childNodes[1] as FakeEl;
    assert.equal(bareSep.textContent, '\u00b7');
    assert.equal(bareSep.hasAttribute('data-spaced'), false);

    // Clearing placeholder empties overlay and removes data-placeholder; no-op repeat stays empty.
    inp.placeholder = '';
    assert.equal(ph.childNodes.length, 0);
    assert.equal(inp.hasAttribute('data-placeholder'), false);
    syncPh!(ph as unknown as HTMLElement, 'Type / for commands or ? to jump\u2026');
    assert.equal(ph.textContent, 'Type / for commands or ? to jump\u2026');
    assert.equal(ph.childNodes.length, 1);
  });

  it('task-449: debounces saveTargetDraft localStorage writes while keeping memory coherent and flushing on switch/clear/pagehide/sign-out', async () => {
    const helpers = await import('../components/omnibox_helpers.ts') as Record<string, unknown>;
    const flushTargetDrafts = helpers['flushTargetDrafts'] as ((bucket?: string) => void) | undefined;
    assert.equal(typeof flushTargetDrafts, 'function', 'flushTargetDrafts must be exported from omnibox_helpers.ts');

    const prevStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    const store = new Map<string, string>();
    let getCalls = 0;
    let setCalls = 0;
    let removeCalls = 0;
    Object.defineProperty(globalThis, 'localStorage', {
      configurable: true,
      value: {
        getItem: (k: string) => { getCalls += 1; return store.get(k) ?? null; },
        setItem: (k: string, v: string) => { setCalls += 1; store.set(k, v); },
        removeItem: (k: string) => { removeCalls += 1; store.delete(k); },
      },
    });
    try {
      clearOmniboxPersistence();
      getCalls = 0; setCalls = 0; removeCalls = 0;

      // Rapid interim dictation burst -> 0 synchronous localStorage.setItem calls, coherent in-memory reads.
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t1', 'one');
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t1', 'one two');
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t1', 'one two three');
      assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'default:t1'), 'one two three');
      assert.equal(setCalls, 0, 'rapid saveTargetDraft writes must be debounced off the hot path');
      assert.ok(getCalls <= 1, `expected <= 1 localStorage.getItem during burst, got ${getCalls}`);

      // Immediate flush (target switch) persists synchronously in 1 write.
      (saveTargetDraft as (b: string, s: string, t: string, o?: { immediate?: boolean }) => void)(
        'imp.omnibox.drafts.v2',
        'default:t1',
        'one two three',
        { immediate: true },
      );
      assert.equal(setCalls, 1);
      assert.deepEqual(JSON.parse(store.get('imp.omnibox.drafts.v2') ?? '{}'), { 'default:t1': 'one two three' });

      // Debounced write settles to localStorage after timer window.
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t2', 'draft two');
      assert.equal(setCalls, 1);
      await new Promise((r) => setTimeout(r, 350));
      assert.equal(setCalls, 2);
      assert.equal(JSON.parse(store.get('imp.omnibox.drafts.v2') ?? '{}')['default:t2'], 'draft two');

      // Explicit flushTargetDrafts() (used on pagehide / unmount) flushes immediately.
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t2', 'draft two updated');
      assert.equal(setCalls, 2);
      flushTargetDrafts!();
      assert.equal(setCalls, 3);
      assert.equal(JSON.parse(store.get('imp.omnibox.drafts.v2') ?? '{}')['default:t2'], 'draft two updated');

      // Flipping persistence host persist true -> false flushes any pending debounced draft first.
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t2', 'draft before disable');
      assert.equal(setCalls, 3);
      setOmniboxPersistenceHost({ persist: false });
      assert.equal(setCalls, 4);
      assert.equal(JSON.parse(store.get('imp.omnibox.drafts.v2') ?? '{}')['default:t2'], 'draft before disable');
      setOmniboxPersistenceHost({ persist: true });

      // Clear/submit (empty string) flushes immediately without leaving stale text.
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t1', '');
      assert.equal(setCalls, 5);
      assert.equal(JSON.parse(store.get('imp.omnibox.drafts.v2') ?? '{}')['default:t1'], undefined);

      // Sign-out (clearOmniboxPersistence) cancels pending timers so 0 stale data resurrects later.
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:t3', 'should vanish');
      clearOmniboxPersistence();
      assert.equal(store.get('imp.omnibox.drafts.v2'), undefined);
      assert.ok(removeCalls >= 1);
      const setsAfterClear = setCalls;
      await new Promise((r) => setTimeout(r, 350));
      assert.equal(setCalls, setsAfterClear, 'cancelled debounce timer must never write after clearOmniboxPersistence');
      assert.equal(store.get('imp.omnibox.drafts.v2'), undefined);
      assert.equal(loadTargetDraft('imp.omnibox.drafts.v2', 'default:t3'), '');
    } finally {
      clearOmniboxPersistence();
      if (prevStorage) Object.defineProperty(globalThis, 'localStorage', prevStorage);
      else delete (globalThis as Record<string, unknown>)['localStorage'];
    }
  });

  it('task-449: fast-paths single-paragraph plain-text updates in omnibox_markdown.ts and matches full rendering across all Markdown transitions', async () => {
    const md = await import('../components/omnibox_markdown.ts');
    class StubNode {
      nodeType: number;
      parentNode: StubEl | null = null;
      constructor(nodeType: number) { this.nodeType = nodeType; }
      get nextSibling(): StubNode | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.childNodes.indexOf(this);
        return i >= 0 ? (this.parentNode.childNodes[i + 1] ?? null) : null;
      }
    }
    class StubText extends StubNode {
      data: string;
      constructor(data: string) { super(3); this.data = data; }
    }
    class StubFrag extends StubNode {
      childNodes: StubNode[] = [];
      constructor() { super(11); }
      appendChild<T extends StubNode>(n: T): T { this.childNodes.push(n); return n; }
    }
    class StubEl extends StubNode {
      tagName: string;
      attrs = new Map<string, string>();
      childNodes: StubNode[] = [];
      replaceChildrenCalls = 0;
      constructor(tag: string) { super(1); this.tagName = tag.toUpperCase(); }
      get firstChild(): StubNode | null { return this.childNodes[0] ?? null; }
      get children(): StubEl[] { return this.childNodes.filter((c): c is StubEl => c instanceof StubEl); }
      get textContent(): string {
        return this.childNodes.map((c) => (c instanceof StubText ? c.data : (c as StubEl).textContent)).join('');
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      getAttributeNames(): string[] { return [...this.attrs.keys()]; }
      appendChild<T extends StubNode>(n: T): T {
        if (n instanceof StubFrag) {
          for (const c of n.childNodes) this.appendChild(c);
          n.childNodes = [];
          return n;
        }
        n.parentNode = this;
        this.childNodes.push(n);
        return n;
      }
      replaceChildren(...nodes: StubNode[]): void {
        this.replaceChildrenCalls += 1;
        for (const c of this.childNodes) c.parentNode = null;
        this.childNodes = [];
        for (const n of nodes) this.appendChild(n);
      }
      querySelector(sel: string): StubEl | null {
        const tag = sel.toUpperCase();
        for (const c of this.children) {
          if (c.tagName === tag) return c;
          const hit = c.querySelector(sel);
          if (hit) return hit;
        }
        return null;
      }
    }
    const stubDoc = {
      createElement: (tag: string) => new StubEl(tag),
      createTextNode: (data: string) => new StubText(data),
      createDocumentFragment: () => new StubFrag(),
    } as unknown as Document;

    const root = new StubEl('div');
    md.renderMarkdownToOmniboxDom(stubDoc, root as unknown as HTMLElement, 'hello');
    assert.equal(root.replaceChildrenCalls, 1);
    const pNode = root.firstChild as StubEl;
    const textNode = pNode.firstChild as StubText;
    assert.equal(pNode.tagName, 'P');
    assert.equal(textNode.data, 'hello');

    // Subsequent plain-text updates mutate the single Text node in place (0 replaceChildren).
    md.renderMarkdownToOmniboxDom(stubDoc, root as unknown as HTMLElement, 'hello world');
    md.renderMarkdownToOmniboxDom(stubDoc, root as unknown as HTMLElement, 'hello world live');
    assert.equal(root.replaceChildrenCalls, 1, 'single-paragraph plain-text updates must reuse existing <p> and Text node');
    assert.strictEqual(root.firstChild, pNode);
    assert.strictEqual(pNode.firstChild, textNode);
    assert.equal(textNode.data, 'hello world live');
    assert.equal(md.serializeOmniboxDom(root as unknown as HTMLElement), 'hello world live');

    // Every Markdown token, newline, and empty transition must render real DOM tags (not raw <p> text) and round-trip cleanly.
    const transitions: readonly {
      readonly sample: string;
      readonly expected: string;
      readonly assertDom: (r: StubEl) => void;
    }[] = [
      { sample: 'hello **bold**', expected: 'hello **bold**', assertDom: (r) => assert.equal(r.querySelector('strong')?.textContent, 'bold') },
      { sample: 'plain again', expected: 'plain again', assertDom: (r) => { assert.equal(r.children.length, 1); assert.equal(r.children[0]?.tagName, 'P'); assert.equal(r.querySelector('strong'), null); } },
      { sample: 'hello *italic*', expected: 'hello *italic*', assertDom: (r) => assert.equal(r.querySelector('em')?.textContent, 'italic') },
      { sample: 'hello _under_', expected: 'hello *under*', assertDom: (r) => assert.equal(r.querySelector('em')?.textContent, 'under') },
      { sample: 'hello snake_case_name', expected: 'hello snake_case_name', assertDom: (r) => { assert.equal(r.children.length, 1); assert.equal(r.querySelector('em'), null); } },
      { sample: 'hello `code`', expected: 'hello `code`', assertDom: (r) => assert.equal(r.querySelector('code')?.textContent, 'code') },
      { sample: 'hello ~~strike~~', expected: 'hello ~~strike~~', assertDom: (r) => assert.equal(r.querySelector('s')?.textContent, 'strike') },
      { sample: 'see [docs](https://example.com)', expected: 'see [docs](https://example.com)', assertDom: (r) => { const a = r.querySelector('a'); assert.equal(a?.textContent, 'docs'); assert.equal(a?.getAttribute('data-href'), 'https://example.com'); } },
      { sample: '# Heading one', expected: '# Heading one', assertDom: (r) => assert.equal(r.querySelector('h1')?.textContent, 'Heading one') },
      { sample: '- bullet item', expected: '- bullet item', assertDom: (r) => { assert.ok(r.querySelector('ul')); assert.equal(r.querySelector('li')?.textContent, 'bullet item'); } },
      { sample: '1. numbered item', expected: '1. numbered item', assertDom: (r) => { assert.ok(r.querySelector('ol')); assert.equal(r.querySelector('li')?.textContent, 'numbered item'); } },
      { sample: 'line one\n> quoted line', expected: 'line one\n> quoted line', assertDom: (r) => assert.equal(r.querySelector('blockquote')?.textContent, 'quoted line') },
      { sample: '```ts\nconst x = 1;\n```', expected: '```ts\nconst x = 1;\n```', assertDom: (r) => { const pre = r.querySelector('pre'); assert.equal(pre?.getAttribute('data-lang'), 'ts'); assert.equal(pre?.querySelector('code')?.textContent, 'const x = 1;'); } },
      { sample: 'line1\nline2', expected: 'line1\nline2', assertDom: (r) => { assert.deepEqual(r.children.map((c) => c.tagName), ['P', 'P']); assert.equal(r.children[0]?.textContent, 'line1'); assert.equal(r.children[1]?.textContent, 'line2'); } },
      { sample: '', expected: '', assertDom: (r) => assert.equal(r.childNodes.length, 0) },
      { sample: 'back to plain', expected: 'back to plain', assertDom: (r) => { assert.equal(r.children.length, 1); assert.equal(r.children[0]?.tagName, 'P'); assert.equal(r.children[0]?.childNodes.length, 1); assert.equal(r.children[0]?.firstChild?.nodeType, 3); } },
    ];
    for (const { sample, expected, assertDom } of transitions) {
      md.renderMarkdownToOmniboxDom(stubDoc, root as unknown as HTMLElement, sample, { allowQuote: true });
      assertDom(root);
      assert.equal(
        md.serializeOmniboxDom(root as unknown as HTMLElement),
        expected,
        `round-trip mismatch for ${JSON.stringify(sample)}`,
      );
      assert.equal(root.hasAttribute('data-empty'), sample.length === 0);
    }
  });

  it('recoverFilterFocus & createScopeFilterOps.clearFilter recover focus synchronously and after rAF-deferred hides/detaches without stealing focus', () => {
    class FocusEl {
      readonly tagName: string;
      parentElement: FocusEl | null = null;
      readonly attrs = new Map<string, string>();
      readonly listeners = new Map<string, Array<() => void>>();
      isConnected = true;
      hidden = false;
      focusCalls = 0;
      private readonly docRef: FocusDoc;

      constructor(docRef: FocusDoc, tag: string) {
        this.docRef = docRef;
        this.tagName = tag.toUpperCase();
      }
      get ownerDocument(): Document { return this.docRef as unknown as Document; }
      appendChild(child: FocusEl): FocusEl {
        child.parentElement = this;
        return child;
      }
      remove(): void {
        this.parentElement = null;
        this.isConnected = false;
        if (this.docRef.activeElement === this) this.docRef.activeElement = this.docRef.body;
      }
      hasAttribute(k: string): boolean { return k === 'hidden' ? this.hidden : this.attrs.has(k); }
      getAttribute(k: string): string | null { return k === 'hidden' ? (this.hidden ? '' : null) : (this.attrs.get(k) ?? null); }
      setAttribute(k: string, v: string): void {
        if (k === 'hidden') this.hidden = true;
        else this.attrs.set(k, v);
      }
      removeAttribute(k: string): void {
        if (k === 'hidden') this.hidden = false;
        else this.attrs.delete(k);
      }
      closest(sel: string): FocusEl | null {
        if (sel !== '[hidden]') return null;
        for (let c: FocusEl | null = this; c; c = c.parentElement) if (c.hidden) return c;
        return null;
      }
      contains(other: FocusEl | null): boolean {
        for (let c: FocusEl | null = other; c; c = c.parentElement) if (c === this) return true;
        return false;
      }
      addEventListener(type: string, fn: () => void): void {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      }
      focus(): void {
        this.focusCalls += 1;
        this.docRef.activeElement = this;
      }
      blur(): void {
        if (this.docRef.activeElement === this) this.docRef.activeElement = this.docRef.body;
        const list = this.listeners.get('blur') ?? [];
        this.listeners.delete('blur');
        for (const fn of list) fn();
      }
      querySelector(): null { return null; }
      querySelectorAll(): FocusEl[] { return []; }
    }

    class FocusDoc {
      readonly documentElement: FocusEl;
      readonly body: FocusEl;
      activeElement: FocusEl | null;
      defaultView: {
        requestAnimationFrame?: (cb: (ts: number) => void) => number;
        cancelAnimationFrame?: (id: number) => void;
      } | null;
      readonly rafs = new Map<number, (ts: number) => void>();
      nextRafId = 1;
      rafScheduled = 0;

      constructor(withRaf = true) {
        this.documentElement = new FocusEl(this, 'html');
        this.body = this.documentElement.appendChild(new FocusEl(this, 'body'));
        this.activeElement = this.body;
        this.defaultView = withRaf
          ? {
              requestAnimationFrame: (cb) => {
                this.rafScheduled += 1;
                const id = this.nextRafId++;
                this.rafs.set(id, cb);
                return id;
              },
              cancelAnimationFrame: (id) => {
                this.rafs.delete(id);
              },
            }
          : null;
      }
      flushRaf(): void {
        const batch = [...this.rafs.entries()];
        this.rafs.clear();
        for (const [, cb] of batch) cb(16);
      }
    }

    const asDoc = (d: FocusDoc): Document => d as unknown as Document;
    const asEl = (e: FocusEl): HTMLElement => e as unknown as HTMLElement;

    // 1. Synchronous recovery when prev is immediately detached.
    {
      const doc = new FocusDoc();
      const pane = doc.body.appendChild(new FocusEl(doc, 'section'));
      const btn = pane.appendChild(new FocusEl(doc, 'imp-button'));
      btn.focus();
      btn.remove();
      recoverFilterFocus(asDoc(doc), asEl(btn), asEl(pane));
      assert.strictEqual(doc.activeElement, pane);
      assert.equal(pane.getAttribute('tabindex'), '-1');
      assert.equal(doc.rafScheduled, 0, 'sync recovery must not schedule redundant rAF');
      pane.blur();
      assert.equal(pane.getAttribute('tabindex'), null, 'temporary tabindex removed on blur');
    }

    // 2. rAF-deferred hidden=true (Drafts Clear button) and detach (Chat thread Clear filter) via createScopeFilterOps.
    for (const mode of ['hide', 'detach'] as const) {
      const doc = new FocusDoc();
      const shell = doc.body.appendChild(new FocusEl(doc, 'main'));
      const root = shell.appendChild(new FocusEl(doc, 'section'));
      const card = root.appendChild(new FocusEl(doc, 'imp-state-card'));
      const btn = card.appendChild(new FocusEl(doc, 'imp-button'));
      const ac = new AbortController();
      let filterQ = 'no-match';
      registerPageSearch(asEl(root), {
        id: `test.${mode}`,
        label: 'Search',
        getFilter: () => filterQ,
        clearFilter: () => {
          filterQ = '';
          // Queue deferred effect on rAF just like workbench frameQueue.
          doc.defaultView!.requestAnimationFrame!(() => {
            if (mode === 'hide') {
              btn.hidden = true;
              doc.activeElement = doc.body;
            } else {
              card.hidden = true;
              btn.remove();
            }
          });
        },
        getItems: () => [],
      }, ac.signal);

      const ops = createScopeFilterOps(
        { omnibox: { ownerDocument: asDoc(doc) }, shell: asEl(shell), getViewRoot: () => asEl(root), signal: ac.signal },
        () => [{ root: asEl(root) }],
      );
      btn.focus();
      assert.equal(ops.clearFilter(asEl(root), { restoreFocus: true, reason: 'escape' }), true);
      assert.strictEqual(doc.activeElement, btn, `${mode}: focus stays on still-visible button synchronously`);
      doc.flushRaf();
      assert.strictEqual(doc.activeElement, root, `${mode}: deferred rAF recovers focus to root after button hides/detaches`);
      ac.abort();
    }

    // 3. No focus steal when caller/user intentionally moves focus to another live element before rAF,
    //    and no recovery when prev remains connected, visible, and focused on rAF.
    {
      const doc = new FocusDoc();
      const root = doc.body.appendChild(new FocusEl(doc, 'section'));
      const btn = root.appendChild(new FocusEl(doc, 'button'));
      const other = root.appendChild(new FocusEl(doc, 'input'));
      btn.focus();
      recoverFilterFocus(asDoc(doc), asEl(btn), asEl(root));
      // User moves focus to `other` before rAF while `btn` hides.
      other.focus();
      btn.hidden = true;
      doc.flushRaf();
      assert.strictEqual(doc.activeElement, other, 'must not steal focus from another live element');
      assert.equal(root.focusCalls, 0);

      // Prev remains visible and focused through rAF.
      const btn2 = root.appendChild(new FocusEl(doc, 'button'));
      btn2.focus();
      recoverFilterFocus(asDoc(doc), asEl(btn2), asEl(root));
      doc.flushRaf();
      assert.strictEqual(doc.activeElement, btn2, 'must leave live focused prev untouched');
      assert.equal(root.focusCalls, 0);
    }

    // 4. Fallback to opts.shell when root itself becomes hidden/detached on rAF, and clean no-op if shell is disconnected.
    {
      const doc = new FocusDoc();
      const shell = doc.body.appendChild(new FocusEl(doc, 'main'));
      const root = shell.appendChild(new FocusEl(doc, 'section'));
      const btn = root.appendChild(new FocusEl(doc, 'button'));
      const ac = new AbortController();
      let active = true;
      registerPageSearch(asEl(root), {
        id: 'test.root-hide',
        label: 'Search',
        getFilter: () => (active ? 'q' : ''),
        clearFilter: () => {
          active = false;
          doc.defaultView!.requestAnimationFrame!(() => {
            root.hidden = true;
            doc.activeElement = doc.body;
          });
        },
        getItems: () => [],
      }, ac.signal);
      const ops = createScopeFilterOps(
        { omnibox: { ownerDocument: asDoc(doc) }, shell: asEl(shell), getViewRoot: () => asEl(root), signal: ac.signal },
        () => [{ root: asEl(root) }],
      );
      btn.focus();
      assert.equal(ops.clearFilter(asEl(root), { restoreFocus: true }), true);
      doc.flushRaf();
      assert.strictEqual(doc.activeElement, shell, 'falls back to opts.shell when root hides on rAF');

      // Disconnected shell: clean no-op.
      active = true;
      root.hidden = false;
      btn.focus();
      assert.equal(ops.clearFilter(asEl(root), { restoreFocus: true }), true);
      shell.remove();
      doc.flushRaf();
      assert.strictEqual(doc.activeElement, doc.body, 'clean no-op when shell is disconnected');
      ac.abort();
    }

    // 5. No-rAF environment (defaultView absent) still recovers synchronously and no-ops cleanly when prev stays visible.
    {
      const doc = new FocusDoc(false);
      const root = doc.body.appendChild(new FocusEl(doc, 'section'));
      const btn = root.appendChild(new FocusEl(doc, 'button'));
      btn.focus();
      recoverFilterFocus(asDoc(doc), asEl(btn), asEl(root));
      assert.strictEqual(doc.activeElement, btn);
      assert.equal(root.focusCalls, 0);

      btn.remove();
      recoverFilterFocus(asDoc(doc), asEl(btn), asEl(root));
      assert.strictEqual(doc.activeElement, root);
    }

    // 6. Coalescing: consecutive direct recoverFilterFocus calls on the same doc schedule a single active rAF.
    {
      const doc = new FocusDoc();
      const paneA = doc.body.appendChild(new FocusEl(doc, 'section'));
      const paneB = doc.body.appendChild(new FocusEl(doc, 'section'));
      const btn = paneA.appendChild(new FocusEl(doc, 'button'));
      btn.focus();
      recoverFilterFocus(asDoc(doc), asEl(btn), asEl(paneA));
      recoverFilterFocus(asDoc(doc), asEl(btn), asEl(paneB));
      assert.equal(doc.rafs.size, 1, 'consecutive calls coalesce to one active rAF');
      btn.remove();
      doc.flushRaf();
      assert.strictEqual(doc.activeElement, paneB);
    }
  });

  it('task-965: skips sync getSelection/selectionStart/scrollHeight flushes when empty or unfocused while preserving focused selection and blur snapshot', () => {
    type Listener = (ev: Record<string, unknown>) => void;
    class EvTarget {
      readonly listeners = new Map<string, Set<Listener>>();
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let s = this.listeners.get(type);
        if (!s) { s = new Set(); this.listeners.set(type, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => { s!.delete(fn); }, { once: true });
      }
      dispatchEvent(ev: Record<string, unknown>): boolean {
        for (const fn of [...(this.listeners.get(String(ev['type'])) ?? [])]) fn(ev);
        return !ev['defaultPrevented'];
      }
    }
    class MNode extends EvTarget {
      readonly nodeType: number;
      readonly tagName: string;
      readonly ownerDocument: MDoc;
      readonly childNodes: MNode[] = [];
      readonly attrs = new Map<string, string>();
      readonly style: Record<string, string> = {};
      readonly dataset: Record<string, string>;
      parentNode: MNode | null = null;
      parentElement: MNode | null = null;
      data: string;
      contentEditable = 'inherit';
      spellcheck = false;
      tabIndex = -1;
      constructor(doc: MDoc, nodeType: number, tag: string, data = '') {
        super();
        this.ownerDocument = doc;
        this.nodeType = nodeType;
        this.tagName = tag.toUpperCase();
        this.data = data;
        const attrs = this.attrs;
        this.dataset = new Proxy<Record<string, string>>({}, {
          get: (_t, p) => (typeof p === 'string' ? attrs.get(`data-${p.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`) : undefined),
          set: (_t, p, v) => { if (typeof p === 'string') attrs.set(`data-${p.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`, String(v)); return true; },
          deleteProperty: (_t, p) => { if (typeof p === 'string') attrs.delete(`data-${p.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`); return true; },
        });
      }
      get firstChild(): MNode | null { return this.childNodes[0] ?? null; }
      get lastChild(): MNode | null { return this.childNodes[this.childNodes.length - 1] ?? null; }
      get children(): MNode[] { return this.childNodes.filter((c) => c.nodeType === 1); }
      get firstElementChild(): MNode | null { return this.children[0] ?? null; }
      get lastElementChild(): MNode | null { const cs = this.children; return cs[cs.length - 1] ?? null; }
      get nextSibling(): MNode | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.childNodes.indexOf(this);
        return i >= 0 ? (this.parentNode.childNodes[i + 1] ?? null) : null;
      }
      get textContent(): string {
        return this.nodeType === 3 ? this.data : this.childNodes.map((c) => c.textContent).join('');
      }
      set textContent(v: string) {
        if (this.nodeType === 3) { this.data = v; return; }
        this.replaceChildren(...(v ? [this.ownerDocument.createTextNode(v)] : []));
      }
      appendChild(c: MNode): MNode {
        if (c.parentNode) {
          const i = c.parentNode.childNodes.indexOf(c);
          if (i >= 0) c.parentNode.childNodes.splice(i, 1);
        }
        c.parentNode = this;
        c.parentElement = this.nodeType === 1 ? this : null;
        this.childNodes.push(c);
        return c;
      }
      replaceChildren(...kids: MNode[]): void {
        for (const ch of this.childNodes) { ch.parentNode = null; ch.parentElement = null; }
        this.childNodes.length = 0;
        for (const k of kids) this.appendChild(k);
      }
      contains(n: MNode | null): boolean {
        for (let c = n; c; c = c.parentNode) if (c === this) return true;
        return false;
      }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      getAttributeNames(): string[] { return [...this.attrs.keys()]; }
      toggleAttribute(k: string, force?: boolean): boolean {
        const next = force === undefined ? !this.attrs.has(k) : Boolean(force);
        if (next) this.attrs.set(k, ''); else this.attrs.delete(k);
        return next;
      }
    }
    class MRange {
      startContainer!: MNode;
      startOffset = 0;
      endContainer!: MNode;
      endOffset = 0;
      setStart(n: MNode, o: number): void { this.startContainer = n; this.startOffset = o; }
      setEnd(n: MNode, o: number): void { this.endContainer = n; this.endOffset = o; }
    }
    let getSelCalls = 0;
    let curRange: MRange | null = null;
    const sel = {
      anchorNode: null as MNode | null,
      focusNode: null as MNode | null,
      get rangeCount(): number { return curRange ? 1 : 0; },
      getRangeAt: (): MRange => curRange!,
      removeAllRanges(): void { curRange = null; this.anchorNode = null; this.focusNode = null; },
      addRange(r: MRange): void { curRange = r; this.anchorNode = r.startContainer; this.focusNode = r.endContainer; },
    };
    class MDoc extends EvTarget {
      activeElement: MNode | null = null;
      readonly defaultView = {
        getSelection: () => { getSelCalls++; return sel; },
      };
      createElement(tag: string): MNode { return new MNode(this, 1, tag); }
      createTextNode(text: string): MNode { return new MNode(this, 3, '#text', text); }
      createRange(): MRange { return new MRange(); }
    }

    const doc = new MDoc();
    const rawInp = doc.createElement('div');
    const ac = new AbortController();
    const md = attachOmniboxMarkdownEditor(rawInp as unknown as HTMLDivElement, {
      allowQuote: () => true,
      isMac: () => false,
      onChange: () => {},
      onUserEdit: () => {},
    });
    md.bindSignal(ac.signal);
    const inp = md.element;

    // 1. Unfocused empty & non-empty readSel / applySel must make 0 getSelection() calls.
    getSelCalls = 0;
    assert.equal(inp.selectionStart, 0);
    assert.equal(inp.selectionEnd, 0);
    inp.setSelectionRange(0, 0);
    assert.equal(getSelCalls, 0, 'unfocused empty readSel/applySel must make 0 getSelection() calls');

    md.setValue('hello world');
    getSelCalls = 0;
    assert.equal(inp.selectionStart, 11);
    assert.equal(inp.selectionEnd, 11);
    inp.setSelectionRange(2, 7);
    assert.equal(inp.selectionStart, 2);
    assert.equal(inp.selectionEnd, 7);
    assert.equal(getSelCalls, 0, 'unfocused non-empty readSel/applySel must make 0 getSelection() calls');

    // 2. Focused setSelectionRange, live DOM selection readSel, and blur -> readSel snapshot.
    doc.activeElement = rawInp;
    getSelCalls = 0;
    inp.setSelectionRange(1, 4);
    assert.equal(getSelCalls, 1, 'focused applySel updates live DOM selection');
    assert.equal(inp.selectionStart, 1);
    assert.equal(inp.selectionEnd, 4);

    // Move live DOM selection while focused without firing selectionchange, then blur immediately.
    const tn = rawInp.firstChild!.firstChild!;
    const moved = doc.createRange();
    moved.setStart(tn, 6);
    moved.setEnd(tn, 10);
    sel.addRange(moved);
    rawInp.dispatchEvent({ type: 'blur' });
    doc.activeElement = null;
    getSelCalls = 0;
    assert.equal(inp.selectionStart, 6, 'blur must snapshot live DOM selection before focus leaves');
    assert.equal(inp.selectionEnd, 10);
    assert.equal(getSelCalls, 0, 'post-blur unfocused readSel must read cached lastSel with 0 getSelection() calls');

    // Focused empty input: readSel returns {0,0} with 0 getSelection() calls.
    doc.activeElement = rawInp;
    md.setValue('');
    getSelCalls = 0;
    assert.equal(inp.selectionStart, 0);
    assert.equal(inp.selectionEnd, 0);
    assert.equal(getSelCalls, 0, 'focused empty readSel must make 0 getSelection() calls');
    ac.abort();

    // 3. ImpOmnibox._evalTrigger and set target skip selectionStart/scrollHeight when empty or draft unchanged.
    clearOmniboxPersistence();
    let selStartReads = 0;
    let scrollHeightReads = 0;
    let closeCalls = 0;
    let openCalls = 0;
    const providerQueries: Array<{ targetId: string | null; query: string; trigger: string }> = [];
    const attrs = new Map<string, string>();
    const fakeInp = {
      value: '',
      placeholder: '',
      dataset: {} as Record<string, string>,
      style: { overflowY: 'hidden' },
      get selectionStart(): number { selStartReads++; return this.value.length; },
      get scrollHeight(): number { scrollHeightReads++; return 20; },
      getAttribute: () => null,
      setAttribute: () => {},
      setSelectionRange: () => {},
    };
    const box = Object.assign(Object.create(ImpOmnibox.prototype) as Record<string, unknown>, {
      isConnected: true,
      dataset: {} as Record<string, string>,
      getAttribute: (k: string) => attrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
      hasAttribute: (k: string) => attrs.has(k),
      toggleAttribute: (k: string, force?: boolean) => {
        const next = force === undefined ? !attrs.has(k) : Boolean(force);
        if (next) attrs.set(k, ''); else attrs.delete(k);
        return next;
      },
      _ac: new AbortController(),
      _scope: 't965',
      _value: '',
      _preCmd: '',
      _dismissed: null,
      _target: null,
      _providers: [{
        id: 'p',
        triggers: ['?', '/'],
        query: (ctx: { trigger: string; query: string; target: { id: string } | null }) => {
          providerQueries.push({ targetId: ctx.target?.id ?? null, query: ctx.query, trigger: ctx.trigger });
          return [{ id: 'it-1', label: 'Item 1' }];
        },
      }],
      _results: [],
      _match: null,
      _activeIdx: -1,
      _pendingAsync: 0,
      _qSeq: 0,
      _srchCaret: -1,
      _composing: false,
      _popOpen: { peek: () => false, value: false },
      _modalOpen: { peek: () => false, value: false },
      _input: fakeInp,
      _md: { setValue: (v: string) => { fakeInp.value = v; } },
      _syncTarget: () => {},
      _syncSend: () => {},
      _closePopup: () => { closeCalls++; (box as Record<string, unknown>)['_match'] = null; },
      _openPopup: () => { openCalls++; },
      _renderList: () => {},
      _setPageAttr: () => {},
      _respTarget: () => box,
      _drivable: null,
    }) as InstanceType<typeof ImpOmnibox> & Record<string, unknown>;

    // Empty dock _evalTrigger -> 0 selectionStart reads and closes popup.
    (box['_evalTrigger'] as () => void).call(box);
    assert.equal(selStartReads, 0, 'empty dock _evalTrigger must not read selectionStart');
    assert.equal(closeCalls, 1);

    // Search mode with open modal and empty value -> still runs providers with caret=0 and 0 selectionStart reads!
    attrs.set('mode', 'search');
    (box['_modalOpen'] as { peek: () => boolean; value: boolean }).peek = () => true;
    (box['_evalTrigger'] as () => void).call(box);
    assert.equal(selStartReads, 0, 'empty search _evalTrigger must use caret=0 without reading selectionStart');
    assert.equal(openCalls, 1, 'empty open search mode must still open popup and run providers');
    assert.equal(providerQueries.length, 1);
    attrs.delete('mode');
    (box['_modalOpen'] as { peek: () => boolean; value: boolean }).peek = () => false;

    // set target with empty draft ('' -> ''): 0 selectionStart reads, 0 scrollHeight reads.
    selStartReads = 0;
    scrollHeightReads = 0;
    box['_match'] = null;
    box.target = { id: 'task:1', label: 'Task 1' };
    assert.equal(selStartReads, 0, 'set target with unchanged empty draft must not read selectionStart');
    assert.equal(scrollHeightReads, 0, 'set target with unchanged empty draft must not read scrollHeight');

    // set target when non-empty draft matches current value and no popup match is open: 0 selectionStart & 0 scrollHeight reads.
    saveTargetDraft('imp.omnibox.drafts.v2', 't965:task:2', 'same draft text', { immediate: true });
    box['_value'] = 'same draft text';
    fakeInp.value = 'same draft text';
    box['_preCmd'] = 'stale-pre';
    box['_match'] = null;
    selStartReads = 0;
    scrollHeightReads = 0;
    box.target = { id: 'task:2', label: 'Task 2' };
    assert.equal(box['_preCmd'], '', 'set target must still clear _preCmd when draft matches current value');
    assert.equal(selStartReads, 0, 'set target with unchanged non-empty draft and closed popup must not read selectionStart');
    assert.equal(scrollHeightReads, 0, 'set target with unchanged non-empty draft must not read scrollHeight');

    // set target when draft matches current value AND _match is open: re-evaluates target-scoped providers.
    saveTargetDraft('imp.omnibox.drafts.v2', 't965:task:3', 'hey @m', { immediate: true });
    box['_value'] = 'hey @m';
    fakeInp.value = 'hey @m';
    box['_providers'] = [{
      id: 'p',
      triggers: ['@', '?', '/'],
      query: (ctx: { trigger: string; query: string; target: { id: string } | null }) => {
        providerQueries.push({ targetId: ctx.target?.id ?? null, query: ctx.query, trigger: ctx.trigger });
        return [{ id: 'it-1', label: 'Item 1' }];
      },
    }];
    box['_match'] = { trigger: '@', query: 'm', start: 4, end: 6 };
    providerQueries.length = 0;
    box.target = { id: 'task:3', label: 'Task 3' };
    assert.equal(providerQueries.length, 1, 'set target with open popup match must re-evaluate target-scoped providers');
    assert.equal(providerQueries[0]!.targetId, 'task:3');
    clearOmniboxPersistence();
  });

  it('stamps <imp-message> <time>.title lazily on pointerenter/focusin, refreshes/clears on timestamp mutation, and adds audit focusin without listener leaks', async () => {
    // 1. Exercise real ImpMessage._ensureChrome + _sync + disconnectedCallback/reconnect.
    type LFn = (ev?: Record<string, unknown>) => void;
    class MiniEl {
      readonly tagName: string;
      readonly ownerDocument: MiniDoc;
      className = '';
      textContent = '';
      title = '';
      hidden = false;
      dateTime = '';
      type = '';
      name = '';
      src = '';
      size = '';
      tone = '';
      variant = '';
      streaming = false;
      ariaHidden = '';
      tabIndex = -1;
      dataset: Record<string, string> = {};
      style: Record<string, string> = {};
      parentElement: MiniEl | null = null;
      children: MiniEl[] = [];
      readonly attrs = new Map<string, string>();
      readonly listeners = new Map<string, Set<LFn>>();
      constructor(tag: string, doc: MiniDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get firstChild(): MiniEl | null { return this.children[0] ?? null; }
      get lastChild(): MiniEl | null { return this.children[this.children.length - 1] ?? null; }
      get childNodes(): MiniEl[] { return this.children; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      toggleAttribute(k: string, f?: boolean): boolean {
        const next = f === undefined ? !this.attrs.has(k) : Boolean(f);
        if (next) this.attrs.set(k, ''); else this.attrs.delete(k);
        return next;
      }
      insertBefore(c: MiniEl, ref: MiniEl | null): MiniEl {
        if (c.parentElement) c.parentElement.children = c.parentElement.children.filter((x) => x !== c);
        c.parentElement = this;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, c); else this.children.push(c);
        return c;
      }
      appendChild(c: MiniEl): MiniEl { return this.insertBefore(c, null); }
      append(...nodes: MiniEl[]): void { for (const n of nodes) this.appendChild(n); }
      addEventListener(type: string, fn: LFn, opts?: { signal?: AbortSignal; once?: boolean }): void {
        if (opts?.signal?.aborted) return;
        const wrapped: LFn = opts?.once
          ? (ev) => { this.listeners.get(type)?.delete(wrapped); fn(ev); }
          : fn;
        let s = this.listeners.get(type);
        if (!s) { s = new Set(); this.listeners.set(type, s); }
        s.add(wrapped);
        opts?.signal?.addEventListener('abort', () => { s!.delete(wrapped); if (!s!.size) this.listeners.delete(type); }, { once: true });
      }
      emit(type: string, ev: Record<string, unknown> = {}): void {
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
      }
      querySelector(sel: string): MiniEl | null {
        if (sel.includes('swarm-audit-time')) return this.children.find((c) => c.className.includes('swarm-audit-time')) ?? null;
        return null;
      }
    }
    class MiniDoc {
      readonly listeners = new Map<string, Set<LFn>>();
      createElement(tag: string): MiniEl { return new MiniEl(tag, this); }
      createTextNode(t: string): MiniEl { const n = new MiniEl('#text', this); n.textContent = t; return n; }
      addEventListener(type: string, fn: LFn, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let s = this.listeners.get(type);
        if (!s) { s = new Set(); this.listeners.set(type, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => { s!.delete(fn); if (!s!.size) this.listeners.delete(type); }, { once: true });
      }
    }

    const doc = new MiniDoc();
    const t1 = Date.UTC(2026, 11, 28, 14, 30, 0);
    const t2 = Date.UTC(2026, 11, 27, 9, 15, 0);
    const mkMsgHost = (): InstanceType<typeof ImpMessage> & MiniEl => {
      const base = new MiniEl('imp-message', doc);
      const host = Object.assign(Object.create(ImpMessage.prototype) as InstanceType<typeof ImpMessage> & MiniEl, base);
      for (const k of ['setAttribute', 'getAttribute', 'hasAttribute', 'removeAttribute', 'toggleAttribute', 'insertBefore', 'appendChild', 'append', 'addEventListener', 'emit'] as const) {
        (host as unknown as Record<string, unknown>)[k] = MiniEl.prototype[k].bind(host);
      }
      Object.defineProperty(host, 'firstChild', { get: () => host.children[0] ?? null, configurable: true });
      return host;
    };

    const msg = mkMsgHost();
    msg.author = 'Mira';
    msg.timestamp = t1;
    let ac = new AbortController();
    (msg as unknown as Record<string, unknown>)['_ac'] = ac;
    (msg as unknown as { _ensureChrome: (s: AbortSignal) => void; _sync: () => void })._ensureChrome(ac.signal);
    (msg as unknown as { _sync: () => void })._sync();
    const timeEl = (msg as unknown as Record<string, unknown>)['_timeEl'] as MiniEl;

    // Zero eager Intl formatting on initial mount/render: title stays empty until pointerenter or focusin.
    assert.equal(timeEl.title, '');
    assert.equal(msg.listeners.get('pointerenter')?.size, 1);
    assert.equal(msg.listeners.get('focusin')?.size, 1);

    // Reconnect (abort + _ensureChrome) must not leak duplicate listeners.
    ac.abort();
    assert.equal(msg.listeners.get('pointerenter')?.size ?? 0, 0);
    assert.equal(msg.listeners.get('focusin')?.size ?? 0, 0);
    ac = new AbortController();
    (msg as unknown as Record<string, unknown>)['_ac'] = ac;
    (msg as unknown as { _ensureChrome: (s: AbortSignal) => void; _sync: () => void })._ensureChrome(ac.signal);
    (msg as unknown as { _sync: () => void })._sync();
    assert.equal(msg.listeners.get('pointerenter')?.size, 1);
    assert.equal(msg.listeners.get('focusin')?.size, 1);
    assert.equal(timeEl.title, '');

    // pointerenter stamps full style:'long' title.
    msg.emit('pointerenter');
    assert.equal(timeEl.title, formatDate(t1, { style: 'long' }));

    // Timestamp mutation after title was populated updates title immediately.
    msg.timestamp = t2;
    assert.equal(timeEl.title, formatDate(t2, { style: 'long' }));

    // Clearing to literal ('just now') via attributeChangedCallback (which mirrors real custom-element setAttribute),
    // empty (''), or out-of-range clears title cleanly.
    const setAttr = msg.setAttribute.bind(msg);
    const rmAttr = msg.removeAttribute.bind(msg);
    msg.setAttribute = (k: string, v: string): void => {
      const prev = msg.getAttribute(k);
      setAttr(k, v);
      if (ImpMessage.observedAttributes.includes(k as (typeof ImpMessage.observedAttributes)[number])) {
        msg.attributeChangedCallback(k, prev, v);
      }
    };
    msg.removeAttribute = (k: string): void => {
      const prev = msg.getAttribute(k);
      rmAttr(k);
      if (ImpMessage.observedAttributes.includes(k as (typeof ImpMessage.observedAttributes)[number])) {
        msg.attributeChangedCallback(k, prev, null);
      }
    };
    msg.timestamp = 'just now';
    assert.equal(timeEl.title, '');
    msg.timestamp = t1;
    // After clearing to non-date, title stays lazy again until next hover/focus.
    assert.equal(timeEl.title, '');
    msg.emit('focusin');
    assert.equal(timeEl.title, formatDate(t1, { style: 'long' }));
    msg.timestamp = '';
    assert.equal(timeEl.title, '');
    msg.timestamp = t2;
    assert.equal(timeEl.title, '');
    msg.emit('focusin');
    assert.equal(timeEl.title, formatDate(t2, { style: 'long' }));
    msg.timestamp = 1e16;
    assert.equal(timeEl.title, '');
    ac.abort();

    // 2. Exercise real swarm renderStreamRow for audit-cluster focusin/pointerenter + message data-full-time parity.
    const { renderStreamRow } = await import('../../../packages/swarm/ui/message_body.ts');
    const swarmBodySrc = readFileSync(join(ROOT_DIR, 'packages', 'swarm', 'ui', 'message_body.ts'), 'utf8');
    assert.ok(!swarmBodySrc.includes('.imp-message-time'), 'swarm message_body.ts must not duplicate <imp-message> <time>.title stamping');
    assert.ok(swarmBodySrc.includes("im.setAttribute('data-full-time'"), 'swarm message_body.ts must preserve data-full-time');
    const auditAc = new AbortController();
    const auditHooks = { signal: auditAc.signal, getKnowledge: () => new Map() } as unknown as Parameters<typeof renderStreamRow>[2];
    const mkAuditMsg = (id: string, createdAt: number) => ({
      id, author: 'system', authorKind: 'system' as const, body: 'Updated', createdAt,
      status: 'sent' as const, pending: false, tainted: false, replyCount: 0, replyAuthors: [],
      mentions: [], about: [], cites: [], attachments: [], reactions: [],
    });
    const clusterRow = renderStreamRow(
      doc as unknown as Document,
      { kind: 'audit-cluster', key: 'ac-1', expanded: false, messages: [mkAuditMsg('a1', t1)] },
      auditHooks,
      { nowMs: Date.UTC(2026, 11, 29, 12, 0, 0) },
    ) as unknown as MiniEl;
    const clusterTime = clusterRow.children.find((c) => c.className === 'swarm-audit-time')!;
    assert.equal(clusterRow.tabIndex, 0, 'audit-cluster row must be keyboard-focusable');
    assert.equal(clusterTime.title, '', 'audit-cluster must avoid eager Intl formatting on mount');
    clusterRow.emit('focusin');
    assert.equal(clusterTime.title, formatDate(t1, { style: 'long' }), 'focusin on focusable audit-cluster row stamps auditTime.title');
    assert.equal(clusterRow.listeners.get('focusin')?.size ?? 0, 0, 'once: true removes focusin listener after firing');

    const singleAudit = renderStreamRow(
      doc as unknown as Document,
      { kind: 'audit', key: 'a-2', message: mkAuditMsg('a2', t2) },
      auditHooks,
      { nowMs: Date.UTC(2026, 11, 29, 12, 0, 0) },
    ) as unknown as MiniEl;
    const singleTime = singleAudit.children.find((c) => c.className === 'swarm-audit-time')!;
    assert.equal(singleTime.title, '');
    singleAudit.emit('pointerenter');
    assert.equal(singleTime.title, formatDate(t2, { style: 'long' }));
    auditAc.abort();
  });
});
