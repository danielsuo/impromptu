/**
 * Unit + structural purity suite for all 11 Phase 2 M4-C Light-DOM content, atom & safety
 * components (`markdown`, `code_block`, `badge`, `chip`, `icon`, `avatar`, `kbd`, `callout`,
 * `state_card`, `error_boundary`, `confirm_gate`), their paired `.css` sheets, and 11 dev-only
 * `ui/gallery/fixtures/*.fixture.ts` files.
 */

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');

// Extensionless TS specifier hook + minimal HTMLElement stub for direct Node import of .ts modules.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if ((specifier.startsWith('./') || specifier.startsWith('../')) && context.parentURL) {
      const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${specifier.replace(/\.(?:js|ts)$/, '')}.ts`);
      if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
    }
    return nextResolve(specifier, context);
  },
});
if (typeof (globalThis as Record<string, unknown>)['HTMLElement'] === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const { avatarPaletteIndex, computeInitials } = await import('../components/avatar.ts');
const { COPY_FEEDBACK_MS, VIRTUALIZE_THRESHOLD, normalizeLanguage, parseHighlightLines, tokenizeLine } =
  await import('../components/code_block.ts');
const { CONFIRM_GUARD_MS } = await import('../components/confirm_gate.ts');
const { formatBoundaryError } = await import('../components/error_boundary.ts');
const { ICON_GLYPHS, RTL_FLIP_ICONS, hasIcon, listIcons } = await import('../components/icon.ts');
const { formatKbdSequence } = await import('../components/kbd.ts');
const { parseMarkdownBlocks, sanitizeMarkdownUrl } = await import('../components/markdown.ts');

const M4C = [
  'markdown', 'code_block', 'badge', 'chip', 'icon', 'avatar',
  'kbd', 'callout', 'state_card', 'error_boundary', 'confirm_gate',
] as const;
const TAG_OF: Readonly<Record<(typeof M4C)[number], string>> = {
  markdown: 'imp-markdown', code_block: 'imp-code-block', badge: 'imp-badge', chip: 'imp-chip',
  icon: 'imp-icon', avatar: 'imp-avatar', kbd: 'imp-kbd', callout: 'imp-callout',
  state_card: 'imp-state-card', error_boundary: 'imp-error-boundary', confirm_gate: 'imp-confirm-gate',
};

const stripComments = (s: string): string => s.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/.*$/gm, '$1');

describe('M4-C structural, LOC, bundle-size, CSS & manifest invariants', () => {
  it('enforces <= 1,650 combined .ts LOC, zero Shadow DOM/innerHTML/eval/any/@ts-*, and zero domain symbols', () => {
    let totalLoc = 0;
    const domainRe = /\b(session|sessions|agent|agents|channel|channels|kanban|swarm|tmux|pane_id|board_id)\b/i;
    for (const name of M4C) {
      const ts = readFileSync(resolve(UI_DIR, `components/${name}.ts`), 'utf8');
      const code = stripComments(ts);
      totalLoc += ts.split('\n').length - (ts.endsWith('\n') ? 1 : 0);
      assert.equal(/attachShadow|shadowRoot/.test(code), false, `${name}.ts must not use Shadow DOM`);
      assert.equal(/\b(innerHTML|outerHTML|insertAdjacentHTML|eval)\b|new\s+Function/.test(code), false, `${name}.ts must not use unsafe HTML/eval`);
      assert.equal(/@ts-(ignore|expect-error|nocheck)/.test(ts), false, `${name}.ts must not use @ts-*`);
      assert.equal(/(?::\s*any\b|\bas\s+any\b|<any>)/.test(code), false, `${name}.ts must not use any`);
      assert.equal(domainRe.test(code), false, `${name}.ts must be free of domain symbols`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\s*\(/.test(code), false, `${name}.ts must not embed raw colors`);
      assert.equal(code.includes(`customElements.define('${TAG_OF[name]}'`), true, `${name}.ts must define <${TAG_OF[name]}>`);

      const fx = readFileSync(resolve(UI_DIR, `gallery/fixtures/${name}.fixture.ts`), 'utf8');
      const fxCode = stripComments(fx);
      assert.equal(fx.includes(`tag: '${TAG_OF[name]}'`), true, `${name}.fixture.ts must declare tag`);
      assert.equal(domainRe.test(fxCode), false, `${name}.fixture.ts must be free of domain symbols`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\s*\(/.test(fxCode), false, `${name}.fixture.ts must not embed raw colors`);
    }
    assert.ok(totalLoc <= 1650, `expected combined .ts LOC <= 1,650, got ${totalLoc}`);
  });

  it('enforces @layer components + @scope, 100% --imp-* tokens, logical CSS, and markdown donut scope', () => {
    const physicalRe = /(?:^|[\s{;])(?:margin|padding|border|inset)-(?:top|right|bottom|left)\s*:|(?:^|[\s{;])(?:top|right|bottom|left|width|height|min-width|min-height|max-width|max-height)\s*:|text-align\s*:\s*(?:left|right)\b|border-(?:top|bottom)-(?:left|right)-radius\s*:/m;
    for (const name of M4C) {
      const raw = readFileSync(resolve(UI_DIR, `components/${name}.css`), 'utf8');
      const css = stripComments(raw);
      assert.match(css, /@layer\s+components\s*\{/, `${name}.css must use @layer components`);
      assert.equal(css.includes(`@scope (${TAG_OF[name]})`), true, `${name}.css must use @scope (${TAG_OF[name]})`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch|hwb|lab|lch)\s*\(/.test(css), false, `${name}.css has raw color`);
      assert.equal(/transition\s*:\s*all\b|transition-property\s*:\s*all\b/.test(css), false, `${name}.css uses transition: all`);
      assert.equal(physicalRe.test(css), false, `${name}.css has physical CSS property`);
      assert.equal(css.includes('@media (forced-colors: active)'), true, `${name}.css must handle forced-colors`);
    }
    const mdCss = readFileSync(resolve(UI_DIR, 'components/markdown.css'), 'utf8');
    assert.match(mdCss, /@scope\s*\(imp-markdown\)\s+to\s+\(\[data-embed\]\)/);
  });

  it('keeps icon.js < 6 KiB gz, all 11 modules <= 12 KiB gz, and excludes all gallery fixtures from asset_manifest.json', () => {
    const manifest = JSON.parse(readFileSync(resolve(UI_DIR, 'dist/asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    const keys = Object.keys(manifest.assets);
    assert.equal(keys.filter((k) => k.includes('gallery') || k.includes('fixture')).length, 0);
    for (const name of M4C) {
      const js = readFileSync(resolve(UI_DIR, `components/dist/${name}.js`));
      const gz = gzipSync(js, { level: 9 }).byteLength;
      assert.ok(gz <= 12 * 1024, `${name}.js gz=${gz}B exceeds 12 KiB`);
      if (name === 'icon') assert.ok(gz < 6 * 1024, `icon.js gz=${gz}B must be < 6 KiB`);
      assert.ok(Object.prototype.hasOwnProperty.call(manifest.assets, `ui/components/${name}.js`), `manifest missing ${name}.js`);
      assert.ok(Object.prototype.hasOwnProperty.call(manifest.assets, `ui/components/${name}.css`), `manifest missing ${name}.css`);
    }
  });
});

describe('M4-C pure behavioral contracts (markdown, code-block, icon, avatar, kbd, error-boundary)', () => {
  it('sanitizeMarkdownUrl blocks unsafe schemes/entities/protocol-relative URLs and preserves safe links', () => {
    const blocked = [
      '', '   ', 'javascript:alert(1)', 'JAVASCRIPT:alert(1)', '  javascript:void(0)',
      '&#106;avascript:alert(1)', '&#x6a;avascript:alert(1)', '&#106avascript:alert(1)', '&#x6Aavascript:alert(1)',
      '&#0000000000106;avascript:alert(1)', '&#x00000000006a;avascript:alert(1)',
      'java&#x09;script:alert(1)', 'java&#10;script:alert(1)', 'java\tscript:alert(1)', 'javascript&colon;alert(1)',
      'data:text/html,<script>alert(1)</script>', 'data:image/svg+xml,<svg onload=1>', 'data:image/png;base64,AAAA',
      'vbscript:msgbox(1)', 'VBSCRIPT:1', 'blob:https://example.com/1', 'file:///etc/passwd',
      '//evil.example/x', '/\\evil.example/x', 'https://example.com/\u0000x',
    ];
    for (const u of blocked) {
      assert.equal(sanitizeMarkdownUrl(u, false), null, `link should block: ${JSON.stringify(u)}`);
      assert.equal(sanitizeMarkdownUrl(u, true), null, `image should block: ${JSON.stringify(u)}`);
    }
    assert.equal(sanitizeMarkdownUrl('https://example.com/docs?a=1&amp;b=2'), 'https://example.com/docs?a=1&b=2');
    assert.equal(sanitizeMarkdownUrl('http://localhost:8080/health'), 'http://localhost:8080/health');
    assert.equal(sanitizeMarkdownUrl('mailto:team@example.com'), 'mailto:team@example.com');
    assert.equal(sanitizeMarkdownUrl('mailto:team@example.com', true), null);
    assert.equal(sanitizeMarkdownUrl('#overview'), '#overview');
    assert.equal(sanitizeMarkdownUrl('#overview', true), null);
    assert.equal(sanitizeMarkdownUrl('/assets/diagram.png', true), '/assets/diagram.png');
    assert.equal(sanitizeMarkdownUrl('./guide.md'), './guide.md');
    for (const ent of ['&constructor;', '&__proto__;', '&toString;', '&valueOf;', '&hasOwnProperty;']) {
      assert.equal(sanitizeMarkdownUrl(ent), ent, `entity ${ent} must not leak Object.prototype`);
    }
  });

  it('parseMarkdownBlocks handles GFM tables, task lists, nested unbalanced fences, embeds & streaming suppression', () => {
    assert.equal(parseMarkdownBlocks('Intro\n\n`', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n``', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n```ts', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n`', false).length, 2);

    const streamingFence = parseMarkdownBlocks('Intro\n\n```ts\nconst n = 1;', true);
    assert.equal(streamingFence.length, 2);
    assert.deepEqual(streamingFence[1], { kind: 'code', sig: 'C:ts\x001\x00const n = 1;', lang: 'ts', code: 'const n = 1;', open: true });

    // Unclosed embed fence is suppressed while streaming and emitted once closed or streaming ends.
    assert.equal(parseMarkdownBlocks('Intro\n\n```embed\nhttps://example.com/part', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n```embed\nhttps://example.com/full\n```', true).length, 2);
    assert.equal(parseMarkdownBlocks('Intro\n\n```embed\nhttps://example.com/full', false).length, 2);

    // Escaped trailing \| in GFM table cell is preserved as literal |, while \\| keeps literal \ and closes cell.
    const escTbl = parseMarkdownBlocks('| Col |\n| --- |\n| a \\|\n| b \\\\|', false);
    assert.equal(escTbl[0]?.kind, 'table');
    if (escTbl[0]?.kind === 'table') assert.deepEqual(escTbl[0].rows, [['a |'], ['b \\']]);

    const hugeFence = '`'.repeat(70_000);
    const hugeBlocks = parseMarkdownBlocks(`${hugeFence}txt\nok\n${hugeFence}`, false);
    assert.equal(hugeBlocks.length, 1);
    assert.equal(hugeBlocks[0]?.kind === 'code' && hugeBlocks[0].code, 'ok');

    const nested = parseMarkdownBlocks('````md\n```js\nalert(1)\n```\n````\n\n~~~py\nx = 1', false);
    assert.equal(nested.length, 2);
    assert.equal(nested[0]?.kind === 'code' && nested[0].code, '```js\nalert(1)\n```');
    assert.equal(nested[1]?.kind === 'code' && nested[1].code, 'x = 1');

    const gfm = parseMarkdownBlocks([
      '# Heading',
      '',
      '| Name | Count | Ratio |',
      '| :--- | :---: | ---: |',
      '| a\\|b | 12 | 99.5% |',
      '',
      '- [x] Done',
      '- [ ] Pending',
      '- Plain',
      '',
      '> Quoted',
      '',
      '```embed https://example.com/frame Preview frame',
      '```',
    ].join('\n'));
    assert.deepEqual(gfm.map((b) => b.kind), ['h', 'table', 'list', 'quote', 'embed']);
    const tbl = gfm[1] as Extract<(typeof gfm)[number], { kind: 'table' }>;
    assert.deepEqual(tbl.align, ['start', 'center', 'end']);
    assert.deepEqual(tbl.rows, [['a|b', '12', '99.5%']]);
    const list = gfm[2] as Extract<(typeof gfm)[number], { kind: 'list' }>;
    assert.deepEqual(list.items.map((x) => x.task), [true, false, null]);
  });

  it('code_block parses highlight ranges and tokenizes all 10 languages losslessly', () => {
    assert.equal(VIRTUALIZE_THRESHOLD, 500);
    assert.equal(COPY_FEEDBACK_MS, 1500);
    assert.equal(CONFIRM_GUARD_MS, 350);
    assert.deepEqual([...parseHighlightLines('2, 5-7, 7, 0, 9-4, bad, 12')].sort((a, b) => a - b), [2, 5, 6, 7, 12]);
    assert.deepEqual([...parseHighlightLines([1, 3, -2, 1.5])], [1, 3]);
    assert.equal(normalizeLanguage('TypeScript'), 'ts');
    assert.equal(normalizeLanguage('rs'), 'rust');
    assert.equal(normalizeLanguage('py'), 'python');
    assert.equal(normalizeLanguage('sh'), 'bash');
    assert.equal(normalizeLanguage('unknown-lang'), '');
    for (const protoKey of ['constructor', '__proto__', 'toString', 'valueOf', 'hasOwnProperty']) {
      assert.equal(normalizeLanguage(protoKey), '', `prototype key ${protoKey} must not match`);
      assert.deepEqual(tokenizeLine('const x = 1;', protoKey), [{ kind: 'plain', text: 'const x = 1;' }]);
    }
    for (const htmlSample of [
      '<!DOCTYPE html>', '<!doctype html PUBLIC "-//W3C//DTD HTML 4.01//EN">',
      '<![CDATA[x & <y>]]>', '<![CDATA[unterminated', '<?xml version="1.0"?>', '<!> </> <1> <div a="1">ok</div>',
    ]) {
      assert.equal(tokenizeLine(htmlSample, 'html').map((t) => t.text).join(''), htmlSample);
    }
    assert.equal(tokenizeLine('<!DOCTYPE html>', 'html')[0]?.kind, 'kw');
    assert.equal(tokenizeLine('<![CDATA[x]]>', 'xml')[0]?.kind, 'meta');

    const samples: readonly [string, string, readonly string[]][] = [
      ['ts', 'export interface Box { readonly size: number; } // ok', ['kw', 'type', 'cmt']],
      ['js', 'const total = compute(42, "ok");', ['kw', 'fn', 'num', 'str']],
      ['rust', '#[derive(Clone)] pub fn run(x: Vec<u8>) { println!("hi"); }', ['meta', 'kw', 'fn', 'type', 'str']],
      ['python', '@cache\ndef load(path: Path) -> bool: return True # note', ['meta', 'kw', 'fn', 'type', 'cmt']],
      ['json', '{"count": 12, "ok": true, "label": "hi"}', ['attr', 'num', 'kw', 'str']],
      ['toml', '[package]\nname = "demo" # v1', ['type', 'attr', 'str', 'cmt']],
      ['bash', 'export MODE="fast"; if [ -n $HOME ]; then echo 1; fi # ok', ['kw', 'str', 'meta', 'num', 'cmt']],
      ['html', '<!-- hdr --><div data-id="a">Hello</div>', ['cmt', 'kw', 'attr', 'str']],
      ['css', '@layer components { .x { --gap: 8px; display: flex; } }', ['kw', 'attr', 'num']],
      ['diff', '@@ -1,2 +1,2 @@\n-old\n+new\n ctx', ['meta', 'del', 'add', 'plain']],
    ];
    for (const [lang, snippet, expected] of samples) {
      const seen = new Set<string>();
      for (const line of snippet.split('\n')) {
        const toks = tokenizeLine(line, lang);
        assert.equal(toks.map((t) => t.text).join(''), line, `${lang} must reconstruct line byte-for-byte`);
        for (const t of toks) seen.add(t.kind);
      }
      for (const kind of expected) assert.ok(seen.has(kind), `${lang} missing token kind ${kind} (got ${[...seen].join(',')})`);
    }
    const huge = 'x'.repeat(2500);
    assert.deepEqual(tokenizeLine(huge, 'ts'), [{ kind: 'plain', text: huge }]);
  });

  it('icon, avatar, kbd, and error_boundary helpers handle edge cases deterministically', () => {
    const required = [
      'arrow-left', 'arrow-right', 'arrow-up', 'arrow-down', 'message-circle', 'message-square-warning',
      'settings', 'alert-triangle', 'gauge', 'bot', 'cat', 'search', 'plus', 'x', 'check', 'copy',
      'chevron-left', 'chevron-right', 'chevron-up', 'chevron-down', 'more-horizontal', 'external-link',
      'info', 'alert-circle', 'refresh-cw', 'eye', 'eye-off', 'sun', 'moon', 'terminal', 'file', 'folder',
      'trash', 'edit', 'send', 'slash',
    ] as const;
    for (const name of required) {
      assert.equal(hasIcon(name), true, `missing required icon: ${name}`);
      assert.ok(ICON_GLYPHS[name].length >= 1 && ICON_GLYPHS[name].every((d) => /^[Mm]/.test(d)), `invalid path in ${name}`);
    }
    assert.ok(listIcons().length >= required.length);
    for (const dir of ['arrow-left', 'arrow-right', 'chevron-left', 'chevron-right']) assert.ok(RTL_FLIP_ICONS.has(dir));
    for (const sym of ['settings', 'message-circle', 'message-square-warning', 'cat', 'bot', 'gauge', 'alert-triangle']) {
      assert.equal(RTL_FLIP_ICONS.has(sym), false, `${sym} must stay upright in RTL`);
    }

    const avatarCases: readonly [string, string][] = [
      ['Ada Lovelace', 'AL'], ['Grace Brewster Hopper', 'GH'], ['Ada', 'AD'], ['x', 'X'],
      ['田中', '田'], ['田中 太郎', '田太'], ['김민수', '김'], ['👩‍💻', '👩‍💻'], ['👩‍💻 🚀', '👩‍💻'],
      ['Élodie Ångström', 'ÉÅ'], ['', '–'], ['   ', '–'],
    ];
    for (const [input, want] of avatarCases) {
      const got = computeInitials(input);
      assert.equal(got, want, `computeInitials(${JSON.stringify(input)})`);
      assert.equal(got.includes('undefined'), false);
      assert.equal(/[\uD800-\uDFFF]/.test(got.replace(/[\uD800-\uDBFF][\uDC00-\uDFFF]/g, '')), false, 'no lone surrogate');
    }
    assert.equal(avatarPaletteIndex('Ada Lovelace'), avatarPaletteIndex('  ada lovelace '));
    for (const s of ['', 'Ada', 'Grace', '田中', 'Zoe', 'Linus']) {
      const p = avatarPaletteIndex(s);
      assert.ok(Number.isInteger(p) && p >= 0 && p < 6);
    }

    assert.deepEqual(formatKbdSequence('Mod+Shift+P', 'mac'), ['⌘⇧P']);
    assert.deepEqual(formatKbdSequence('Mod+Shift+P', 'other'), ['Ctrl+Shift+P']);
    assert.deepEqual(formatKbdSequence('g i', 'other'), ['g', 'i']);
    assert.deepEqual(formatKbdSequence('   ', 'mac'), []);

    const fe = formatBoundaryError(new TypeError('Bad value'));
    assert.equal(fe.message, 'Bad value');
    assert.match(fe.detail, /TypeError: Bad value/);
    assert.equal(formatBoundaryError(null).message, 'Unexpected error');
    assert.equal(formatBoundaryError('boom').message, 'boom');
  });
});
