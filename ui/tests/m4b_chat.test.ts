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
  ENTER_NEWLINE_MEDIA, clearOmniboxPersistence, getOmniboxFrecency, isImeComposing, isOmniboxFocusStroke,
  loadTargetDraft, matchTrigger, prefersEnterNewline, recordOmniboxFrecency, resolveEnterKeyAction,
  resolveEnterKeyHint, saveTargetDraft, scoreFuzzyQuery, watchEnterNewline,
} = await import('../components/omnibox.ts');
const {
  OMNIBOX_FILTER_PILLS, createOmniboxVersionedCache,
  groupAndCapOmniboxResults, matchOmniboxTrigger,
  scoreOmniboxCandidate, splitOmniboxLabelSpans,
} = await import('../components/omnibox_helpers.ts');
const {
  isSafeMarkdownUrl, matchBlockMarkdownTrigger, matchFenceOpenLine,
  matchInlineMarkdownTrigger, parseInlineMarkdown, parseMarkdownBlocks,
} = await import('../components/omnibox_markdown.ts');
const { normalizeMessageTime } = await import('../components/message.ts');
const { hasIcon } = await import('../components/icon.ts');
const { eventToStroke } = await import('../core/key.ts');

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const ROOT_DIR = resolve(UI_DIR, '..');
const M4B = ['omnibox', 'feed', 'message', 'composer'] as const;
const MAX_TOTAL_LOC = 1_500;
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
  // Runtime layout reserved insets defined by ui/SPEC.md §5.1 / ui/core/floating.ts.
  for (const rt of ['--imp-reserve-bottom', '--imp-reserve-top', '--imp-reserve-start', '--imp-reserve-end', '--imp-vk-inset', '--imp-transform-origin']) {
    out.add(rt);
  }
  return out;
}

describe('Phase 2 M4-B — static boundaries, LOC, bundle size & prod manifest', () => {
  it('enforces <= 1,500 total TS LOC, <= 12 KiB/module gz, 0 Shadow DOM/innerHTML/any/@ts-*/domain symbols', () => {
    let totalLoc = 0;
    const forbidden = [
      /\battachShadow\b/, /\bshadowRoot\b/, /\binnerHTML\b/, /\bouterHTML\b/,
      /\binsertAdjacentHTML\b/, /\bdocument\.write\b/, /\beval\s*\(/, /\bnew\s+Function\b/,
      /@ts-(?:ignore|expect-error|nocheck)/, /:\s*any\b/, /\bas\s+any\b/,
      /\bwindow\.(?:IMP|TMUX|__IMP)/, /\bfetch\s*\(/, /\bXMLHttpRequest\b/, /\bEventSource\b/,
      /\b(?:channel_read|channel_post|task_create|kanban|swarm|board_id|task_id)\b/i,
      /\bfetch\s*\(|new\s+(?:WebSocket|EventSource)\b/,
    ];
    for (const name of [...M4B, 'omnibox_helpers', 'omnibox_markdown'] as const) {
      const tsPath = join(UI_DIR, 'components', `${name}.ts`);
      const ts = readFileSync(tsPath, 'utf8');
      for (const re of forbidden) assert.equal(re.test(ts), false, `${name}.ts matched forbidden ${re}`);
    }
    for (const helper of ['omnibox_helpers', 'omnibox_markdown'] as const) {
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
    const manifest = JSON.parse(readFileSync(join(ROOT_DIR, 'ui/dist/asset_manifest.json'), 'utf8')) as {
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

  it('parses strictly leading ?, / and caret-local @ (and optional inline /) while keeping prose, #, :, > quiet', () => {
    const all = new Set(['?', '/', '@'] as const);
    assert.deepEqual(matchTrigger('?', 1, all), { trigger: '?', query: '', start: 0, end: 1 });
    assert.deepEqual(matchTrigger('?quota', 6, all), { trigger: '?', query: 'quota', start: 0, end: 6 });
    assert.deepEqual(matchTrigger('?  agent row', 12, all), { trigger: '?', query: 'agent row', start: 0, end: 12 });
    assert.deepEqual(matchTrigger('/th', 3, all), { trigger: '/', query: 'th', start: 0, end: 3 });
    assert.deepEqual(matchTrigger('@mi', 3, all), { trigger: '@', query: 'mi', start: 0, end: 3 });
    assert.deepEqual(matchTrigger('ping @mira now', 10, all), { trigger: '@', query: 'mira', start: 5, end: 10 });
    for (const quiet of [
      '',
      'hello world',
      'how are you?',
      'foo ?bar',
      ' ?leading-space',
      '?line1\nline2',
      '#',
      '#foo',
      '# heading',
      'see #spec',
      ':foo',
      ':split',
      '>',
      '>  open',
      '> quote',
      'user@example.com',
      'https://example.com/th',
      'http://x:8080',
      '/line1\nline2',
      'hi /sum',
    ]) {
      assert.equal(matchTrigger(quiet, quiet.length, all, false), null, `expected quiet for ${JSON.stringify(quiet)}`);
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
        for (const m of src.matchAll(/(?:makeIcon\([^,]+,\s*|makeBadge\((?:[^,]+,){4}\s*|icon:\s*)'([a-z0-9-]+)'/g)) {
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

    assert.equal(isImeComposing({ isComposing: true, keyCode: 13, key: 'Enter' } as KeyboardEvent), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 229, key: 'Enter' } as KeyboardEvent), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 13, key: 'Process' } as KeyboardEvent), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 13, key: 'Enter' } as KeyboardEvent, true), true);
    assert.equal(isImeComposing({ isComposing: false, keyCode: 13, key: 'Enter' } as KeyboardEvent, false), false);

    const ts = normalizeMessageTime(Date.UTC(2026, 5, 1, 16, 24, 0));
    assert.equal(ts.iso, '2026-06-01T16:24:00.000Z');
    assert.ok(ts.label.length > 0);
    assert.deepEqual(normalizeMessageTime(''), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime('just now'), { iso: '', label: 'just now' });
    // Out-of-range finite numeric timestamps (|raw| > 8.64e15) never throw RangeError.
    assert.deepEqual(normalizeMessageTime(1e16), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(-1e16), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(Number.MAX_VALUE), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(Number.NaN), { iso: '', label: '' });
    assert.deepEqual(normalizeMessageTime(Number.POSITIVE_INFINITY), { iso: '', label: '' });
  });

  it('supports ? general-search trigger, 3 filter pills, multi-token scoring, match spans, category grouping & versioned cache', () => {
    const allowed = new Set(['?', '/', '@'] as const);
    assert.deepEqual(matchOmniboxTrigger('?split dual', 11, allowed), { trigger: '?', query: 'split dual', start: 0, end: 11 });
    // Even if an untyped caller passes legacy triggers in the allowed set, they stay inert.
    const legacyAllowed = new Set(['?', '/', '@', '#', ':', '>', '']) as unknown as ReadonlySet<'?' | '/' | '@'>;
    for (const s of [':split', '#spec', '>open', 'plain search', 'http://x:8080']) {
      assert.equal(matchOmniboxTrigger(s, s.length, legacyAllowed), null, `legacy trigger must stay inert: ${s}`);
    }
    assert.deepEqual(OMNIBOX_FILTER_PILLS.map((p) => p.trig), ['?', '/', '@']);
    assert.deepEqual(OMNIBOX_FILTER_PILLS.map((p) => p.label), ['? Search', '/ Commands', '@ Mentions']);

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
    const wbOmni = readFileSync(join(ROOT_DIR, 'plugins/workbench/ui/omnibox.ts'), 'utf8');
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
});
