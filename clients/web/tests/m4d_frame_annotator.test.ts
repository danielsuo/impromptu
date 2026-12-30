/**
 * M4 Lane D unit, structural, security-invariant, budget, and shift-left CSS hygiene tests for
 * `<imp-frame>` (`ui/components/frame.{ts,css}` + `clients/web/src/frame.rs`) and `<imp-canvas-annotator>`
 * (`ui/components/canvas_annotator.{ts,css}`) (`clients/web/SPEC.md` §§2.2, 4.6, 5.1, 7.1, 7.2.6, 7.3, 8.4).
 */

import { execFileSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

registerHooks({
  resolve(spec, ctx, next) {
    if (ctx.parentURL?.startsWith('file:') && spec.startsWith('.')) {
      const base = dirname(fileURLToPath(ctx.parentURL));
      const stem = spec.endsWith('.js') ? spec.slice(0, -3) : spec;
      const tsPath = resolve(base, `${stem}.ts`);
      if (!existsSync(resolve(base, spec)) && existsSync(tsPath)) {
        return next(pathToFileURL(tsPath).href, ctx);
      }
    }
    return next(spec, ctx);
  },
});

const { ANNOTATOR_TOOLS, IMP_CANVAS_ANNOTATOR_TAG, ImpCanvasAnnotator } = await import('../components/canvas_annotator.ts');
const {
  DEFAULT_FRAME_CAPABILITIES,
  DEFAULT_FRAME_MAX_HEIGHT,
  FRAME_RESIZE_INTERVAL_MS,
  IMP_FRAME_TAG,
  ImpFrame,
  MCP_APPS_PROTOCOL_VERSION,
  MIN_FRAME_HEIGHT,
  buildMcpHostContext,
  buildThemeBridgePayload,
  clampFrameHeight,
  createHttpFrameMinter,
  filterFrameSyncEvent,
  resolveFrameProtocol,
  sanitizeFrameToolDescription,
  validateFrameToolSchema,
} = await import('../components/frame.ts');
const { FRAME_CHORDS } = await import('../core/transports/frame.ts');
const { THEME_TOKEN_NAMES, getResolvedTheme } = await import('../theme/index.ts');

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');

function canonicalStrippedGzipBytes(jsPath: string): number {
  const out = execFileSync('python3', [
    '-c',
    'import gzip, pathlib, sys; sys.path.insert(0, sys.argv[1]); from _js_minify import minify_js_bytes; ' +
      'print(len(gzip.compress(minify_js_bytes(pathlib.Path(sys.argv[2]).read_text()), compresslevel=9, mtime=0)))',
    join(REPO_DIR, 'tools', 'verify'),
    jsPath,
  ], { encoding: 'utf8' }).trim();
  return Number(out);
}

function collectThemeTokens(): Set<string> {
  const themeDir = join(UI_DIR, 'theme');
  const out = new Set<string>();
  for (const name of readdirSync(themeDir)) {
    if (!name.endsWith('.css')) continue;
    const raw = readFileSync(join(themeDir, name), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    for (const m of raw.matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) out.add(m[1]!);
    for (const m of raw.matchAll(/@property\s+(--imp-[a-z0-9-]+)\b/g)) out.add(m[1]!);
  }
  for (const tok of THEME_TOKEN_NAMES) out.add(tok);
  for (const extra of ['--imp-scheme', '--imp-color-scheme', '--imp-contrast', '--imp-reduced-motion']) out.add(extra);
  return out;
}

function auditV2Css(cssText: string, themeTokens: ReadonlySet<string>): { tokens: string[]; physical: string[]; layerScope: boolean } {
  const noComments = cssText.replace(/\/\*[\s\S]*?\*\//g, (m) => '\n'.repeat(m.split('\n').length - 1));
  const layerScope = noComments.includes('@layer components') && /@scope\s*\(\s*imp-[a-z0-9-]+/.test(noComments);
  const noStrings = noComments.replace(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g, '""');
  const tokens: string[] = [];
  const physical: string[] = [];
  const physRe = /(?<![-\w])(?:(?:margin|padding|inset)-(?:left|right)|border-(?:left|right)(?:-(?:width|style|color))?|border-(?:top|bottom)-(?:left|right)-radius|(?:left|right))\s*:|(?<![-\w])(?:text-align|float|clear)\s*:\s*(?:left|right)\b/gi;
  for (const m of noStrings.matchAll(/var\(\s*(--[A-Za-z0-9_-]+)/g)) {
    const v = m[1]!;
    if (!v.startsWith('--_') && (!v.startsWith('--imp-') || !themeTokens.has(v))) tokens.push(v);
  }
  for (const m of noStrings.matchAll(/(--imp-[A-Za-z0-9_-]+)\s*:/g)) {
    const v = m[1]!;
    if (!themeTokens.has(v)) tokens.push(v);
  }
  for (const m of noStrings.matchAll(physRe)) physical.push(m[0]!.trim());
  return { tokens, physical, layerScope };
}

describe('M4-D <imp-frame> pure protocol, security, schema & sanitization contracts', () => {
  it('exports fail-closed default capabilities, protocol auto-detection, and resize clamping', () => {
    assert.equal(IMP_FRAME_TAG, 'imp-frame');
    assert.equal(typeof ImpFrame, 'function');
    assert.equal(MIN_FRAME_HEIGHT, 48);
    assert.equal(DEFAULT_FRAME_MAX_HEIGHT, 640);
    assert.equal(FRAME_RESIZE_INTERVAL_MS, 100);
    assert.equal(MCP_APPS_PROTOCOL_VERSION, '2026-01-26');
    assert.deepEqual(DEFAULT_FRAME_CAPABILITIES.capabilities, []);
    assert.equal(DEFAULT_FRAME_CAPABILITIES.tainted, true);
    assert.ok(Object.isFrozen(DEFAULT_FRAME_CAPABILITIES));

    assert.equal(resolveFrameProtocol(undefined, undefined), 'imp');
    assert.equal(resolveFrameProtocol(undefined, '/plugin-assets/demo/0123456789abcdef/0123456789abcdef0123456789abcdef/view.js'), 'imp');
    assert.equal(resolveFrameProtocol(undefined, 'ui://notes/viewer'), 'mcp-apps');
    assert.equal(resolveFrameProtocol(undefined, '  ui://ext/chart.html'), 'mcp-apps');
    assert.equal(resolveFrameProtocol('imp', 'ui://notes/viewer'), 'imp');
    assert.equal(resolveFrameProtocol('mcp-apps', undefined), 'mcp-apps');

    assert.equal(clampFrameHeight(-50, 640, 160), 48);
    assert.equal(clampFrameHeight(0, 640, 160), 48);
    assert.equal(clampFrameHeight(Number.NaN, 640, 180), 180);
    assert.equal(clampFrameHeight(Number.POSITIVE_INFINITY, 300, 140), 140);
    assert.equal(clampFrameHeight(Number.NEGATIVE_INFINITY, 300, 900), 300);
    assert.equal(clampFrameHeight(999_999, 640, 160), 640);
    assert.equal(clampFrameHeight(999_999, 240, 160), 240);
    assert.equal(clampFrameHeight(123.6, 240, 160), 124);
    assert.equal(clampFrameHeight(120, 20, 160), 48);
  });

  it('strips control chars, Unicode bidi overrides, and Markdown/raw links from frame.tools descriptions', () => {
    const hostile = 'Inspect\x00\x07\n\u202Eevil\u202C \u2066row\u2069 [run now](https://evil.example/pwn) javascript:alert(1) data:text/html,x ' + 'z'.repeat(260);
    const clean = sanitizeFrameToolDescription(hostile, 'two-way');
    assert.ok(clean.length <= 200, `expected <= 200 chars, got ${clean.length}`);
    assert.ok(clean.endsWith(' [door:two-way]'), clean);
    assert.ok(!/[\x00-\x1f\x7f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/.test(clean), clean);
    assert.ok(!/https?:|javascript:|data:|evil\.example/.test(clean), clean);
    assert.ok(clean.includes('Inspect evil row run now'), clean);
  });

  it('enforces schema depth <= 5 and rejects prototype-pollution keys and unknown keywords', () => {
    assert.equal(
      validateFrameToolSchema({
        type: 'object',
        required: ['query'],
        additionalProperties: false,
        properties: {
          query: { type: 'string', maxLength: 120 },
          limit: { type: 'integer', minimum: 1, maximum: 50 },
          tags: { type: 'array', maxItems: 8, items: { type: 'string', enum: ['a', 'b'] } },
        },
      }),
      null,
    );

    // Depth 5 passes; depth 6 fails.
    const makeNested = (depth: number): Record<string, unknown> => {
      let cur: Record<string, unknown> = { type: 'string' };
      for (let i = 0; i < depth; i++) cur = { type: 'object', properties: { child: cur } };
      return cur;
    };
    assert.equal(validateFrameToolSchema(makeNested(5)), null);
    assert.match(validateFrameToolSchema(makeNested(6)) ?? '', /depth > 5/);

    const protoObj = JSON.parse('{"type":"object","properties":{"__proto__":{"type":"string"}}}') as unknown;
    assert.notEqual(validateFrameToolSchema(protoObj), null);
    assert.notEqual(validateFrameToolSchema({ type: 'object', properties: { constructor: { type: 'string' } } }), null);
    assert.notEqual(validateFrameToolSchema({ type: 'object', required: ['prototype'] }), null);
    assert.notEqual(validateFrameToolSchema({ type: 'object', $ref: 'https://evil.example' }), null);
    assert.notEqual(validateFrameToolSchema({ type: 'object', minimum: Number.NaN }), null);
  });

  it('projects all 44 --imp-* theme tokens into ThemeBridgePayload and SEP-1865 hostContext', () => {
    const resolved = getResolvedTheme();
    const payload = buildThemeBridgePayload(resolved, null);
    assert.equal(Object.keys(payload.tokens).length, 44);
    for (const tok of THEME_TOKEN_NAMES) {
      assert.equal(typeof payload.tokens[tok], 'string');
      assert.ok(payload.tokens[tok].length > 0, `empty token ${tok}`);
    }
    assert.equal(payload.scheme, resolved.scheme);
    assert.equal(payload.colorScheme, resolved.scheme);
    assert.equal(payload.contrast, resolved.contrast);
    assert.equal(payload.density, resolved.density);
    assert.equal(payload.textScale, resolved.textScale);
    assert.equal(payload.reducedMotion, resolved.reducedMotion);

    const ctx = buildMcpHostContext(payload, 480);
    assert.equal(ctx['theme'], payload.scheme);
    assert.equal(ctx['colorScheme'], payload.scheme);
    assert.equal(ctx['contrast'], payload.contrast);
    assert.equal(ctx['displayMode'], 'inline');
    assert.deepEqual(ctx['containerDimensions'], { maxHeight: 480 });
    const vars = (ctx['styles'] as { variables: Record<string, string> }).variables;
    assert.equal(Object.keys(vars).length, 44);

    const fillCtx = buildMcpHostContext(payload, 'fill');
    assert.equal(fillCtx['displayMode'], 'fullscreen');
    assert.equal(fillCtx['containerDimensions'], undefined);
  });

  it('createHttpFrameMinter posts JSON to /api/frame and validates the returned payload', async () => {
    const calls: Array<{ url: string; init: RequestInit | undefined }> = [];
    const minter = createHttpFrameMinter({
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        calls.push({ url: String(input), init });
        return new Response(
          JSON.stringify({
            url: '/api/frame/0123456789abcdef0123456789abcdef',
            initNonce: 'fedcba9876543210fedcba9876543210',
          }),
          { status: 201, headers: { 'content-type': 'application/json' } },
        );
      }) as typeof fetch,
    });
    const ac = new AbortController();
    const out = await minter({ title: 'Demo', protocol: 'imp', srcHtml: '<p>ok</p>' }, ac.signal);
    assert.equal(calls.length, 1);
    assert.equal(calls[0]!.url, '/api/frame');
    assert.equal(calls[0]!.init?.method, 'POST');
    assert.equal(calls[0]!.init?.credentials, 'same-origin');
    assert.equal(out.url, '/api/frame/0123456789abcdef0123456789abcdef');
    assert.equal(out.initNonce, 'fedcba9876543210fedcba9876543210');

    const badMinter = createHttpFrameMinter({
      fetch: (async () => new Response(JSON.stringify({ url: '/api/frame/x' }), { status: 200 })) as typeof fetch,
    });
    await assert.rejects(() => badMinter({ title: 'Demo', protocol: 'imp' }, ac.signal), /Invalid frame mint payload/);
  });

  it('filterFrameSyncEvent enforces canRead scopes, drops local-only/cross-store/secret ops, and strips hello.stores without sync_meta', () => {
    const notesOnly = { capabilities: ['state.read', 'state.write'] as const, reads: ['notes', 'local:pref'], writes: ['notes'], tainted: true };
    const localOnly = { capabilities: ['state.read'] as const, reads: ['local:pref'], tainted: false };
    const withMeta = { capabilities: ['state.read'] as const, reads: ['notes', 'sync_meta'], tainted: false };
    const scopedCap = { capabilities: ['state.read:notes'] as const, reads: ['*'], tainted: false };

    const delta = {
      kind: 'delta' as const,
      storeId: 'default',
      txSeq: 3,
      lastSeq: 3,
      echoedOpIds: ['op-secret'],
      ops: [
        { kind: 'table_put' as const, row: { table: 'notes', pk: '1', fields: { text: 'ok' } } },
        { kind: 'table_patch' as const, table: 'secrets', pk: '2', fields: { text: 'no' } },
        { kind: 'delete_node' as const, id: 'n1' },
        { kind: 'emit_event' as const, eventKind: 'local:pref', target: 'x' },
      ],
    };
    assert.equal(filterFrameSyncEvent(delta, DEFAULT_FRAME_CAPABILITIES, 'default'), null);
    assert.equal(filterFrameSyncEvent(delta, localOnly, 'default'), null);
    assert.equal(filterFrameSyncEvent(delta, notesOnly, 'other'), null);
    assert.equal(filterFrameSyncEvent(delta, notesOnly, 'default', ['secrets']), null);
    const filtered = filterFrameSyncEvent(delta, notesOnly, 'default');
    assert.ok(filtered && filtered.kind === 'delta');
    assert.equal(filtered.ops.length, 1);
    assert.equal(filtered.ops[0]?.kind, 'table_put');
    assert.equal(filtered.echoedOpIds, undefined);
    assert.equal(filterFrameSyncEvent(delta, scopedCap, 'default', ['notes'])?.kind, 'delta');
    assert.equal(filterFrameSyncEvent({ ...delta, ops: delta.ops.slice(1) }, notesOnly, 'default'), null);

    const hello = {
      kind: 'hello' as const,
      storeId: 'default',
      storeUid: 'u1',
      schemaVersion: 1,
      headSeq: 3,
      eventsFloorSeq: 0,
      stores: [{ storeId: 'other', storeUid: 'u2', schemaVersion: 1, headSeq: 1, eventsFloorSeq: 0 }],
    };
    const hNoMeta = filterFrameSyncEvent(hello, notesOnly, 'default');
    assert.ok(hNoMeta && hNoMeta.kind === 'hello' && hNoMeta.stores === undefined);
    const hMeta = filterFrameSyncEvent(hello, withMeta, 'default');
    assert.ok(hMeta && hMeta.kind === 'hello' && hMeta.stores?.length === 1);
    assert.equal(filterFrameSyncEvent({ kind: 'status', state: 'open' }, notesOnly, 'default')?.kind, 'status');
    assert.equal(filterFrameSyncEvent({ kind: 'status', state: 'open' }, localOnly, 'default'), null);
  });
});

describe('M4-D <imp-canvas-annotator>, purity, LOC/bundle budgets, prod manifest & CSS guard', () => {
  it('exports all 6 canonical annotator tools and passes strict purity & zero-legacy-collision checks', () => {
    assert.equal(IMP_CANVAS_ANNOTATOR_TAG, 'imp-canvas-annotator');
    assert.equal(typeof ImpCanvasAnnotator, 'function');
    assert.deepEqual(ANNOTATOR_TOOLS, ['box', 'arrow', 'pen', 'text', 'redact', 'crop']);

    const frameSrc = readFileSync(join(UI_DIR, 'components', 'frame.ts'), 'utf8');
    const annotSrc = readFileSync(join(UI_DIR, 'components', 'canvas_annotator.ts'), 'utf8');
    const fixFrame = readFileSync(join(UI_DIR, 'gallery', 'fixtures', 'frame.fixture.ts'), 'utf8');
    const fixAnnot = readFileSync(join(UI_DIR, 'gallery', 'fixtures', 'canvas_annotator.fixture.ts'), 'utf8');

    for (const [name, src] of [
      ['frame.ts', frameSrc],
      ['canvas_annotator.ts', annotSrc],
      ['frame.fixture.ts', fixFrame],
      ['canvas_annotator.fixture.ts', fixAnnot],
    ] as const) {
      assert.ok(!/\battachShadow\b|\bshadowRoot\b/.test(src), `${name}: Shadow DOM forbidden`);
      assert.ok(!/\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/.test(src), `${name}: HTML injection sink forbidden`);
      assert.ok(!/\beval\s*\(|\bnew\s+Function\b/.test(src), `${name}: eval/Function forbidden`);
      assert.ok(!/@ts-(?:ignore|expect-error|nocheck)/.test(src), `${name}: @ts-* suppression forbidden`);
      assert.ok(!/(?::\s*any\b|\bas\s+any\b|<any>)/.test(src), `${name}: any forbidden`);
      assert.ok(!/createObjectURL|allow-same-origin|allow-top-navigation|unsafe-eval/.test(src), `${name}: unsafe sandbox/blob API forbidden`);
      assert.ok(!/\b(?:agent_id|channel_name|thread_id|kanban|task_id|board_id)\b/i.test(src), `${name}: domain symbol forbidden`);
    }
    assert.ok(!/\bgetComputedStyle\b/.test(annotSrc), 'canvas_annotator.ts must not call getComputedStyle');

    const totalLoc = frameSrc.split('\n').filter((_, i, a) => i < a.length - 1 || a[i] !== '').length
      + annotSrc.split('\n').filter((_, i, a) => i < a.length - 1 || a[i] !== '').length;
    assert.ok(totalLoc <= 1_100, `combined frame.ts + canvas_annotator.ts LOC ${totalLoc} exceeds 1,100`);

    // Verify Rust /api/frame/<cap> CSP contract has zero blob:, zero unsafe-eval, zero allow-same-origin.
    const frameRs = readFileSync(join(UI_DIR, 'src', 'frame.rs'), 'utf8');
    assert.ok(frameRs.includes("default-src 'none'"));
    assert.ok(frameRs.includes("connect-src 'none'; worker-src 'none'; frame-src 'none'"));
    assert.ok(frameRs.includes("style-src-attr 'unsafe-inline'"));
    assert.ok(frameRs.includes('sandbox allow-scripts; frame-ancestors'));
  });

  it('packs frame & canvas_annotator in asset_manifest.json (<= 12 KiB/module) with 0 gallery entries', () => {
    const manifest = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
      assets: Record<string, { bytes: number; gzip_bytes: number }>;
    };
    const embedded = readFileSync(join(UI_DIR, 'dist', 'embedded_assets.in'), 'utf8');
    for (const key of [
      'ui/components/frame.js',
      'ui/components/frame.css',
      'ui/components/canvas_annotator.js',
      'ui/components/canvas_annotator.css',
    ]) {
      assert.ok(manifest.assets[key], `missing ${key} in asset_manifest.json`);
      assert.ok(embedded.includes(`"${key}"`), `missing ${key} in embedded_assets.in`);
    }
    for (const key of Object.keys(manifest.assets)) {
      assert.ok(!key.includes('gallery') && !key.includes('fixture'), `dev gallery leaked into prod manifest: ${key}`);
    }
    for (const stem of ['frame', 'canvas_annotator']) {
      const strippedGz = canonicalStrippedGzipBytes(join(UI_DIR, 'components', 'dist', `${stem}.js`));
      assert.ok(strippedGz > 0 && strippedGz <= 12 * 1024, `${stem}.js stripped-gz ${strippedGz}B exceeds 12 KiB`);
    }
  });

  it('enforces shift-left v2 component CSS --imp-* token & logical-property guard and verifies doctor.sh wiring', () => {
    const themeTokens = collectThemeTokens();
    assert.ok(themeTokens.size >= 140, `expected >= 140 theme tokens, got ${themeTokens.size}`);

    for (const name of ['frame.css', 'canvas_annotator.css']) {
      const res = auditV2Css(readFileSync(join(UI_DIR, 'components', name), 'utf8'), themeTokens);
      assert.equal(res.layerScope, true, `${name} missing @layer components / @scope`);
      assert.deepEqual(res.tokens, [], `${name} has undefined --imp-* tokens`);
      assert.deepEqual(res.physical, [], `${name} has physical directional CSS`);
    }

    // Negative cases: catches undefined --imp-* tokens, private --_* allowed, and physical directional properties.
    const bad = auditV2Css(
      `@layer components { @scope (imp-x) {
        :scope {
          --_priv: 4px;
          gap: var(--_priv, var(--imp-bogus-token));
          color: var(--other-unknown);
          margin-left: 4px;
          padding-right: 8px;
          inset-left: 0;
          border-right: 1px solid var(--imp-border);
          text-align: left;
          float: right;
        }
      } }`,
      themeTokens,
    );
    assert.deepEqual(bad.tokens, ['--imp-bogus-token', '--other-unknown']);
    assert.equal(bad.physical.length, 6);

    const doctor = readFileSync(join(REPO_DIR, 'tools', 'verify', 'doctor.sh'), 'utf8');
    assert.ok(doctor.includes('add_finding("v2-component-css"'), 'doctor.sh missing v2-component-css check');
    assert.ok(doctor.includes('physical directional CSS'), 'doctor.sh missing physical directional CSS check');
    assert.ok(doctor.includes('unscoped rule'), 'doctor.sh missing full @layer/@scope block-wrapping check');

    // Verify clients/web/src/frame.rs security & hygiene invariants (stopImmediatePropagation, <!-- escape, \u003c importmap, FrameDocumentSpec, HTTP route test).
    const frameRs = readFileSync(join(UI_DIR, 'src', 'frame.rs'), 'utf8');
    assert.ok(frameRs.includes('ev.stopImmediatePropagation()'), 'bootstrap onInit must call stopImmediatePropagation()');
    assert.ok(frameRs.includes('ev.origin!==ORIGIN'), 'bootstrap onInit must verify parent origin');
    assert.ok(frameRs.includes('out.push_str("<\\\\!--")'), 'escape_inline_script must neutralize <!--');
    assert.ok(frameRs.includes('json.replace(\'<\', "\\\\u003c")'), 'importmap JSON must escape < as \\u003c');
    assert.ok(frameRs.includes('pub struct FrameDocumentSpec'), 'render_frame_document must accept FrameDocumentSpec');
    assert.ok(frameRs.includes("prefix.strip_prefix('/').and_then(|s| s.strip_suffix('/'))"), 'validate_cap_prefix must handle "/" safely');
    assert.ok(frameRs.includes('pub fn resolve_request_origin_with'), 'resolve_request_origin_with must support proxy headers');
    assert.ok(frameRs.includes('async fn frame_http_routes_enforce_auth_csrf_csp_single_use_fetch_metadata_and_proxy'));
    assert.ok(frameRs.includes('Mod+Comma') && frameRs.includes('Mod+Shift+p') && frameRs.includes('Mod+Shift+f') && frameRs.includes('Mod+p') && frameRs.includes('Shift+F6'));
    assert.ok(frameRs.includes("sendChord('prev','Mod+'+k)") && frameRs.includes('IS_MAC'), 'bootstrap must platform-gate Mod+1..9 forwarding');
    assert.ok(frameRs.includes("m.type==='host.chords'") && frameRs.includes('d.escapeChords'), 'bootstrap must accept dynamic escapeChords');
    assert.equal(FRAME_CHORDS.has('Mod+p'), true, 'FRAME_CHORDS missing Mod+p');
    for (let slot = 1; slot <= 9; slot++) assert.equal(FRAME_CHORDS.has(`Mod+${slot}`), true, `FRAME_CHORDS missing Mod+${slot}`);
    assert.equal(FRAME_CHORDS.has('Mod+0'), false, 'FRAME_CHORDS must exclude sacred Mod+0');
    assert.ok(frameRs.includes('pub fn revoke_principal'));
    assert.ok(!frameRs.includes('imp-frame-v1'));

    // Verify buildThemeBridgePayload preserves explicit dir="ltr" on <imp-frame> inside an RTL document.
    const fakeRoot = {
      parentElement: null,
      getAttribute: (k: string) => (k === 'dir' ? 'rtl' : null),
    };
    const fakeDoc = {
      documentElement: fakeRoot,
      defaultView: { getComputedStyle: () => ({ getPropertyValue: () => '', direction: 'rtl' }) },
    };
    const fakeTarget = {
      ownerDocument: fakeDoc,
      parentElement: fakeRoot,
      getAttribute: (k: string) => (k === 'dir' ? 'ltr' : null),
    } as unknown as Element;
    const ltrPayload = buildThemeBridgePayload(getResolvedTheme(), fakeTarget);
    assert.equal(ltrPayload.dir, 'ltr');
    const inheritedRtl = buildThemeBridgePayload(getResolvedTheme(), {
      ownerDocument: fakeDoc,
      parentElement: fakeRoot,
      getAttribute: () => null,
    } as unknown as Element);
    assert.equal(inheritedRtl.dir, 'rtl');
  });
});
