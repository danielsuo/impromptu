// Unit & structural tests for packages/views/ui (OSS-pure, zero cross-plugin imports,
// <= 12 KiB gz per JS module, <= 4 KiB gz views.css, PerTierLayoutDeltas, OD-6(B), offline gates).
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const VIEWS_UI = resolve(HERE, '..');
const VIEWS_DIR = resolve(VIEWS_UI, '..');
const REPO_ROOT = resolve(VIEWS_DIR, '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [viewsIdx, model, api, iconMod, reactiveMod, wbMod] = await Promise.all([
  import('../index.ts'),
  import('../views_model.ts'),
  import('../views_api.ts'),
  import('@imp/components/icon'),
  import('@imp/core/reactive'),
  import('../../../../packages/workbench/ui/index.ts'),
]);

import type {
  UiDocument,
  ViewClassBody,
  ViewClassRecord,
  ViewInstanceBody,
  ViewInstanceRecord,
  ViewPlacement,
  ViewsHttpClient,
  ViewsOfflineCacheLike,
} from '../views_types.ts';
import type { UiState } from '@imp/core/mount';

function mkClass(over: Partial<ViewClassBody> = {}, nodeVersion = 1): ViewClassRecord {
  const slug = over.slug ?? 'task-pulse';
  return {
    node_version: nodeVersion,
    owner: 'human:owner',
    updated_at: 1_700_000_000_000,
    class: {
      id: over.id ?? `vc_${slug}`,
      slug,
      title: over.title ?? 'Task Pulse',
      description: over.description ?? 'Operational task overview',
      icon: 'eye',
      origin: 'user',
      paradigm: 'imp.view@1',
      class_version: 1,
      lkg_version: 1,
      spec: model.starterSpecForParadigm('imp.view@1', slug, over.title ?? 'Task Pulse'),
      spec_sha256: 'a'.repeat(64),
      params_schema: {},
      capabilities: { capabilities: ['ui.read', 'state.read'] },
      granted_manifest: { capabilities: ['ui.read', 'state.read'] },
      data_ownership: { shared_reads: [{ kind: 'nodes', tags: ['task'] }] },
      supported_surfaces: ['grid', 'pane', 'split', 'inline', 'page', 'glance'],
      default_size_slot: 'md',
      ring: 'ring3a',
      trust: 'sandboxed',
      tainted: false,
      lifecycle: 'active',
      ...over,
    },
  };
}

function mkInstance(
  id: string,
  placementOver: Partial<ViewPlacement> = {},
  over: Partial<ViewInstanceBody> = {},
  nodeVersion = 1,
): ViewInstanceRecord {
  return {
    node_version: nodeVersion,
    owner: 'human:owner',
    updated_at: 1_700_000_000_000,
    instance: {
      id,
      class_id: 'vc_task-pulse',
      block_id: `blk_${id}`,
      upgrade_policy: 'follow_latest',
      surface: 'grid',
      placement: {
        workbench_id: 'default',
        order: 0,
        size_slot: 'md',
        pinned: false,
        ...placementOver,
      },
      param_values: {},
      filter_state: {},
      lifecycle: 'active',
      ...over,
    },
  };
}

describe('packages/views/ui — manifest, budgets, purity, domain model, and offline API', () => {
  it('1. registers views.{catalog,host,dashboard} lazily with declarative nav="none" (nav_order=45) split page', () => {
    assert.ok(iconMod.ICON_GLYPHS['eye'], 'eye icon glyph must exist');
    assert.equal(viewsIdx.VIEWS_PLUGIN_NAME, 'views');
    const registered: string[] = [];
    viewsIdx.registerWidgets({
      register(m: { kind: string; mode: string; icon?: string }) {
        assert.equal(m.mode, 'module');
        assert.equal(m.icon, 'eye');
        registered.push(m.kind);
      },
    } as never);
    assert.deepEqual(registered, ['views.catalog', 'views.host', 'views.dashboard', 'views.page']);

    const slotCalls: Array<[number, unknown]> = [];
    const fakeTarget = { id: 'pane-x' } as unknown as Element;
    let captured: {
      plugin: string;
      chrome?: readonly unknown[];
      commands?: readonly { id: string; door: string; run: (args: Record<string, unknown>, ctx: { target: Element | null }) => unknown }[];
      pageHooks?: readonly { id: string; renderAuxView?: unknown }[];
    } | null = null;
    viewsIdx.registerWorkbenchPlugin({
      nav: {
        switchSlot(slot, target) {
          slotCalls.push([slot, target]);
          return { switched: true, view: `v${slot}` };
        },
      },
      registerPlugin(c) { captured = c as typeof captured; return () => {}; },
    });
    assert.equal(captured?.plugin, 'views');
    assert.deepEqual(captured?.chrome, []);
    assert.deepEqual(
      captured?.commands?.map((c) => c.id),
      [1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map((i) => `views.switch_slot_${i}`),
    );
    assert.deepEqual(captured?.commands?.[0]?.run({}, { target: fakeTarget }), { switched: true, view: 'v1' });
    assert.deepEqual(captured?.commands?.[9]?.run({}, { target: null }), { switched: true, view: 'v10' });
    assert.deepEqual(slotCalls, [[1, fakeTarget], [10, null]]);
    assert.equal(captured?.pageHooks?.length, 1);
    assert.equal(captured?.pageHooks?.[0]?.id, 'views');
    assert.equal(typeof captured?.pageHooks?.[0]?.renderAuxView, 'function');

    const page = wbMod.normalizeWorkbenchPageInput({
      id: 'views',
      plugin: 'views',
      title: 'Views',
      icon: 'eye',
      ariaLabel: 'Views',
      nav: 'none',
      navOrder: 45,
      defaultPriority: 910,
      mode: 'module',
      layout: 'split',
      widget: 'views.catalog',
      detailWidget: 'views.host',
      detailParam: 'view_id',
      params: ['view_id', 'tab', 'section', 'origin', 'status', 'workbench', 'q'],
      filterParams: ['tab', 'origin', 'status', 'q'],
      unwindParams: ['section', 'view_id'],
      slash: 'views',
      slashArgParam: 'view_id',
    })!;
    const peers = [
      wbMod.normalizeWorkbenchPageInput({ id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', nav: 'primary', navOrder: 20, defaultPriority: 10, mode: 'module', layout: 'pane', widget: 'swarm.feed' })!,
      wbMod.normalizeWorkbenchPageInput({ id: 'tasks', plugin: 'tasks', title: 'Tasks', icon: 'check-square', nav: 'primary', navOrder: 30, defaultPriority: 20, mode: 'module', layout: 'pane', widget: 'tasks.board' })!,
      wbMod.normalizeWorkbenchPageInput({ id: 'flywheel', plugin: 'flywheel', title: 'Flywheel', icon: 'pinwheel', nav: 'primary', navOrder: 35, defaultPriority: 30, mode: 'module', layout: 'pane', widget: 'flywheel.dashboard' })!,
      wbMod.normalizeWorkbenchPageInput({ id: 'agents', plugin: 'swarm', title: 'Agents', icon: 'cat', nav: 'primary', navOrder: 40, defaultPriority: 40, mode: 'module', layout: 'pane', widget: 'swarm.agents' })!,
      wbMod.normalizeWorkbenchPageInput({ id: 'quota', plugin: 'models', title: 'Quota', icon: 'gauge', nav: 'primary', navOrder: 50, defaultPriority: 50, mode: 'module', layout: 'pane', widget: 'models.quota' })!,
      wbMod.SETTINGS_PAGE_DESCRIPTOR,
    ];
    const withoutViews = wbMod.buildWorkbenchPageRegistry(peers);
    assert.equal(wbMod.isWorkbenchViewId('views', withoutViews), false);
    assert.deepEqual(withoutViews.orderedNavPages.map((p) => p.id), ['chat', 'tasks', 'flywheel', 'agents', 'quota', 'settings']);
    const reg = wbMod.buildWorkbenchPageRegistry([...peers, page]);
    assert.equal(wbMod.isWorkbenchViewId('views', reg), true);
    assert.equal(reg.byId.get('views')?.nav, 'none');
    assert.equal(reg.byId.get('views')?.navOrder, 45);
    assert.equal(reg.byId.get('views')?.defaultPriority, 910);
    assert.equal(reg.byId.get('views')?.ariaLabel, 'Views');
    assert.equal(reg.byId.get('views')?.detailWidget, 'views.host');
    assert.deepEqual(reg.orderedNavPages.map((p) => p.id), ['chat', 'tasks', 'flywheel', 'agents', 'quota', 'settings']);
    assert.equal(wbMod.parseWorkbenchParams(new URLSearchParams(''), reg).view, 'chat');
    assert.equal(wbMod.parseWorkbenchParams(new URLSearchParams('?view=views&view_id=vc_1'), reg).view, 'views');

    const entryDist = readFileSync(resolve(VIEWS_UI, 'dist/index.js'), 'utf8');
    assert.ok(
      gzipSync(Buffer.from(entryDist), { level: 9 }).byteLength <= 991,
      'dist/index.js must stay within the 991 B gz perf_ratchet entry ceiling',
    );
    assert.doesNotMatch(entryDist, /^import\s+.*from\s+['"]\.\/views_/m, 'index.js keeps zero static plugin-local imports');
    for (const mod of ['views_catalog', 'views_api', 'views_dom', 'views_model', 'views_host', 'views_dashboard']) {
      assert.match(entryDist, new RegExp(`import\\('\\.\\/${mod}\\.js'\\)`), `index.js missing dynamic import for ${mod}`);
    }
    assert.doesNotMatch(entryDist, /views_dialogs\.js/);
    assert.match(entryDist, /Promise\.all\(\[import\('\.\/views_catalog\.js'\)/, 'index.js loads lean catalog closure in one parallel wave');

    // Catalog stays lean: dashboard, dialogs, and host load strictly on demand.
    const catDist = readFileSync(resolve(VIEWS_UI, 'dist/views_catalog.js'), 'utf8');
    assert.doesNotMatch(catDist, /^import\s+.*from\s+['"]\.\/views_(host|dashboard|dialogs)/m);
    assert.match(catDist, /import\('\.\/views_dashboard\.js'\)/);
    assert.match(catDist, /import\('\.\/views_dialogs\.js'\)/);

    // Non-catalog components stay out of eager views_dom.js (loaded by callers or DECL_LOADERS).
    const domDist = readFileSync(resolve(VIEWS_UI, 'dist/views_dom.js'), 'utf8');
    for (const comp of ['checkbox', 'confirm_gate', 'dialog', 'error_boundary', 'filter_box', 'grid', 'markdown', 'sheet', 'textarea']) {
      assert.doesNotMatch(domDist, new RegExp(`^import\\s+(?:.*from\\s+)?['"]@imp/components/${comp}(?:\\.js)?['"]`, 'm'), `views_dom.js eagerly imports ${comp}`);
      assert.match(domDist, new RegExp(`import\\('@imp/components/${comp}(?:\\.js)?'\\)`), `views_dom.js DECL_LOADERS missing ${comp}`);
    }

    // Only the thin index.js entry dynamically imports the shared catalog closure.
    const catalogDynRe = /\bimport\(\s*['"]\.\/views_(?:catalog|api|dom|model|types)\.js['"]\s*\)/;
    for (const f of readdirSync(resolve(VIEWS_UI, 'dist')).filter((n) => n.endsWith('.js') && n !== 'index.js')) {
      assert.doesNotMatch(readFileSync(resolve(VIEWS_UI, 'dist', f), 'utf8'), catalogDynRe, `dist/${f} dynamically imports a shared catalog module`);
    }
  });

  it('2. enforces <= 12 KiB gz JS, <= 4 KiB gz CSS, sorted impromptu_ui_assets pack parity, and strict hygiene', () => {
    const distFiles = readdirSync(resolve(VIEWS_UI, 'dist')).filter((f) => f.endsWith('.js')).sort();
    assert.equal(distFiles.length, 10);
    const libRs = readFileSync(resolve(VIEWS_DIR, 'src/lib.rs'), 'utf8');
    const packRs = readFileSync(resolve(REPO_ROOT, 'clients/web/embedded_assets/src/plugins/views.rs'), 'utf8');
    const buildPath = resolve(VIEWS_DIR, 'BUILD');
    const uiBuildPath = resolve(REPO_ROOT, 'clients/web/BUILD');
    assert.doesNotMatch(libRs, /EMBEDDED_UI_ASSETS|include_(?:bytes|str)!/);
    for (const f of distFiles) {
      const bytes = readFileSync(resolve(VIEWS_UI, 'dist', f));
      const gz = gzipSync(bytes, { level: 9 }).byteLength;
      assert.ok(gz <= 12 * 1024, `dist/${f} is ${gz} B gz (> 12288 B)`);
      assert.ok(
        packRs.includes(`"ui/dist/${f}"`) &&
          packRs.includes(`include_bytes!("../../../../../packages/views/ui/dist/${f}")`),
        `clients/web/embedded_assets/src/plugins/views.rs missing ui/dist/${f}`,
      );
    }
    // Standalone Cargo checkouts omit BUILD files; check parity whenever present.
    if (existsSync(buildPath) || existsSync(uiBuildPath)) {
      const buildFile = readFileSync(buildPath, 'utf8');
      const uiBuildFile = readFileSync(uiBuildPath, 'utf8');
      for (const needle of ['name = "ui_assets"', '"ui/summary.view.json"', '"ui/views.css"', '"ui/dist/*.js"']) {
        assert.ok(buildFile.includes(needle), `BUILD missing ${needle}`);
      }
      for (const needle of ['packages/views:plugin.toml"', 'packages/views:ui_assets"']) {
        assert.ok(uiBuildFile.includes(needle), `clients/web/BUILD missing ${needle}`);
      }
    }
    const cssBuf = readFileSync(resolve(VIEWS_UI, 'views.css'));
    const cssGz = gzipSync(cssBuf, { level: 9 }).byteLength;
    assert.ok(cssGz <= 4 * 1024, `views.css is ${cssGz} B gz (> 4096 B)`);
    const css = cssBuf.toString('utf8');
    assert.match(css, /@layer widgets\b/);
    assert.doesNotMatch(css, /!important|#[0-9a-fA-F]{3,8}\b|\b100vw\b/);
    assert.doesNotMatch(css, /\b(?:margin|padding|border)-(?:left|right|top|bottom)\s*:/);
    assert.doesNotMatch(css, /\btext-align\s*:\s*(?:left|right)\b/);

    const embeddedPairs = [
      ...packRs.matchAll(/\(\s*"([^"]+)",\s*include_bytes!\("([^"]+)"\),?\s*\)/g),
    ];
    const embedded = embeddedPairs.map((m) => m[1]!);
    for (const m of embeddedPairs) {
      assert.equal(m[2], `../../../../../packages/views/${m[1]}`);
    }
    const expectedEmbedded = [
      'plugin.toml',
      ...distFiles.map((f) => `ui/dist/${f}`),
      'ui/summary.view.json',
      'ui/views.css',
    ].sort();
    assert.deepEqual(embedded, expectedEmbedded);

    const tsFiles = readdirSync(VIEWS_UI).filter((f) => f.endsWith('.ts'));
    const todoRe = new RegExp(`:\\s*any\\b|\\bas\\s+any\\b|@ts-|${'TO' + 'DO'}\\b|§\\d`);
    for (const f of tsFiles) {
      const src = readFileSync(resolve(VIEWS_UI, f), 'utf8');
      assert.doesNotMatch(src, /from\s+['"][^'"]*(?:packages|plugins)\//, `${f} has cross-plugin import`);
      assert.doesNotMatch(src, /from\s+['"]\.\.\/\.\.\//, `${f} has parent-escaping import`);
      assert.doesNotMatch(src, todoRe, `${f} violates hygiene`);
      assert.doesNotMatch(src, /\b(?:localStorage|sessionStorage|indexedDB)\b|(?<![.\w])fetch\(/, `${f} uses raw storage/fetch`);
      assert.doesNotMatch(src, /createElement\(\s*['"]select['"]\s*\)|el\(\s*doc\s*,\s*['"]select['"]/, `${f} uses raw <select>`);
    }

    const toml = readFileSync(resolve(VIEWS_DIR, 'plugin.toml'), 'utf8');
    for (const needle of [
      'entry = "ui/dist/index.js"',
      'styles = ["ui/views.css"]',
      'kind = "views.catalog"',
      'kind = "views.host"',
      'kind = "views.dashboard"',
      'kind = "views.page"',
      '[[ui.pages]]',
      'id = "views"',
      'icon = "eye"',
      'aria_label = "Views"',
      'nav = "none"',
      'nav_order = 45',
      'default_priority = 910',
      'layout = "split"',
      'widget = "views.catalog"',
      'detail_widget = "views.host"',
      'detail_param = "view_id"',
      'slash = "views"',
      'offline = "snapshot"',
    ]) {
      assert.ok(toml.includes(needle), `plugin.toml missing ${needle}`);
    }
    assert.doesNotMatch(toml, /reads\s*=\s*\[\s*"\*"\s*\]/);
  });

  it('3. isolates PerTierLayoutDeltas so mobile reorder/resize never clobbers desktop wide/medium or base', () => {
    const a = mkInstance('vi_a', {
      order: 0,
      grid: { col_span: 3, row_span: 1 },
      tier_deltas: { wide: { order: 0, grid: { col_span: 4, row_span: 2 } }, mobile: { split_ratio: 0.5 } },
    }, {}, 2);
    const b = mkInstance('vi_b', {
      order: 1,
      grid: { col_span: 1, row_span: 1 },
      tier_deltas: { wide: { order: 1, grid: { col_span: 2, row_span: 1 } } },
    }, {}, 5);

    const moves = model.buildReorderMoves([a, b], 'mobile', 'vi_b', 0);
    assert.equal(moves.length, 2);
    for (const mv of moves) {
      assert.equal(mv.order, undefined);
      assert.equal(mv.grid, undefined);
      assert.deepEqual(Object.keys(mv.tier_deltas ?? {}), ['mobile']);
    }
    // Preserve sibling field (split_ratio) inside the same tier delta.
    const moveA = moves.find((m) => m.instance_id === 'vi_a')!;
    assert.equal(moveA.expected_version, 2);
    assert.deepEqual(moveA.tier_deltas?.mobile, { split_ratio: 0.5, order: 1 });

    // Apply mobile patches (like server merge) and verify wide/medium stay intact.
    const a2 = mkInstance('vi_a', {
      ...a.instance.placement,
      tier_deltas: { ...a.instance.placement.tier_deltas, ...moveA.tier_deltas },
    }, {}, 3);
    const moveB = moves.find((m) => m.instance_id === 'vi_b')!;
    const b2 = mkInstance('vi_b', {
      ...b.instance.placement,
      tier_deltas: { ...b.instance.placement.tier_deltas, ...moveB.tier_deltas },
    }, {}, 6);
    assert.deepEqual(model.sortInstancesForTier([a2, b2], 'mobile').map((r) => r.instance.id), ['vi_b', 'vi_a']);
    assert.deepEqual(model.sortInstancesForTier([a2, b2], 'wide').map((r) => r.instance.id), ['vi_a', 'vi_b']);
    assert.deepEqual(model.sortInstancesForTier([a2, b2], 'medium').map((r) => r.instance.id), ['vi_a', 'vi_b']);

    const resize = model.buildResizeMove(a2, 'mobile', 1, 3)!;
    assert.deepEqual(Object.keys(resize.tier_deltas ?? {}), ['mobile']);
    assert.deepEqual(resize.tier_deltas?.mobile, { split_ratio: 0.5, order: 1, grid: { col_span: 1, row_span: 3 } });
    const a3 = mkInstance('vi_a', {
      ...a2.instance.placement,
      tier_deltas: { ...a2.instance.placement.tier_deltas, ...resize.tier_deltas },
    }, {}, 4);
    assert.deepEqual(model.resolveTierPlacement(a3.instance.placement, 'mobile').grid, { col_span: 1, row_span: 3 });
    assert.deepEqual(model.resolveTierPlacement(a3.instance.placement, 'wide').grid, { col_span: 4, row_span: 2 });
    assert.deepEqual(model.resolveTierPlacement(a3.instance.placement, 'medium').grid, { col_span: 3, row_span: 1 });
    assert.equal(model.buildResizeMove(a3, 'mobile', 1, 3), null);
  });

  it('4. enforces MAX_VIEW_SOURCES = 8 (OD-6(B)), capability/taint clamping, slug & deletability rules', () => {
    assert.equal(model.checkViewSourcesLimit('imp.view@1', {}).ok, true);
    const empty = model.checkViewSourcesLimit('imp.view@1', { sources: {} });
    assert.equal(empty.ok, false);
    if (!empty.ok) assert.match(empty.message, /E_EMPTY_VIEW_SOURCES/);
    assert.equal(model.checkViewSourcesLimit('imp.view@1', { sources: { a: {} } }).ok, true);
    const eight = Object.fromEntries(Array.from({ length: 8 }, (_, i) => [`s${i}`, {}]));
    assert.equal(model.checkViewSourcesLimit('imp.view@1', { sources: eight }).ok, true);
    const over = model.checkViewSourcesLimit('imp.view@1', { sources: { ...eight, s8: {} } });
    assert.equal(over.ok, false);
    if (!over.ok) assert.match(over.message, /E_MAX_VIEW_SOURCES/);
    assert.equal(model.checkViewSourcesLimit('imp.doc@1', { sources: { ...eight, s8: {} } }).ok, true);
    assert.equal(model.hasRpcViewSources({ sources: { a: { rpc: { endpoint: '/api/flywheel/dashboard' } } } }), true);
    assert.equal(model.hasRpcViewSources({ sources: { a: { read: { Nodes: { tags: ['task'], limit: 10 } } } } }), false);

    const tainted = model.resolveEffectiveManifest(
      { capabilities: ['ui.read', 'state.read:task', 'state.write:task', 'plugin.action:p.k.a', 'shell'], writes: ['task'] },
      { tainted: true },
    );
    assert.equal(tainted.tainted, true);
    assert.deepEqual(tainted.capabilities, ['ui.read', 'state.read:task']);
    assert.deepEqual(tainted.reads, ['task']);
    assert.equal(tainted.writes?.length ?? 0, 0);

    const ro = model.resolveEffectiveManifest(
      { capabilities: ['ui.read', 'state.read', 'state.write:task', 'agent.spawn'] },
      { tainted: false, readOnly: true },
    );
    assert.equal(ro.tainted, undefined);
    assert.deepEqual(ro.capabilities, ['ui.read', 'state.read']);
    assert.deepEqual(ro.reads, ['*']);
    assert.equal(ro.writes, undefined);

    const explicitEmpty = model.resolveEffectiveManifest(
      { capabilities: ['ui.read', 'state.read'], reads: [] },
      { tainted: false },
    );
    assert.deepEqual(explicitEmpty.reads, []);

    assert.equal(model.isValidSlug('task-pulse_2'), true);
    assert.equal(model.isValidSlug('BadSlug'), false);
    assert.equal(model.isValidSlug('constructor'), false);
    assert.equal(model.isClassDeletable(mkClass({ origin: 'builtin', ring: 'ring1a' }).class), false);
    assert.equal(model.isClassDeletable(mkClass({ origin: 'plugin', ring: 'ring2' }).class), false);
    assert.equal(model.isClassDeletable(mkClass({ lifecycle: 'trashed' }).class), false);
    assert.equal(model.isClassDeletable(mkClass({ origin: 'user', ring: 'ring3a', lifecycle: 'active' }).class), true);
  });

  it('5. parses params/JSON safely, isolates instance doc params, and classifies detached snapshots', () => {
    assert.deepEqual(model.parseParamInput('n', { type: 'number', min: 1, max: 10 }, '5'), { ok: true, value: 5 });
    assert.equal(model.parseParamInput('n', { type: 'number', min: 1, max: 10 }, '12').ok, false);
    assert.equal(model.parseParamInput('req', { type: 'string', required: true }, '').ok, false);
    assert.deepEqual(model.parseParamInput('tags', { type: 'string_list' }, 'a, b , ,c'), { ok: true, value: ['a', 'b', 'c'] });
    assert.equal(model.parseParamInput('mode', { type: 'string', enum: ['fast', 'full'] }, 'slow').ok, false);
    assert.equal(model.parseJsonObject('Filter', '{"__proto__":1}').ok, false);
    assert.deepEqual(model.parseJsonObject('Filter', '  ', true), { ok: true, value: {} });

    const rawDoc = {
      schemaVersion: 1,
      id: 'd1',
      read_only_snapshot: true,
      params: { status: { default: 'all', url: true } },
      form: { limit: { default: 10 } },
      root: { id: 'root', tag: 'imp-stack' },
    } as unknown as UiDocument;
    const bound = model.applyInstanceParamsToDoc(rawDoc, { status: 'todo', limit: 25 }, { status: 'done' });
    assert.equal('read_only_snapshot' in (bound as unknown as Record<string, unknown>), false);
    assert.deepEqual(bound.params?.['status'], { default: 'done' });
    assert.equal(bound.form?.['limit']?.default, 25);

    assert.equal(model.classifyDetachedSnapshot({
      source_class_id: 'vc_f', source_class_version: 1, captured_at_ms: 1, badge: 'Snapshot',
      frozen_document: { frozen_paradigm: 'imp.frame@1', title: 'F' },
    }).paradigm, 'imp.frame@1');
    assert.equal(model.classifyDetachedSnapshot({
      source_class_id: 'vc_m', source_class_version: 1, captured_at_ms: 1, badge: 'Snapshot',
      frozen_document: { content: '# Hi' },
    }).paradigm, 'imp.markdown@1');
    assert.equal(model.classifyDetachedSnapshot({
      source_class_id: 'vc_d', source_class_version: 1, captured_at_ms: 1, badge: 'Snapshot',
      frozen_document: { schemaVersion: 1, id: 'd', root: { id: 'r', tag: 'imp-stack' } },
    }).paradigm, 'imp.doc@1');

    const c1 = mkClass({ slug: 'alpha', title: 'Alpha', lifecycle: 'active' });
    const c2 = mkClass({ slug: 'beta', title: 'Beta', lifecycle: 'trashed' });
    assert.deepEqual(model.filterClasses([c1, c2], { q: '', origin: 'all', status: 'active' }).map((c) => c.class.slug), ['alpha']);
    assert.deepEqual(model.filterClasses([c1, c2], { q: 'bet', origin: 'all', status: 'trashed' }).map((c) => c.class.slug), ['beta']);
    const inst = mkInstance('vi_1', {}, { class_id: c1.class.id, upgrade_policy: 'pin_version', pinned_class_version: 2 });
    assert.equal(model.resolveSelection('vi_1', [c1], [inst]).kind, 'instance');
    assert.equal(model.resolveSelection('alpha', [c1], [inst]).kind, 'class');
    assert.equal(model.resolveSelection('nope', [c1], [inst]).kind, 'missing');
    assert.equal(model.effectiveInstanceVersion(inst, mkClass({ lkg_version: 5 })), 2);
  });

  it('6. fails closed offline with E_OFFLINE_ONE_WAY (0 requests), sends Idempotency-Key & store_id, and hydrates IDB cache', async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    let offline = true;
    const client: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unexpected'); },
      json: async <T>(url: string, init?: RequestInit): Promise<T> => {
        calls.push(init ? { url, init } : { url });
        if (url.includes('/api/views/classes')) return { classes: [mkClass()], truncated: false } as T;
        if (url.includes('/api/views/instances')) return { instances: [mkInstance('vi_1')], truncated: false } as T;
        return { ok: true } as T;
      },
    };
    const vapi = api.createViewsApi(client, () => 'proj-b', () => offline);
    const ac = new AbortController();

    await assert.rejects(
      () => vapi.deleteClass({ class_id: 'vc_a', plan_hash: 'h', instance_policy: 'block_if_active', data_policy: 'retain' }, ac.signal),
      (e: unknown) => (e as { code?: string }).code === 'E_OFFLINE_ONE_WAY',
    );
    await assert.rejects(
      () => vapi.saveClass({ slug: 'a', title: 'A', spec: {}, approve_widening: true }, ac.signal),
      (e: unknown) => (e as { code?: string }).code === 'E_OFFLINE_ONE_WAY',
    );
    await assert.rejects(
      () => vapi.callWidgetAction({ clientOpId: 'op1', commandId: 'wipe', method: 'svc.panel.wipe', args: {}, door: 'one-way' }),
      (e: unknown) => (e as { code?: string }).code === 'E_OFFLINE_ONE_WAY',
    );
    await assert.rejects(
      () => vapi.callWidgetAction(
        { clientOpId: 'op2', commandId: 'pause', method: 'flywheel.control.pause_dispatch', args: {}, door: 'two-way' },
        { classId: 'flywheel.flywheel', tainted: true },
      ),
      (e: unknown) => (e as { code?: string }).code === 'E_TAINT_BLOCKED',
    );
    assert.equal(calls.length, 0, 'zero network calls on offline one-way or tainted actions');
    offline = false;
    await vapi.callWidgetAction(
      { clientOpId: 'op3', commandId: 'reset_breaker', method: 'flywheel.control.reset_breaker', args: {}, door: 'one-way' },
      { classId: 'flywheel.flywheel', confirmed: true },
    );
    assert.equal(calls.length, 1);
    assert.match(calls[0]!.url, /^\/api\/views\/action\?store_id=proj-b$/);
    assert.equal((calls[0]!.init?.headers as Record<string, string>)['Idempotency-Key'], 'op3');
    assert.equal(JSON.parse(String(calls[0]!.init?.body))['confirmed'], true);
    calls.length = 0;
    offline = true;

    // Offline hub hydrates from partitioned cache without issuing network calls.
    const stored = new Map<string, { payload: unknown; stale?: boolean }>();
    const cachedClass = mkClass({ slug: 'cached-view', title: 'Cached View' });
    stored.set('snap:views_catalog:proj-b', {
      payload: {
        v: 2,
        saved_at_ms: 123,
        classes: [cachedClass],
        instances: [mkInstance('vi_cached', {}, { class_id: cachedClass.class.id })],
        rendered: { 'c:vc_cached-view:1:aaaa:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'aaaa', version: 1, tainted: false, markdown: '# Cached' } },
        details: {},
      },
    });
    const cache: ViewsOfflineCacheLike = {
      getPage: async <T>(k: string) => (stored.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
      putPage: async (inp) => { stored.set(inp.key, { payload: inp.payload, ...(inp.stale !== undefined ? { stale: inp.stale } : {}) }); return true; },
    };
    const syncSig = reactiveMod.signal({
      phase: 'offline' as const,
      storeId: 'proj-b',
      lastSeq: 4,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
    });
    const fakeState = {
      sync: syncSig,
      local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb),
    } as unknown as UiState;
    const fakeDoc = {
      visibilityState: 'visible',
      defaultView: null,
      addEventListener() {},
      removeEventListener() {},
    } as unknown as Document;

    const hub = api.acquireViewsHub(fakeDoc, fakeState, { client, offlineCache: cache, getStoreId: () => 'proj-b' }, ac.signal);
    await hub.refresh();
    assert.equal(hub.snapshot.peek().hydrated, true);
    assert.equal(hub.snapshot.peek().fromCache, true);
    assert.equal(hub.snapshot.peek().offline, true);
    assert.equal(hub.snapshot.peek().classes[0]?.class.slug, 'cached-view');
    assert.equal(hub.getCachedRender('c:vc_cached-view:1:aaaa:widget')?.markdown, '# Cached');
    assert.equal(calls.length, 0);

    // Online call includes store_id and Idempotency-Key.
    offline = false;
    await vapi.deleteClass({ class_id: 'vc_a', plan_hash: 'h', instance_policy: 'block_if_active', data_policy: 'retain' }, ac.signal, 'op-del-1');
    assert.equal(calls.length, 1);
    assert.equal(calls[0]!.url, '/api/views/classes/vc_a/delete?store_id=proj-b');
    assert.equal((calls[0]!.init?.headers as Record<string, string>)['Idempotency-Key'], 'op-del-1');

    // Aborting an in-flight fetchRender evicts it immediately so a concurrent caller never inherits AbortError.
    let renderCalls = 0;
    const renderClient: ViewsHttpClient = {
      ...client,
      json: async <T>(url: string, init?: RequestInit): Promise<T> => {
        if (url.includes('/api/views/render')) {
          renderCalls += 1;
          const sig = init?.signal;
          return await new Promise<T>((res, rej) => {
            const abort = (): void => rej(new DOMException('aborted', 'AbortError'));
            if (sig?.aborted) { abort(); return; }
            sig?.addEventListener('abort', abort, { once: true });
            setTimeout(() => {
              sig?.removeEventListener('abort', abort);
              res({ paradigm: 'imp.markdown@1', spec_sha256: 'bbbb', version: 1, tainted: false, markdown: '# Fresh' } as T);
            }, 5);
          });
        }
        return client.json<T>(url, init);
      },
    };
    const liveState = {
      sync: reactiveMod.signal({ phase: 'live' as const, storeId: 'proj-r', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
      local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb),
    } as unknown as UiState;
    const rDoc = { ...fakeDoc } as unknown as Document;
    const rHub = api.acquireViewsHub(rDoc, liveState, { client: renderClient, offlineCache: null, getStoreId: () => 'proj-r' }, ac.signal);
    const ac1 = new AbortController();
    const ac2 = new AbortController();
    const ac3 = new AbortController();
    const p1 = rHub.fetchRender({ class_id: 'vc_r', version: 1, mode: 'widget' }, 'k-r', ac1.signal);
    const p2 = rHub.fetchRender({ class_id: 'vc_r', version: 1, mode: 'widget' }, 'k-r', ac2.signal);
    ac1.abort();
    const p3 = rHub.fetchRender({ class_id: 'vc_r', version: 1, mode: 'widget' }, 'k-r', ac3.signal);
    await assert.rejects(p1, (e: unknown) => model.isAbortError(e));
    assert.equal((await p2).markdown, '# Fresh');
    assert.equal((await p3).markdown, '# Fresh');
    assert.equal(renderCalls, 1);
    ac.abort();
  });

  it('6b. builds agentic view-class requests, guards submit chords/IME, posts /api/reply fail-closed offline, and wipes drafts on auth/scope change', async () => {
    for (const term of ['layout', 'data model', 'behaviors', 'inputs']) {
      assert.match(model.VIEW_PROMPT_PLACEHOLDER.toLowerCase(), new RegExp(term), `placeholder mentions ${term}`);
    }
    assert.equal(model.buildViewClassRequest({ prompt: '' }), null);
    assert.equal(model.buildViewClassRequest({ prompt: '   \n\t  ' }), null);
    assert.equal(model.buildViewClassRequest({ prompt: '\x00\x07  ' }), null);

    assert.equal(model.deriveViewSlug('Release Tracker 2026!'), 'release-tracker-2026');
    assert.equal(model.deriveViewSlug('123-Ops Board'), 'ops-board');
    assert.equal(model.deriveViewSlug('__proto__'), 'proto');
    assert.equal(model.deriveViewSlug('constructor'), '');
    assert.equal(model.deriveViewSlug('999'), '');

    assert.equal(model.normalizeReplyChannel(undefined), '');
    assert.equal(model.normalizeReplyChannel('main'), '');
    assert.equal(model.normalizeReplyChannel(' #MAIN '), '');
    assert.equal(model.normalizeReplyChannel('channel:Design'), 'design');
    assert.equal(model.normalizeReplyChannel('>imp::flywheel'), 'imp::flywheel');
    assert.equal(model.normalizeReplyChannel('bad/channel!'), '');
    assert.equal(model.normalizeReplyChannel('a'.repeat(65)), '');

    const plain = model.buildViewClassRequest({
      prompt: '  [task] Show <img src=x onerror=alert(1)> blocked items\nwith\tfilters\x00  ',
    });
    assert.ok(plain);
    assert.equal(model.DEFAULT_WORKBENCH_ID, 'default');
    assert.equal(plain.workbenchId, 'default');
    assert.equal(plain.titleHint, undefined);
    assert.equal(plain.slugHint, undefined);
    assert.ok(!plain.body.startsWith('[task] ') && !plain.body.startsWith('[goal] '));
    assert.match(plain.body, /`views`/);
    assert.match(plain.body, /`ui_construct`/);
    assert.match(plain.body, /`view_class_save`/);
    assert.match(plain.body, /Workbench: default/);
    assert.match(plain.body, /derive a concise title and slug/i);
    assert.ok(plain.body.includes('[task] Show <img src=x onerror=alert(1)> blocked items\nwith\tfilters'));
    assert.ok(!plain.body.includes('\x00'));

    const hinted = model.buildViewClassRequest({
      prompt: 'Grid of open deploys',
      name: '  Deploy\nBoard ',
      workbenchId: '  ops  ',
    });
    assert.ok(hinted);
    assert.equal(hinted.titleHint, 'Deploy Board');
    assert.equal(hinted.slugHint, 'deploy-board');
    assert.equal(hinted.workbenchId, 'ops');
    assert.match(hinted.body, /Title: Deploy Board/);
    assert.match(hinted.body, /Slug: deploy-board/);
    assert.match(hinted.body, /Workbench: ops/);

    const explicitSlug = model.buildViewClassRequest({
      prompt: 'Queue table',
      name: 'Queue',
      slug: 'ops_queue',
      workbenchId: 'team-a',
    });
    assert.equal(explicitSlug?.slugHint, 'ops_queue');

    // Aux snapshot pluralizes workbench/workbenches cleanly (never workspace/s).
    const auxOne = model.buildViewsAuxSnapshot({
      classes: [mkClass()],
      instances: [mkInstance('vi_a', { workbench_id: 'default' })],
      loading: false, hydrated: true, offline: false, error: null,
    });
    assert.equal(auxOne.meta, '1 workbench');
    const auxTwo = model.buildViewsAuxSnapshot({
      classes: [mkClass()],
      instances: [
        mkInstance('vi_a', { workbench_id: 'default' }),
        mkInstance('vi_b', { workbench_id: 'ops' }),
      ],
      loading: false, hydrated: true, offline: false, error: null,
    });
    assert.equal(auxTwo.meta, '2 workbenches');

    const key = (over: Partial<KeyboardEvent> = {}) => ({
      key: 'Enter', metaKey: false, ctrlKey: false, altKey: false, shiftKey: false,
      defaultPrevented: false, isComposing: false, keyCode: 13, ...over,
    });
    assert.equal(model.isViewPromptSubmitKey(key({ metaKey: true })), true);
    assert.equal(model.isViewPromptSubmitKey(key({ ctrlKey: true })), true);
    assert.equal(model.isViewPromptSubmitKey(key()), false);
    assert.equal(model.isViewPromptSubmitKey(key({ shiftKey: true })), false);
    assert.equal(model.isViewPromptSubmitKey(key({ ctrlKey: true, shiftKey: true })), false);
    assert.equal(model.isViewPromptSubmitKey(key({ metaKey: true, altKey: true })), false);
    assert.equal(model.isViewPromptSubmitKey(key({ ctrlKey: true, isComposing: true })), false);
    assert.equal(model.isViewPromptSubmitKey(key({ ctrlKey: true, keyCode: 229 })), false);
    assert.equal(model.isViewPromptSubmitKey(key({ ctrlKey: true }), true), false);
    assert.equal(model.isViewPromptSubmitKey(key({ ctrlKey: true, defaultPrevented: true })), false);
    assert.equal(model.isViewPromptSubmitKey(key({ key: 'Process', ctrlKey: true })), false);

    // requestClass: offline fail-closed, store_id query (never body.store), idempotency, channel, pending/error.
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    let offline = true;
    let nextReply: unknown = { ok: true, message: { id: 'msg-1', version: 1 } };
    const client: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unexpected'); },
      json: async <T>(url: string, init?: RequestInit): Promise<T> => {
        calls.push(init ? { url, init } : { url });
        if (url.includes('/api/views/classes')) return { classes: [], truncated: false } as T;
        if (url.includes('/api/views/instances')) return { instances: [], truncated: false } as T;
        return nextReply as T;
      },
    };
    const ac = new AbortController();
    const vapi = api.createViewsApi(client, () => 'proj-b', () => offline);
    await assert.rejects(
      () => vapi.requestClass({ body: plain.body, channel: 'design' }, ac.signal, 'op-req-0'),
      (e: unknown) => (e as { code?: string }).code === 'E_OFFLINE',
    );
    assert.equal(calls.length, 0, 'zero network calls when requesting view class offline');

    offline = false;
    const okRes = await vapi.requestClass({ body: plain.body, channel: ' #Design ' }, ac.signal, 'op-req-1');
    assert.equal(okRes.message?.id, 'msg-1');
    assert.equal(calls[0]!.url, '/api/reply?store_id=proj-b');
    assert.equal(calls[0]!.init?.method, 'POST');
    assert.equal((calls[0]!.init?.headers as Record<string, string>)['Idempotency-Key'], 'op-req-1');
    const sent1 = JSON.parse(String(calls[0]!.init?.body)) as Record<string, unknown>;
    assert.deepEqual(sent1, { body: plain.body, client_op_id: 'op-req-1', channel: 'design' });
    assert.equal('store' in sent1, false);

    const defApi = api.createViewsApi(client, () => 'default', () => false);
    await defApi.requestClass({ body: 'hi', channel: 'main' }, ac.signal, 'op-req-2');
    assert.equal(calls[1]!.url, '/api/reply');
    assert.deepEqual(JSON.parse(String(calls[1]!.init?.body)), { body: 'hi', client_op_id: 'op-req-2' });

    await defApi.requestClass({ body: 'from views', source_view: 'views' } as never, ac.signal, 'op-req-2b');
    assert.deepEqual(JSON.parse(String(calls[2]!.init?.body)), { body: 'from views', client_op_id: 'op-req-2b', source_view: 'views' });
    await defApi.requestClass({ body: 'from custom', source_view: 'v_ops-1' } as never, ac.signal, 'op-req-2c');
    assert.deepEqual(JSON.parse(String(calls[3]!.init?.body)), { body: 'from custom', client_op_id: 'op-req-2c', source_view: 'v_ops-1' });
    const beforeBad = calls.length;
    for (const bad of ['', ' ', 'Views', 'class:foo', 'view:class:foo', 'a/b', 'views?token=1', 'ops-', 'constructor']) {
      await assert.rejects(() => defApi.requestClass({ body: 'bad', source_view: bad } as never, ac.signal, 'op-req-bad'));
    }
    assert.equal(calls.length, beforeBad, 'invalid source_view rejected before POST /api/reply');

    nextReply = { ok: true, status: 'pending', deduped: true };
    await assert.rejects(
      () => defApi.requestClass({ body: 'hi' }, ac.signal, 'op-req-3'),
      (e: unknown) => (e as { code?: string }).code === 'E_REPLY_PENDING',
    );
    nextReply = { ok: false, error: 'rejected' };
    await assert.rejects(
      () => defApi.requestClass({ body: 'hi' }, ac.signal, 'op-req-4'),
      /rejected/,
    );

    // Hub create draft is scoped and wiped on auth pause and store switch.
    const syncSig = reactiveMod.signal({
      phase: 'live' as 'live' | 'paused_auth',
      storeId: 'store-a',
      lastSeq: 1,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
      authRequired: false,
    });
    const fakeState = {
      sync: syncSig,
      local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb),
    } as unknown as UiState;
    const fakeDoc = {
      visibilityState: 'visible',
      defaultView: null,
      addEventListener() {},
      removeEventListener() {},
    } as unknown as Document;
    const hub = api.acquireViewsHub(fakeDoc, fakeState, { client, offlineCache: null }, ac.signal);
    await hub.refresh();
    assert.equal(hub.getCreateDraft(), '');
    hub.setCreateDraft('Build a release dashboard');
    assert.equal(hub.getCreateDraft(), 'Build a release dashboard');
    syncSig.value = { ...syncSig.peek(), storeId: 'store-b' };
    assert.equal(hub.getCreateDraft(), '', 'draft wiped on store switch');
    hub.setCreateDraft('Secret store-b draft');
    syncSig.value = { ...syncSig.peek(), phase: 'paused_auth', authRequired: true };
    assert.equal(hub.getCreateDraft(), '', 'draft wiped on auth_required even before hydration');
    ac.abort();
  });

  it('6c. uses view (not class) terminology in user-facing UI copy and manifest while preserving internal contracts', async () => {
    const [dialogs, dash, hostMod, insp, dom] = await Promise.all([
      import('../views_dialogs.ts'),
      import('../views_dashboard.ts'),
      import('../views_host.ts'),
      import('../views_inspector.ts'),
      import('../views_dom.ts'),
    ]);

    interface FakeNode {
      tagName: string;
      className: string;
      textContent: string;
      title?: string;
      description?: string;
      confirmLabel?: string;
      cancelLabel?: string;
      value?: string;
      checked?: boolean;
      hidden?: boolean;
      open?: boolean;
      inert?: boolean;
      options?: unknown;
      parentNode: FakeNode | null;
      ownerDocument: unknown;
      readonly dataset: Record<string, string>;
      readonly attrs: Map<string, string>;
      readonly childNodes: FakeNode[];
      readonly children: FakeNode[];
      readonly childElementCount: number;
      readonly firstChild: FakeNode | null;
      readonly nextSibling: FakeNode | null;
      readonly isConnected: boolean;
      readonly clientWidth: number;
      setAttribute(k: string, v: string): void;
      getAttribute(k: string): string | null;
      hasAttribute(k: string): boolean;
      removeAttribute(k: string): void;
      toggleAttribute(k: string, force?: boolean): boolean;
      appendChild(c: FakeNode): FakeNode;
      append(...cs: FakeNode[]): void;
      insertBefore(c: FakeNode, ref: FakeNode | null): FakeNode;
      removeChild(c: FakeNode): FakeNode;
      remove(): void;
      focus(): void;
      contains(other: FakeNode | null): boolean;
      querySelector(sel: string): FakeNode | null;
      querySelectorAll(sel: string): FakeNode[];
      addEventListener(): void;
      removeEventListener(): void;
    }

    const fakeDocObj: Record<string, unknown> = {
      visibilityState: 'visible',
      activeElement: null,
      defaultView: null,
      addEventListener() {},
      removeEventListener() {},
      querySelector: () => null,
      querySelectorAll: () => [],
    };
    const mkNode = (tag: string): FakeNode => {
      const attrs = new Map<string, string>();
      const kids: FakeNode[] = [];
      const node: FakeNode = {
        tagName: tag.toUpperCase(),
        className: '',
        textContent: '',
        value: '',
        parentNode: null,
        ownerDocument: fakeDocObj,
        dataset: {},
        attrs,
        childNodes: kids,
        children: kids,
        get childElementCount() { return kids.length; },
        get firstChild() { return kids[0] ?? null; },
        get nextSibling() {
          const p = node.parentNode;
          if (!p) return null;
          const idx = p.childNodes.indexOf(node);
          return idx >= 0 ? (p.childNodes[idx + 1] ?? null) : null;
        },
        isConnected: false,
        clientWidth: 1280,
        setAttribute(k, v) {
          const s = String(v);
          attrs.set(k, s);
          if (k.startsWith('data-')) {
            const dk = k.slice(5).replace(/-([a-z])/g, (_m, ch: string) => ch.toUpperCase());
            node.dataset[dk] = s;
          }
        },
        getAttribute(k) { return attrs.get(k) ?? null; },
        hasAttribute(k) { return attrs.has(k); },
        removeAttribute(k) {
          attrs.delete(k);
          if (k.startsWith('data-')) {
            const dk = k.slice(5).replace(/-([a-z])/g, (_m, ch: string) => ch.toUpperCase());
            delete node.dataset[dk];
          }
        },
        toggleAttribute(k, force) {
          const on = force ?? !attrs.has(k);
          if (on) attrs.set(k, ''); else attrs.delete(k);
          return on;
        },
        insertBefore(c, ref) {
          if (c.parentNode) c.parentNode.removeChild(c);
          const idx = ref ? kids.indexOf(ref) : -1;
          if (idx >= 0) kids.splice(idx, 0, c); else kids.push(c);
          c.parentNode = node;
          return c;
        },
        appendChild(c) { return node.insertBefore(c, null); },
        append(...cs) { for (const c of cs) node.appendChild(c); },
        removeChild(c) {
          const idx = kids.indexOf(c);
          if (idx >= 0) { kids.splice(idx, 1); c.parentNode = null; }
          return c;
        },
        remove() { node.parentNode?.removeChild(node); },
        focus() {},
        contains(other) {
          for (let cur = other; cur; cur = cur.parentNode) if (cur === node) return true;
          return false;
        },
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      };
      return node;
    };
    const body = mkNode('body');
    fakeDocObj['body'] = body;
    fakeDocObj['createElement'] = (tag: string) => mkNode(tag);
    fakeDocObj['createElementNS'] = (_ns: string, tag: string) => mkNode(tag);
    const fakeDoc = fakeDocObj as unknown as Document;

    const findAll = (root: FakeNode, pred: (n: FakeNode) => boolean): FakeNode[] => {
      const out: FakeNode[] = [];
      const walk = (n: FakeNode): void => {
        if (pred(n)) out.push(n);
        for (const c of n.childNodes) walk(c);
      };
      walk(root);
      return out;
    };
    const findOne = (root: FakeNode, pred: (n: FakeNode) => boolean): FakeNode | undefined => findAll(root, pred)[0];
    const allText = (n: FakeNode): string => [n.textContent, ...n.childNodes.map(allText)].join('');

    const ac = new AbortController();
    const rec = mkClass({ slug: 'task-pulse', title: 'Task Pulse' });
    const fakePlan = {
      class_id: rec.class.id,
      slug: rec.class.slug,
      class_version: 1,
      node_version: 1,
      origin: 'user',
      ring: 'ring3a',
      door: 'one_way',
      plan_hash: '0'.repeat(64),
      instance_policy: 'block_if_active',
      data_policy: 'retain',
      live_instances: [],
      owned_triggers: [],
      owned_data_summary: {
        view_records: 0, view_annotations: 0, view_saved_filters: 0, view_rollups: 0,
        view_revisions: 1, estimated_bytes: 0, markdown_paths: [],
      },
      shared_reads_untouched: [],
      registered_surfaces: [],
      confirm: {
        title: "Delete view 'Task Pulse'",
        summary: 'instance_policy=block_if_active, data_policy=retain',
        blast_radius: '0 live instance(s)',
        confirm_label: '',
        cancel_label: 'Cancel',
        tone: 'danger',
      },
    };
    const snapSig = reactiveMod.signal({
      classes: [] as ViewClassRecord[],
      instances: [],
      loading: false,
      hydrated: true,
      offline: false,
      fromCache: false,
      error: null,
      cachedAtMs: null,
      truncated: false,
    });
    const fakeHub = {
      snapshot: snapSig,
      overlayRev: reactiveMod.signal(0),
      isOffline: () => false,
      getCreateDraft: () => '',
      setCreateDraft: () => {},
      scopeEpoch: () => 1,
      getCachedRender: () => null,
      refresh: async () => {},
      api: { deletePlan: async () => fakePlan },
    } as unknown as import('../views_api.ts').ViewsHub;
    const fakeState = {
      local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb),
    } as unknown as UiState;

    // Create vs. edit dialog titles + preserved data-part / data-action contracts.
    dialogs.openClassEditorDialog({ doc: fakeDoc, hub: fakeHub, signal: ac.signal });
    const createDlg = body.childNodes.at(-1)!;
    assert.equal(createDlg.title, 'New View');
    assert.equal(createDlg.dataset['part'], 'views-editor-dialog');
    assert.ok(findOne(createDlg, (n) => n.dataset['part'] === 'class-prompt'));
    assert.ok(findOne(createDlg, (n) => n.dataset['part'] === 'class-slug'));
    assert.ok(findOne(createDlg, (n) => n.dataset['action'] === 'request-class'));
    assert.ok(findOne(createDlg, (n) => n.dataset['action'] === 'save-class'));

    dialogs.openClassEditorDialog({ doc: fakeDoc, hub: fakeHub, signal: ac.signal, existing: rec });
    assert.equal(body.childNodes.at(-1)!.title, 'Edit Task Pulse');

    // Fork dialog copy.
    dialogs.openForkClassDialog({ doc: fakeDoc, hub: fakeHub, signal: ac.signal, source: rec });
    const forkDlg = body.childNodes.at(-1)!;
    assert.equal(forkDlg.title, 'Fork Task Pulse');
    assert.equal(forkDlg.description, 'Create a v1 view from task-pulse.');
    assert.equal(allText(findOne(forkDlg, (n) => n.dataset['action'] === 'confirm-fork')!), 'Fork view');

    // Delete dialog title, compact size, dedup, offline note, and fallback confirmLabel.
    const delTrigger = fakeDoc.createElement('imp-button') as unknown as FakeNode;
    (delTrigger as unknown as { isConnected: boolean; focus: () => void }).isConnected = true;
    let triggerFocused = 0;
    (delTrigger as unknown as { focus: () => void }).focus = () => { triggerFocused++; };
    (fakeDoc as unknown as { querySelectorAll: (sel: string) => FakeNode[] }).querySelectorAll = (sel: string) => {
      if (sel === '[data-part="views-delete-dialog"]') {
        return body.childNodes.filter((n) => n.dataset['part'] === 'views-delete-dialog');
      }
      return [];
    };
    dialogs.openDeleteClassDialog({
      doc: fakeDoc, hub: fakeHub, signal: ac.signal, target: rec,
      returnFocus: delTrigger as unknown as HTMLElement,
    });
    const delDlg = body.childNodes.at(-1)!;
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(delDlg.title, 'Delete view · Task Pulse');
    assert.equal(delDlg.size, 'md', 'delete dialog should use compact md sizing');
    assert.equal(delDlg.dataset['classId'], rec.class.id, 'delete dialog tracks target classId for dedup');
    assert.equal(findOne(delDlg, (n) => n.dataset['part'] === 'delete-offline-note')!.textContent, 'View deletion is blocked while offline.');
    assert.equal(findOne(delDlg, (n) => n.dataset['part'] === 'delete-confirm-gate')!.confirmLabel, 'Delete view');

    // Re-invoking openDeleteClassDialog for the same class must not mount a second modal.
    dialogs.openDeleteClassDialog({
      doc: fakeDoc, hub: fakeHub, signal: ac.signal, target: rec,
      returnFocus: delTrigger as unknown as HTMLElement,
    });
    assert.equal(
      body.childNodes.filter((n) => n.dataset['part'] === 'views-delete-dialog').length,
      1,
      'duplicate openDeleteClassDialog for same view must keep strictly 1 modal',
    );

    // Invoking openDeleteClassDialog for a different class must replace the prior delete modal.
    const rec2 = mkClass({ id: 'vc_other', slug: 'other', title: 'Other View' });
    dialogs.openDeleteClassDialog({ doc: fakeDoc, hub: fakeHub, signal: ac.signal, target: rec2 });
    const delDialogs = body.childNodes.filter((n) => n.dataset['part'] === 'views-delete-dialog');
    assert.equal(delDialogs.length, 1, 'switching delete target must keep strictly 1 modal');
    assert.equal(delDialogs[0]!.dataset['classId'], 'vc_other');
    delDialogs[0]!.remove();
    assert.equal(triggerFocused, 0, 'replacing modal must not spuriously refocus prior trigger');

    // Empty dashboard select label and empty-state card.
    const panel = dash.createDashboardPanel({
      doc: fakeDoc, hub: fakeHub, state: fakeState, signal: ac.signal, scopeId: 't-dash', onSelect: () => {},
    });
    const dashEl = panel.el as unknown as FakeNode;
    assert.equal(findOne(dashEl, (n) => n.dataset['part'] === 'dash-add-select')!.getAttribute('aria-label'), 'View');
    const dashAddBtn = findOne(dashEl, (n) => n.dataset['action'] === 'dash-add-instance')!;
    assert.equal(allText(dashAddBtn), 'Add to dashboard');
    assert.equal(dashAddBtn.hasAttribute('icon-only'), false);
    assert.equal(dashAddBtn.hasAttribute('disabled'), true);
    assert.equal(dashAddBtn.getAttribute('title'), 'No views support dashboard tiles');
    const dashCard = findOne(dashEl, (n) => n.tagName === 'IMP-STATE-CARD')!;
    assert.equal(dashCard.title, 'No placed views');
    assert.equal(dashCard.description, 'Add a view to build a dashboard.');
    panel.dispose();

    // Host missing-view fault and stripped detached-frame snapshot copy.
    const surf = hostMod.createViewSurface({ doc: fakeDoc, hub: fakeHub, state: fakeState, scopeId: 't-host' });
    const surfEl = surf.el as unknown as FakeNode;
    surf.update({ offline: false });
    await Promise.resolve();
    const missCard = findOne(surfEl, (n) => n.tagName === 'IMP-STATE-CARD')!;
    assert.equal(missCard.title, 'View missing');
    assert.equal(missCard.description, 'View not found.');
    surf.update({
      offline: false,
      instance: mkInstance('vi_snap', {}, {
        detached_snapshot: {
          captured_at_ms: 1,
          source_class_id: 'vc_old',
          source_class_version: 1,
          badge: 'View deleted: read-only snapshot',
          frozen_document: { frozen_paradigm: 'imp.frame@1', title: 'Old Frame' },
        },
      }),
    });
    await Promise.resolve();
    const snapCard = findOne(surfEl, (n) => n.tagName === 'IMP-STATE-CARD')!;
    assert.equal(snapCard.title, 'View deleted: read-only snapshot');
    assert.equal(snapCard.description, 'Frame stripped on view deletion.');
    surf.dispose();

    // Inspector migration banner, View ID, active/trashed/builtin labels.
    const runner = dom.createViewsActionRunner(fakeDoc, ac.signal, { isOffline: () => false, onConflict: () => {} });
    const mig = insp.buildMigrationBanner({
      doc: fakeDoc, hub: fakeHub, runner, signal: ac.signal, offline: false,
      cls: mkClass({ class_version: 2, lkg_version: 2 }),
      inst: mkInstance('vi_mig', {}, {
        upgrade_policy: 'pin_version',
        pinned_class_version: 1,
        migration_notice: 'View updated to v2: parameter changes needed',
      }),
      onOpenConfigure: () => {},
      onUpdated: () => {},
    }) as unknown as FakeNode;
    assert.equal(mig.getAttribute('title'), 'View v2: parameter migration');

    const renderInsp = (cls: ViewClassRecord): FakeNode => {
      const pane = mkNode('div');
      insp.renderInspectPane({
        doc: fakeDoc, pane: pane as unknown as HTMLElement, hub: fakeHub, runner, signal: ac.signal,
        cls, detail: null, offline: true, pageSlug: '',
        navigate: () => {}, refreshPages: async () => {}, closeDetail: () => {},
        doRevert: async () => {}, onResetDetail: () => {},
      });
      return pane;
    };
    const activePane = renderInsp(rec);
    assert.equal(findOne(activePane, (n) => n.dataset['action'] === 'edit-class')!.getAttribute('aria-label'), 'Edit view');
    assert.equal(findOne(activePane, (n) => n.dataset['action'] === 'fork-class')!.getAttribute('aria-label'), 'Fork view');
    assert.equal(findOne(activePane, (n) => n.dataset['action'] === 'delete-class')!.getAttribute('aria-label'), 'Delete view');
    const dts = findAll(activePane, (n) => n.tagName === 'DT').map((n) => n.textContent);
    assert.ok(dts.includes('View ID') && !dts.includes('Class ID'), `unexpected inspect labels: ${dts.join(', ')}`);

    const trashedPane = renderInsp(mkClass({ lifecycle: 'trashed' }));
    assert.equal(allText(findOne(trashedPane, (n) => n.dataset['action'] === 'restore-class')!), 'Restore view');

    const builtinPane = renderInsp(mkClass({ origin: 'builtin', paradigm: 'imp.module@1', ring: 'ring1a', trust: 'first-party' }));
    assert.ok(allText(builtinPane).includes('Compiled builtin views cannot be deleted (E_VIEW_CLASS_BUILTIN); disable the plugin in config.'));

    // Agentic create prompt says "new view" while keeping the explicit view_class_save tool name.
    const req = model.buildViewClassRequest({ prompt: 'Open tasks grid' });
    assert.ok(req);
    assert.match(req.body, /^Create a new view using /);
    assert.match(req.body, /`view_class_save`/);
    assert.doesNotMatch(req.body, /\bclass(?:es)?\b/i);

    // Exhaustive scan: zero user-facing `class`/`classes` string literals across packages/views/ui/*.ts
    // while keeping internal action/part/route/tag/tool identifiers intact.
    const internalTokenRe = /^(?:class|classes|class-[a-z-]+|[a-z-]+-class|data-class-[a-z-]+|view\.class\.[a-z_]+|view:class:[a-z0-9_-]*|\/api\/views\/classes(?:\/[a-z-]*)*|class,[a-z,]+)$/;
    const leaks: string[] = [];
    for (const f of readdirSync(VIEWS_UI).filter((n) => n.endsWith('.ts')).sort()) {
      const lines = readFileSync(resolve(VIEWS_UI, f), 'utf8').split('\n');
      lines.forEach((line, idx) => {
        if (/^\s*(?:\/\/|\/\*|\*)/.test(line)) return;
        for (const m of line.matchAll(/'((?:\\.|[^'\\])*)'|"((?:\\.|[^"\\])*)"|`((?:\\.|[^`\\])*?)`/g)) {
          const raw = (m[1] ?? m[2] ?? m[3] ?? '').replace(/\$\{[^{}]*\}/g, '');
          if (!/\bclass(?:es)?\b/i.test(raw)) continue;
          if (raw.includes('${') && raw.includes('.class')) continue;
          if (!internalTokenRe.test(raw)) leaks.push(`${f}:${idx + 1}: ${m[0]}`);
        }
      });
    }
    assert.deepEqual(leaks, [], `user-facing class copy leaked in packages/views/ui: ${leaks.join('; ')}`);

    // Exhaustive scan: only `workspace_repo` (repo-checkout origin) may mention `workspace` in packages/views/ui/*.ts.
    const wsLeaks: string[] = [];
    for (const f of readdirSync(VIEWS_UI).filter((n) => n.endsWith('.ts')).sort()) {
      readFileSync(resolve(VIEWS_UI, f), 'utf8').split('\n').forEach((line, idx) => {
        if (/workspace/i.test(line.replaceAll('workspace_repo', ''))) wsLeaks.push(`${f}:${idx + 1}: ${line.trim()}`);
      });
    }
    assert.deepEqual(wsLeaks, [], `UI workspace reference leaked in packages/views/ui: ${wsLeaks.join('; ')}`);

    const catSrc = readFileSync(resolve(VIEWS_UI, 'views_catalog.ts'), 'utf8');
    for (const needle of ["'No views yet'", "'Create a view to get started.'", "'new-class'", "'empty-new-class'"]) {
      assert.ok(catSrc.includes(needle), `views_catalog.ts missing ${needle}`);
    }

    // plugin.toml [ui] and [groups.config_schema] user-facing descriptions avoid `class`/`classes`.
    const toml = readFileSync(resolve(VIEWS_DIR, 'plugin.toml'), 'utf8');
    const uiIdx = toml.indexOf('\n[ui]\n');
    assert.ok(uiIdx > 0, 'plugin.toml [ui] section present');
    const uiSection = toml.slice(uiIdx);
    assert.ok(uiSection.includes('description = "Browse views, compose multi-view dashboards, inspect revisions, and manage view lifecycles."'));
    assert.doesNotMatch(uiSection, /\bclass(?:es)?\b/i, 'plugin.toml [ui] section must not expose class wording');
    const cfgStart = toml.indexOf('[groups.config_schema]');
    const cfgEnd = toml.indexOf('\n[[groups]]', cfgStart);
    assert.ok(cfgStart > 0 && cfgEnd > cfgStart, 'plugin.toml [groups.config_schema] present');
    assert.doesNotMatch(toml.slice(cfgStart, cfgEnd), /\bclass(?:es)?\b/i, 'plugin.toml config_schema must not expose class wording');
    ac.abort();
  });

  it('7. filters unrelated SSE deltas, skips no-op persist/patch, and refreshes on view deltas & reconnect', async () => {
    const idbMod = await import('@imp/core/idb');
    assert.ok(idbMod);
    const known = new Set(['tasks.board', 'vi_1']);
    const isRel = (api as unknown as { isViewsRelevantDelta: (ev: unknown, k?: ReadonlySet<string>) => boolean }).isViewsRelevantDelta;
    assert.equal(typeof isRel, 'function', 'isViewsRelevantDelta exported');

    // Unrelated deltas (including agent/task tagged "views") are ignored.
    assert.equal(isRel({ kind: 'delta', txSeq: 1, lastSeq: 1, ops: [{ kind: 'put_node', node: { id: 'agent:worker-1', tags: ['actor', 'agent', 'views', 'view:ignored'], body: {} } }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 2, lastSeq: 2, ops: [{ kind: 'put_node', node: { id: 'task-352', tags: ['task', 'views', 'status:in_progress'], body: {} } }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 3, lastSeq: 3, ops: [{ kind: 'delete_node', id: 'state:store:swarm.wake.cursor' }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 4, lastSeq: 4, ops: [{ kind: 'table_put', row: { table: 'models', pk: 'm1', cols: {} } }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 4, lastSeq: 4, ops: [{ kind: 'table_put', row: { table: 'plugins', pk: 'tasks', cols: {} } }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 4, lastSeq: 4, ops: [{ kind: 'table_patch', table: 'plugins', pk: 'flywheel', fields: { enabled: false } }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 4, lastSeq: 4, ops: [{ kind: 'table_delete', table: 'plugins', pk: 'oopframe' }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 4, lastSeq: 4, ops: [{ kind: 'emit_event', eventKind: 'table.patch', target: 'plugins:oopviews', payload: { table: 'plugins', pk: 'oopviews' } }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 4, lastSeq: 4, ops: [{ kind: 'emit_event', eventKind: 'table.put', target: 'models:m1', payload: { table: 'models', pk: 'm1' } }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 5, lastSeq: 5, ops: [{ kind: 'emit_event', eventKind: 'quota.updated', target: 'q' }] }, known), false);

    // Relevant deltas always match.
    assert.equal(isRel({ kind: 'delta', txSeq: 5, lastSeq: 5, ops: [{ kind: 'put_node', node: { id: 'msg-1', tags: ['message', 'view:chat'], body: {} } }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 5, lastSeq: 5, ops: [{ kind: 'put_node', node: { id: 'msg-2', tags: ['message', 'view:v_ops'], body: {} } }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 5, lastSeq: 5, ops: [{ kind: 'set_tags', id: 'msg-1', tags: ['message', 'view:tasks'], delta: ['view:tasks'], version: 2, updated_at: 2 }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 5, lastSeq: 5, ops: [{ kind: 'delete_node', id: 'msg-1', tags: ['message', 'view:views'] }] }, known), false);
    for (const ns of ['class', 'slug', 'collection', 'surface', 'workbench', 'instance', 'target']) {
      assert.equal(isRel({ kind: 'delta', txSeq: 5, lastSeq: 5, ops: [{ kind: 'put_node', node: { id: `node-${ns}`, tags: [`view:${ns}:alpha`], body: {} } }] }, known), true);
    }
    assert.equal(isRel({ kind: 'resync', reason: 'gap_exceeded' }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 6, lastSeq: 6, ops: [{ kind: 'put_node', node: { id: 'models.pulse', tags: ['view_class'], body: {} } }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 7, lastSeq: 7, ops: [{ kind: 'delete_node', id: 'tasks.board' }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 8, lastSeq: 8, ops: [{ kind: 'delete_node', id: 'other.untracked' }] }, new Set()), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 9, lastSeq: 9, ops: [{ kind: 'patch_node', id: 'vc_alpha', patch: {}, version: 2, updated_at: 2 }] }, new Set()), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 10, lastSeq: 10, ops: [{ kind: 'set_tags', id: 'vi_1', tags: ['status:closed'], version: 2, updated_at: 2 }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 11, lastSeq: 11, ops: [{ kind: 'table_patch', table: 'plugins', pk: 'views', fields: {} }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 12, lastSeq: 12, ops: [{ kind: 'emit_event', eventKind: 'view.class.saved', target: 'vc_a' }] }, known), true);
    assert.equal(isRel({ kind: 'delta', txSeq: 13, lastSeq: 13, ops: [{ kind: 'emit_event', eventKind: 'block_catalog.updated', target: 'b' }] }, known), true);

    let gets = 0;
    let puts = 0;
    let serverClasses = [mkClass({ slug: 'alpha' }, 1)];
    const client: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unexpected'); },
      json: async <T>(url: string): Promise<T> => {
        gets += 1;
        if (url.includes('/api/views/classes')) return { classes: serverClasses, truncated: false } as T;
        return { instances: [], truncated: false } as T;
      },
    };
    const pages = new Map<string, { payload: unknown; stale?: boolean }>();
    const cache: ViewsOfflineCacheLike = {
      peekPage: <T>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
      getPage: async <T>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
      putPage: async (inp) => { puts += 1; pages.set(inp.key, { payload: inp.payload, ...(inp.stale !== undefined ? { stale: inp.stale } : {}) }); return true; },
    };
    const syncSig = reactiveMod.signal({
      phase: 'live' as 'live' | 'reconnecting' | 'offline',
      storeId: 'default',
      lastSeq: 10,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
    });
    const fakeState = { sync: syncSig, local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb) } as unknown as UiState;
    const fakeDoc = { visibilityState: 'visible', defaultView: { navigator: { onLine: true }, addEventListener() {}, removeEventListener() {} }, addEventListener() {}, removeEventListener() {} } as unknown as Document;
    let deltaCb: ((ev: unknown) => void) | null = null;
    const ac = new AbortController();
    const hub = api.acquireViewsHub(fakeDoc, fakeState, {
      client,
      offlineCache: cache,
      subscribeStoreDelta: ((fn: (ev: unknown) => void) => { deltaCb = fn; return () => { deltaCb = null; }; }) as never,
    } as never, ac.signal);
    await hub.refresh();
    assert.equal(gets, 2, 'initial classes + instances');
    assert.equal(puts, 1, 'initial persist');
    const revAfterInit = hub.snapshot.peek().rev;

    // 25 unrelated lastSeq bumps + heartbeat deltas -> 0 extra GETs.
    for (let i = 1; i <= 25; i++) {
      syncSig.value = { ...syncSig.peek(), lastSeq: 10 + i };
      deltaCb?.({ kind: 'delta', txSeq: i, lastSeq: 10 + i, ops: [{ kind: 'put_node', node: { id: 'agent:w', tags: ['agent', 'views'], body: {} } }] });
    }
    await new Promise((r) => setTimeout(r, 240));
    assert.equal(gets, 2, 'unrelated heartbeats must trigger 0 GETs');

    // Unchanged manual refresh skips both patch (rev) and IDB persist.
    await hub.refresh({ force: true });
    assert.equal(gets, 4);
    assert.equal(puts, 1, 'unchanged refresh must not rewrite IDB');
    assert.equal(hub.snapshot.peek().rev, revAfterInit, 'unchanged refresh must not bump rev');

    // Relevant view delta triggers refresh and persists new revision.
    serverClasses = [mkClass({ slug: 'alpha' }, 2)];
    deltaCb?.({ kind: 'delta', txSeq: 30, lastSeq: 40, ops: [{ kind: 'emit_event', eventKind: 'view.class.saved', target: 'vc_alpha' }] });
    await new Promise((r) => setTimeout(r, 240));
    assert.equal(gets, 6);
    assert.equal(puts, 2);
    assert.equal(hub.snapshot.peek().classes[0]?.node_version, 2);

    // Reconnecting -> live triggers refresh even without a delta op.
    syncSig.value = { ...syncSig.peek(), phase: 'reconnecting' };
    syncSig.value = { ...syncSig.peek(), phase: 'live', lastSeq: 45 };
    await new Promise((r) => setTimeout(r, 240));
    assert.equal(gets, 8);
    ac.abort();
  });

  it('8. warms cold cache only when gated, coalesces single-flight, hydrates frame 0, and wipes on 401/purge/scope switch', async () => {
    const idbMod = await import('@imp/core/idb');
    const warm = (api as unknown as {
      scheduleViewsCatalogWarm: (host: unknown, opts?: { readonly delayMs?: number }) => () => void;
    }).scheduleViewsCatalogWarm;
    assert.equal(typeof warm, 'function', 'scheduleViewsCatalogWarm exported');

    const mkEnv = (opts: {
      onLine?: boolean;
      hidden?: boolean;
      phase?: 'live' | 'offline' | 'hydrating' | 'paused_auth';
      authRequired?: boolean;
      view?: string;
      conn?: { saveData?: boolean; effectiveType?: string };
      partition?: { instanceId: string; principalHash: string; storeId: string; dbName: string };
      storeId?: string;
      defer?: boolean;
      delayPut?: boolean;
      fail401?: boolean;
    } = {}) => {
      let gets = 0;
      let release: (() => void) | null = null;
      let releasePut: (() => void) | null = null;
      let authCalls = 0;
      let fail401 = opts.fail401 ?? false;
      const gate = opts.defer ? new Promise<void>((r) => { release = r; }) : Promise.resolve();
      const putGate = opts.delayPut ? new Promise<void>((r) => { releasePut = r; }) : Promise.resolve();
      const client: ViewsHttpClient = {
        baseUrl: 'http://127.0.0.1:1',
        resolveUrl: (u) => u,
        fetch: async () => { throw new Error('unexpected'); },
        json: async <T>(url: string): Promise<T> => {
          gets += 1;
          await gate;
          if (fail401) throw Object.assign(new Error('Unauthorized'), { status: 401, code: 'auth_required' });
          if (url.includes('/api/views/classes')) return { classes: [mkClass({ slug: 'warmed' })], truncated: false } as T;
          return { instances: [], truncated: false } as T;
        },
      };
      const pages = new Map<string, { payload: unknown; stale?: boolean }>();
      const part = opts.partition ?? { instanceId: 'i1', principalHash: 'p1', storeId: opts.storeId ?? 'default', dbName: 'db1' };
      const cache = {
        partition: part,
        peekPage: <T>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
        getPage: async <T>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
        putPage: async (inp: { key: string; payload: unknown; stale?: boolean }) => {
          await putGate;
          pages.set(inp.key, { payload: inp.payload, ...(inp.stale !== undefined ? { stale: inp.stale } : {}) });
          return true;
        },
        clearMemory: () => { pages.clear(); },
        handleAuthRequired: async () => { authCalls += 1; pages.clear(); },
      };
      const sync = reactiveMod.signal({
        phase: opts.phase ?? 'live',
        storeId: opts.storeId ?? 'default',
        lastSeq: 5,
        pendingCount: 0,
        conflictCount: 0,
        unknownCount: 0,
        ...(opts.authRequired ? { authRequired: true } : {}),
      });
      const state = { sync, local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb) } as unknown as UiState;
      const view = reactiveMod.signal(opts.view ?? 'chat');
      const doc = {
        visibilityState: opts.hidden ? 'hidden' : 'visible',
        defaultView: {
          navigator: { onLine: opts.onLine ?? true, ...(opts.conn ? { connection: opts.conn } : {}) },
          addEventListener() {},
          removeEventListener() {},
        },
        addEventListener() {},
        removeEventListener() {},
      } as unknown as Document;
      const ac = new AbortController();
      return {
        host: { client, offlineCache: cache, state, view, document: doc, signal: ac.signal },
        doc, state, sync, view, cache, pages, ac,
        gets: () => gets,
        authCalls: () => authCalls,
        setFail401: (v: boolean) => { fail401 = v; },
        release: () => release?.(),
        releasePut: () => releasePut?.(),
      };
    };

    // Suppressed under offline, hidden, saveData, 2g, 3g, authRequired, already on views, and abort.
    for (const [label, cfg] of [
      ['offline-nav', { onLine: false }],
      ['offline-phase', { phase: 'offline' as const }],
      ['hidden', { hidden: true }],
      ['saveData', { conn: { saveData: true } }],
      ['2g', { conn: { effectiveType: '2g' } }],
      ['3g', { conn: { effectiveType: '3g' } }],
      ['authRequired', { authRequired: true }],
      ['on-views', { view: 'views' }],
    ] as const) {
      const e = mkEnv(cfg);
      warm(e.host, { delayMs: 5 });
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(e.gets(), 0, `warm must fire 0 GETs when ${label}`);
      e.ac.abort();
    }

    // Legacy v: 1 IDB snapshot (pre-workbench rename) is ignored rather than hydrating stale placement keys.
    const legacyCached = mkEnv();
    legacyCached.pages.set('snap:views_catalog', {
      payload: {
        v: 1,
        saved_at_ms: 1,
        classes: [mkClass({ slug: 'legacy-v1' })],
        instances: [{ ...mkInstance('vi_old'), instance: { ...mkInstance('vi_old').instance, placement: { workspace_id: 'default', order: 0, size_slot: 'md', pinned: false } } }],
        rendered: {},
        details: {},
      },
    });
    const lAc = new AbortController();
    const lHub = api.acquireViewsHub(legacyCached.doc, legacyCached.state, legacyCached.host as never, lAc.signal);
    assert.equal(lHub.snapshot.peek().hydrated, false, 'legacy v:1 IDB snapshot ignored');
    lAc.abort();
    legacyCached.ac.abort();

    // Already cached in IDB -> 0 network GETs, primes L1 for synchronous frame-0 mount.
    const cached = mkEnv();
    cached.pages.set('snap:views_catalog', {
      payload: { v: 2, saved_at_ms: 1, classes: [mkClass({ slug: 'from-idb' })], instances: [], rendered: {}, details: {} },
    });
    warm(cached.host, { delayMs: 5 });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(cached.gets(), 0, 'warm skips network when IDB already has snapshot');
    const cAc = new AbortController();
    const cHub = api.acquireViewsHub(cached.doc, cached.state, cached.host as never, cAc.signal);
    assert.equal(cHub.snapshot.peek().hydrated, true, 'frame-0 hydrated');
    assert.equal(cHub.snapshot.peek().loading, false, 'fresh cached mount avoids spinner flash');
    assert.equal(cHub.snapshot.peek().classes[0]?.class.slug, 'from-idb');
    await cHub.refresh();
    cAc.abort();
    cached.ac.abort();

    // Cold warm coalesces mid-flight with acquireViewsHub (0 duplicate GETs).
    const coal = mkEnv({ defer: true });
    warm(coal.host, { delayMs: 5 });
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(coal.gets(), 2, 'warm started 1 pair');
    const hAc = new AbortController();
    const hHub = api.acquireViewsHub(coal.doc, coal.state, coal.host as never, hAc.signal);
    assert.equal(coal.gets(), 2, 'hub joined in-flight warm pair with 0 duplicate GETs');
    coal.release();
    await hHub.refresh();
    assert.equal(hHub.snapshot.peek().classes[0]?.class.slug, 'warmed');
    hAc.abort();
    coal.ac.abort();

    // Scoped L1 hydrates frame 0 even before async IDB putPage commits, and respects clearMemory/401/purge/scope.
    const l1 = mkEnv({ delayPut: true });
    warm(l1.host, { delayMs: 5 });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(l1.cache.peekPage('snap:views_catalog'), null, 'IDB putPage still pending');
    const m1Ac = new AbortController();
    const m1 = api.acquireViewsHub(l1.doc, l1.state, l1.host as never, m1Ac.signal);
    assert.equal(m1.snapshot.peek().hydrated, true, 'scoped L1 mirror hydrates synchronously before IDB commit');
    assert.equal(m1.snapshot.peek().classes[0]?.class.slug, 'warmed');
    // Different principal on same doc never sees p1's L1 entry.
    const bobCache = { ...l1.cache, partition: { instanceId: 'i1', principalHash: 'p2', storeId: 'default', dbName: 'db2' }, peekPage: () => null, getPage: async () => null };
    const bobAc = new AbortController();
    const bob = api.acquireViewsHub(l1.doc, l1.state, { ...l1.host, offlineCache: bobCache } as never, bobAc.signal);
    assert.equal(bob.snapshot.peek().hydrated, false, 'no cross-principal L1 bleed');
    bobAc.abort();
    l1.releasePut();
    await m1.refresh();
    await new Promise((r) => setTimeout(r, 10));

    // Host clearMemory after IDB commit prevents L1 resurrection.
    m1Ac.abort();
    l1.cache.clearMemory();
    const m2Ac = new AbortController();
    const m2 = api.acquireViewsHub(l1.doc, l1.state, l1.host as never, m2Ac.signal);
    assert.equal(m2.snapshot.peek().hydrated, false, 'clearMemory prevents L1 resurrection');
    await m2.refresh();
    assert.equal(m2.snapshot.peek().hydrated, true);

    // 401 wipes snapshot, L1, and triggers handleAuthRequired.
    l1.setFail401(true);
    await m2.refresh({ force: true });
    assert.equal(m2.snapshot.peek().hydrated, false, '401 clears hydrated snapshot');
    assert.equal(m2.snapshot.peek().classes.length, 0);
    assert.equal(l1.authCalls(), 1);
    assert.equal(l1.cache.peekPage('snap:views_catalog'), null);
    m2Ac.abort();

    // Store switch wipes active hub snapshot synchronously.
    l1.setFail401(false);
    const m3Ac = new AbortController();
    const m3 = api.acquireViewsHub(l1.doc, l1.state, l1.host as never, m3Ac.signal);
    await m3.refresh();
    assert.equal(m3.snapshot.peek().hydrated, true);
    l1.sync.value = { ...l1.sync.peek(), storeId: 'store-b', lastSeq: 1 };
    assert.equal(m3.snapshot.peek().hydrated, false, 'store switch clears prior snapshot synchronously');
    assert.equal(m3.snapshot.peek().classes.length, 0);
    // Cross-tab purge wipes active hub snapshot synchronously (and ignores other instances).
    l1.sync.value = { ...l1.sync.peek(), storeId: 'default', lastSeq: 2 };
    await m3.refresh();
    assert.equal(m3.snapshot.peek().hydrated, true);
    await idbMod.purgeInstance('other-inst');
    assert.equal(m3.snapshot.peek().hydrated, true, 'unrelated instance purge ignored');
    await idbMod.purgeInstance('i1');
    assert.equal(m3.snapshot.peek().hydrated, false, 'matching instance purge wipes active snapshot');
    assert.equal(m3.snapshot.peek().classes.length, 0);
    m3Ac.abort();
    l1.ac.abort();

    // If scope diverges between warm registration and writeScopedCache, stop() clears the written scope too.
    const div = mkEnv({ delayPut: true });
    let divStore = 'default';
    const stopDiv = warm({ ...div.host, getStoreId: () => divStore }, { delayMs: 10 });
    divStore = 'store-b';
    div.cache.partition = { ...div.cache.partition, storeId: 'store-b', dbName: 'db-b' };
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(div.gets(), 2, 'warm fetched diverged scope');
    stopDiv();
    const divHubAc = new AbortController();
    const divHub = api.acquireViewsHub(div.doc, div.state, { ...div.host, getStoreId: () => divStore } as never, divHubAc.signal);
    assert.equal(divHub.snapshot.peek().hydrated, false, 'stop() clears pending L1 for diverged written scope');
    div.releasePut();
    divHubAc.abort();
    div.ac.abort();

    // registerWidgets caches the lean catalog via warm and skips warm when aborted/hidden/offline/constrained.
    const catFactories = new Map<string, (root: HTMLElement, ctx: { signal: AbortSignal }) => unknown>();
    const regEnv = mkEnv({ hidden: true });
    (regEnv.doc as unknown as { hidden: boolean }).hidden = true;
    viewsIdx.registerWidgets({
      register(m: { kind: string }, opts: { factory: (root: HTMLElement, ctx: { signal: AbortSignal }) => unknown }) {
        catFactories.set(m.kind, opts.factory);
      },
    } as never, regEnv.host as never);
    const abortedAc = new AbortController();
    abortedAc.abort();
    assert.equal(catFactories.get('views.catalog')!({} as HTMLElement, { signal: abortedAc.signal }), undefined);
    regEnv.ac.abort();

    // fetchRender single-flight is abort-safe: sync abort-then-retry never joins a dead promise,
    // and one of two concurrent callers aborting leaves the sibling request alive (1 GET).
    const rf = mkEnv();
    let renderCalls = 0;
    const renderClient: ViewsHttpClient = {
      ...rf.host.client,
      json: async <T>(url: string, init?: RequestInit): Promise<T> => {
        if (!url.includes('/api/views/render')) return rf.host.client.json<T>(url, init);
        renderCalls += 1;
        await new Promise<void>((res, rej) => {
          const t = setTimeout(res, 15);
          init?.signal?.addEventListener('abort', () => {
            clearTimeout(t);
            rej(Object.assign(new Error('Aborted'), { name: 'AbortError' }));
          }, { once: true });
        });
        return { paradigm: 'imp.markdown@1', spec_sha256: 'h', version: 1, tainted: false, frozen: false, markdown: 'ok' } as T;
      },
    };
    const rHubAc = new AbortController();
    const rHub = api.acquireViewsHub(rf.doc, rf.state, { ...rf.host, client: renderClient } as never, rHubAc.signal);
    const a1 = new AbortController();
    const p1 = rHub.fetchRender({ class_id: 'vc_a', version: 1, mode: 'widget' }, 'k1', a1.signal);
    a1.abort();
    const a2 = new AbortController();
    const p2 = rHub.fetchRender({ class_id: 'vc_a', version: 1, mode: 'widget' }, 'k1', a2.signal);
    await assert.rejects(p1, { name: 'AbortError' });
    assert.equal((await p2).markdown, 'ok', 'sync retry after abort must not inherit aborted flight');
    assert.equal(renderCalls, 2);
    const b1 = new AbortController();
    const b2 = new AbortController();
    const q1 = rHub.fetchRender({ class_id: 'vc_b', version: 1, mode: 'widget' }, 'k2', b1.signal);
    const q2 = rHub.fetchRender({ class_id: 'vc_b', version: 1, mode: 'widget' }, 'k2', b2.signal);
    b1.abort();
    await assert.rejects(q1, { name: 'AbortError' });
    assert.equal((await q2).markdown, 'ok', 'sibling caller survives partial abort');
    assert.equal(renderCalls, 3, 'concurrent render callers share 1 GET');
    rHubAc.abort();
    rf.ac.abort();
  });

  it('9. task-353: overlayInstance projects at 0ms, keeps IDB clean, fences stale refresh, rolls back to newer base & resolves waitInstance', async () => {
    const cls = mkClass({ slug: 'opt', title: 'Opt' });
    let serverInsts = [
      mkInstance('vi_a', { order: 0 }, { class_id: cls.class.id, title_override: 'A v1' }),
      mkInstance('vi_b', { order: 1 }, { class_id: cls.class.id, title_override: 'B v1' }),
    ];
    let holdInstGet = false;
    const heldGets: Array<(v: unknown) => void> = [];
    const client: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unexpected'); },
      json: async <T>(url: string): Promise<T> => {
        if (url.includes('/api/views/classes')) return { classes: [cls], truncated: false } as T;
        if (url.includes('/api/views/instances')) {
          if (holdInstGet) return await new Promise<T>((r) => heldGets.push(r as (v: unknown) => void));
          return { instances: serverInsts, truncated: false } as T;
        }
        return { ok: true } as T;
      },
    };
    const stored = new Map<string, { payload: Record<string, unknown> }>();
    const cache: ViewsOfflineCacheLike = {
      getPage: async <T>(k: string) => (stored.get(k) as { payload: T } | undefined) ?? null,
      putPage: async (inp) => { stored.set(inp.key, { payload: inp.payload as Record<string, unknown> }); return true; },
    };
    const syncSig = reactiveMod.signal({
      phase: 'live' as 'live' | 'paused_auth', storeId: 'proj-opt', lastSeq: 1,
      pendingCount: 0, conflictCount: 0, unknownCount: 0,
    });
    const fakeState = {
      sync: syncSig,
      local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb),
    } as unknown as UiState;
    const fakeDoc = {
      visibilityState: 'visible', defaultView: null, addEventListener() {}, removeEventListener() {},
    } as unknown as Document;
    const ac = new AbortController();
    const hub = api.acquireViewsHub(fakeDoc, fakeState, { client, offlineCache: cache, getStoreId: () => 'proj-opt' }, ac.signal);
    await hub.refresh({ force: true });

    const byId = (id: string) => hub.snapshot.peek().instances.find((r) => r.instance.id === id);
    // Sibling overlays apply synchronously at 0ms without mutating persisted IDB base.
    const ovA = hub.overlayInstance('vi_a', (c) => (c ? { ...c, instance: { ...c.instance, lifecycle: 'soft_closed' } } : null));
    const ovB = hub.overlayInstance('vi_b', (c) => (c ? { ...c, instance: { ...c.instance, lifecycle: 'soft_closed' } } : null));
    assert.equal(byId('vi_a')?.instance.lifecycle, 'soft_closed');
    assert.equal(byId('vi_b')?.instance.lifecycle, 'soft_closed');
    let waitedA = false;
    const waitP = hub.waitInstance('vi_a').then(() => { waitedA = true; });
    await Promise.resolve();
    assert.equal(waitedA, false, 'waitInstance waits while overlay is pending');

    // Start a refresh BEFORE ovA commits; it also delivers a newer title for vi_b.
    holdInstGet = true;
    const staleRef = hub.refresh({ force: true });
    for (let i = 0; i < 6 && heldGets.length === 0; i++) await Promise.resolve();
    assert.equal(heldGets.length, 1);
    const closedA = { ...serverInsts[0]!, node_version: 2, instance: { ...serverInsts[0]!.instance, lifecycle: 'soft_closed' as const } };
    ovA.commit(closedA);
    await waitP;
    assert.equal(waitedA, true);
    // Persisted IDB snapshot reflects committed vi_a, NOT still-pending optimistic vi_b.
    const persisted = (stored.get('snap:views_catalog:proj-opt')?.payload['instances'] ?? []) as Array<{ instance: { id: string; lifecycle: string } }>;
    assert.equal(persisted.find((r) => r.instance.id === 'vi_a')?.instance.lifecycle, 'soft_closed');
    assert.equal(persisted.find((r) => r.instance.id === 'vi_b')?.instance.lifecycle, 'active');

    // Stale pre-commit refresh resolves: cannot resurrect vi_a or vi_b.
    const newerB = { ...serverInsts[1]!, node_version: 3, instance: { ...serverInsts[1]!.instance, title_override: 'B v3 SSE' } };
    heldGets.shift()!({ instances: [serverInsts[0]!, newerB], truncated: false });
    await staleRef;
    assert.equal(byId('vi_a')?.instance.lifecycle, 'soft_closed', 'stale GET must not resurrect committed close');
    assert.equal(byId('vi_a')?.node_version, 2);
    assert.equal(byId('vi_b')?.instance.lifecycle, 'soft_closed', 'pending sibling stays hidden');

    // Rollback of vi_b restores newer SSE base without touching vi_a.
    ovB.rollback();
    assert.equal(byId('vi_b')?.instance.lifecycle, 'active');
    assert.equal(byId('vi_b')?.instance.title_override, 'B v3 SSE');
    assert.equal(byId('vi_a')?.instance.lifecycle, 'soft_closed');

    // Post-commit refresh reconciles authoritatively (e.g. vi_a reopened remotely).
    holdInstGet = false;
    serverInsts = [{ ...serverInsts[0]!, node_version: 4 }, newerB];
    await hub.refresh({ force: true });
    assert.equal(byId('vi_a')?.instance.lifecycle, 'active');
    assert.equal(byId('vi_a')?.node_version, 4);

    // Auth wipe clears base/overlays, resolves waitInstance, and blocks stale cross-epoch commit.
    const ovWipe = hub.overlayInstance('vi_a', (c) => (c ? { ...c, instance: { ...c.instance, lifecycle: 'soft_closed' } } : null));
    let wipeResolved = false;
    const wipeWait = hub.waitInstance('vi_a').then(() => { wipeResolved = true; });
    syncSig.value = { ...syncSig.peek(), phase: 'paused_auth' as const };
    await wipeWait;
    assert.equal(wipeResolved, true);
    assert.equal(hub.snapshot.peek().instances.length, 0);
    ovWipe.commit(closedA);
    assert.equal(hub.snapshot.peek().instances.length, 0, 'stale pre-wipe commit must not leak into wiped scope');

    // Conflict classification helpers.
    assert.equal(model.viewErrorStatus({ status: 409 }), 409);
    assert.equal(model.viewErrorStatus(new Error('x')), 0);
    assert.equal(model.isViewConflictError({ status: 409 }), true);
    assert.equal(model.isViewConflictError({ status: 400, code: 'E_VERSION_CONFLICT' }), true);
    assert.equal(model.isViewConflictError({ status: 500 }), false);
    ac.abort();
  });

  it('10. validates promoted v_<slug> page helpers, selection resolution, and staleness', () => {
    assert.equal(model.isValidPageSlug('v_ops-1'), true);
    assert.equal(model.isValidPageSlug('v_0'), true);
    assert.equal(model.isValidPageSlug(`v_${'a'.repeat(30)}`), true);
    for (const bad of ['', 'ops', 'v_', 'v_-bad', 'v__bad', 'v_Bad', 'v_settings', 'v_default', 'v_omnibox', 'v_prototype', 'v_constructor', `v_${'a'.repeat(31)}`]) {
      assert.equal(model.isValidPageSlug(bad), false, `expected invalid: ${bad}`);
    }
    assert.equal(model.defaultPageSlugForClass('settings'), 'v_view_settings');
    assert.equal(model.defaultPageSlugForClass('Task Pulse!'), 'v_task_pulse_');
    assert.equal(model.defaultPageSlugForClass('a'.repeat(48)).length, 32);
    assert.equal(model.readPromotedPageSlug({ view: 'v_ops' }), 'v_ops');
    assert.equal(model.readPromotedPageSlug({ view: 'views' }), '');

    const cls = mkClass({ slug: 'ops', lifecycle: 'active' });
    const pageInst = mkInstance(
      'vi_p1',
      { page_slug: 'v_ops', page_nav: 'primary', order: 2 },
      { class_id: 'vc_ops', surface: 'page' },
    );
    assert.equal(model.resolveEffectiveSelection('v_ops', '', [cls], [pageInst]).kind, 'instance');
    assert.equal(model.resolveEffectiveSelection('v_missing', '', [cls], [pageInst]).kind, 'missing');
    assert.equal(model.isPromotedInstanceStale(pageInst, cls), false);
    assert.equal(model.isPromotedInstanceStale(pageInst, mkClass({ slug: 'ops', lifecycle: 'trashed' })), true);
    assert.equal(model.isPromotedInstanceStale(mkInstance('vi_p2', {}, { class_id: 'vc_ops', surface: 'grid' }), cls), true);
    assert.equal(model.isPromotedInstanceStale(mkInstance('vi_p3', {}, { class_id: 'vc_ops', surface: 'page', lifecycle: 'soft_closed' }), cls), true);
    assert.match(
      model.formatPlacementSummary(pageInst.instance, 'wide', { grid: { col_span: 2, row_span: 1 }, order: 2 }),
      /page \(\?view=v_ops, nav=primary\)/,
    );
  });

  it('11. task-357: models projected [[ui.pages]] views (imp.module@1 / imp.frame@1), sorting, filtering, guards, and safe Open intents', () => {
    // Authorable editor paradigms never expose Ring-1-only imp.module@1.
    assert.equal(model.VIEW_PARADIGMS.includes('imp.module@1'), false);
    assert.equal(model.isDeclarativeParadigm('imp.view@1'), true);
    assert.equal(model.isDeclarativeParadigm('imp.doc@1'), true);
    assert.equal(model.isDeclarativeParadigm('imp.markdown@1'), true);
    assert.equal(model.isDeclarativeParadigm('imp.frame@1'), false);
    assert.equal(model.isDeclarativeParadigm('imp.module@1'), false);

    const mkPage = (
      plugin: string,
      id: string,
      title: string,
      nav: 'primary' | 'actions' | 'none',
      navOrder: number,
      over: Partial<ViewClassBody> = {},
    ): ViewClassRecord => ({
      ...mkClass({
        id: `${plugin}.${id}`,
        slug: id,
        title,
        origin: 'builtin',
        plugin,
        paradigm: 'imp.module@1',
        ring: 'ring1a',
        trust: 'first-party',
        supported_surfaces: ['page', 'pane'],
        params_schema: { q: { type: 'string', label: 'q', url: true }, status: { type: 'string', label: 'status', default: 'all', url: true } },
        page: {
          page_id: id,
          nav,
          nav_order: navOrder,
          default_priority: 100,
          layout: 'pane',
          widget: `${plugin}.${id}`,
          params: ['q', 'status'],
          param_defaults: { status: 'all' },
          filter_params: ['q', 'status'],
        },
        ...over,
      }),
      owner: `plugin:${plugin}`,
    });

    const settings = mkPage('workbench', 'settings', 'Settings', 'actions', 100);
    const quota = mkPage('models', 'quota', 'Quota', 'primary', 50);
    const chat = mkPage('swarm', 'chat', 'Chat', 'primary', 20);
    const tasks = mkPage('tasks', 'tasks', 'Tasks', 'primary', 30);
    const flywheel = mkPage('flywheel', 'flywheel', 'Flywheel', 'primary', 35);
    const agents = mkPage('swarm', 'agents', 'Agents', 'primary', 40);
    const oopFrame = mkPage('ext', 'radar', 'Radar', 'none', 90, {
      origin: 'plugin',
      paradigm: 'imp.frame@1',
      ring: 'ring2',
      trust: 'sandboxed',
    });
    const declPage = mkPage('ext', 'brief', 'Brief', 'none', 95, {
      origin: 'plugin',
      paradigm: 'imp.view@1',
      ring: 'ring1b',
      trust: 'first-party',
    });
    const userCls = mkClass({ slug: 'chat', title: 'Alpha Custom' });
    const userFrame = mkClass({ slug: 'custom-frame', title: 'Custom Frame', paradigm: 'imp.frame@1' });
    const trashedUser = mkClass({ slug: 'old', title: 'Old', lifecycle: 'trashed' });

    const all = [userCls, settings, oopFrame, quota, agents, flywheel, tasks, chat, declPage, userFrame, trashedUser];
    assert.deepEqual(
      model.filterClasses(all, { q: '', origin: 'all', status: 'active' }).map((r) => r.class.id),
      [
        'swarm.chat', 'tasks.tasks', 'flywheel.flywheel', 'swarm.agents', 'models.quota',
        'workbench.settings', 'ext.radar', 'ext.brief', 'vc_chat', 'vc_custom-frame',
      ],
    );
    assert.deepEqual(
      model.filterClasses(all, { q: '', origin: 'builtin', status: 'active' }).map((r) => r.class.id),
      ['swarm.chat', 'tasks.tasks', 'flywheel.flywheel', 'swarm.agents', 'models.quota', 'workbench.settings'],
    );
    assert.deepEqual(
      model.filterClasses(all, { q: '', origin: 'plugin', status: 'active' }).map((r) => r.class.id),
      ['ext.radar', 'ext.brief'],
    );
    assert.deepEqual(
      model.filterClasses(all, { q: 'swarm', origin: 'all', status: 'active' }).map((r) => r.class.id),
      ['swarm.chat', 'swarm.agents'],
    );
    assert.deepEqual(
      model.filterClasses(all, { q: 'actions', origin: 'all', status: 'active' }).map((r) => r.class.id),
      ['workbench.settings'],
    );
    assert.deepEqual(
      model.filterClasses(all, { q: 'built-in', origin: 'all', status: 'active' }).length,
      6,
    );
    assert.deepEqual(
      model.filterClasses(all, { q: '', origin: 'all', status: 'trashed' }).map((r) => r.class.id),
      ['vc_old'],
    );

    // Guards: non-deletable, non-editable, non-instantiable, declarative-only fork for page-backed.
    for (const rec of [chat, settings, oopFrame]) {
      assert.equal(model.isPageBackedClass(rec.class), true);
      assert.equal(model.isClassDeletable(rec.class), false);
      assert.equal(model.isClassEditable(rec.class), false);
      assert.equal(model.isClassInstantiable(rec.class), false);
      assert.equal(model.isClassForkable(rec.class), false);
    }
    assert.equal(model.isClassForkable(declPage.class), true);
    assert.equal(model.isClassDeletable(declPage.class), false);
    assert.equal(model.isClassForkable(userCls.class), true);
    assert.equal(model.isClassForkable(userFrame.class), true);
    assert.equal(model.isClassEditable(userCls.class), true);
    assert.equal(model.isClassInstantiable(userCls.class), true);

    const projInst: ViewInstanceRecord = {
      ...mkInstance('vp_workbench_settings', { page_slug: 'settings', page_nav: 'actions', order: 100 }, { class_id: 'workbench.settings', surface: 'page' }),
      owner: 'plugin:workbench',
    };
    assert.equal(model.isProjectedPageInstance(projInst), true);
    assert.equal(model.isProjectedPageInstance(mkInstance('vi_u'), userCls), false);

    assert.deepEqual(model.describeOriginBadge('builtin'), { label: 'Built-in', tone: 'info' });
    assert.deepEqual(model.describeOriginBadge('plugin'), { label: 'Plugin', tone: 'accent' });
    assert.deepEqual(model.describeNavBadge('primary'), { label: 'Primary nav', tone: 'accent' });
    assert.deepEqual(model.describeNavBadge('actions'), { label: 'Actions nav', tone: 'info' });
    assert.deepEqual(model.describeNavBadge('none'), { label: 'Secondary page', tone: 'neutral' });
    assert.equal(model.describeNavBadge(undefined), null);

    // Safe Open view intent: merges defaults + overrides, strips disallowed/view/proto/blank,
    // and opens self-referential `views.views` while clearing `view_id` & `section` (zero loops).
    assert.deepEqual(
      model.buildOpenPageIntent(tasks.class, { status: 'todo', q: '  alpha ', view: 'evil', extra: 'drop', constructor: 'no' }),
      { view: 'tasks', status: 'todo', q: 'alpha' },
    );
    assert.deepEqual(model.buildOpenPageIntent(tasks.class, { q: '   ' }), { view: 'tasks', status: 'all' });
    const viewsSelf = mkPage('views', 'views', 'Views', 'primary', 45);
    viewsSelf.class = {
      ...viewsSelf.class,
      params_schema: {
        view_id: { type: 'string' }, tab: { type: 'string' }, section: { type: 'string' },
        origin: { type: 'string' }, status: { type: 'string', default: 'active' },
        workbench: { type: 'string' }, q: { type: 'string' },
      },
      page: {
        ...viewsSelf.class.page!,
        detail_param: 'view_id',
        params: ['view_id', 'tab', 'section', 'origin', 'status', 'workbench', 'q'],
        param_defaults: { status: 'active' },
        filter_params: ['tab', 'origin', 'status', 'q'],
        unwind_params: ['section', 'view_id'],
      },
    };
    assert.deepEqual(
      model.configurablePageParams(viewsSelf.class).map(([k]) => k),
      ['tab', 'origin', 'status', 'workbench', 'q'],
    );
    assert.deepEqual(
      model.buildOpenPageIntent(viewsSelf.class, {
        view_id: 'views.views', section: 'inspect', tab: 'catalog', origin: 'builtin',
        workbench: 'ops', q: '  glance ', extra: 'drop',
      }),
      { view: 'views', tab: 'catalog', origin: 'builtin', status: 'active', workbench: 'ops', q: 'glance', view_id: null, section: null },
    );
    assert.deepEqual(
      model.buildOpenPageIntent(viewsSelf.class),
      { view: 'views', status: 'active', tab: null, origin: null, workbench: null, q: null, view_id: null, section: null },
    );
    assert.equal(model.isPageBackedClass(viewsSelf.class), true);
    assert.equal(model.isModuleClass(viewsSelf.class), true);
    assert.equal(model.isClassInstantiable(viewsSelf.class), false);
    assert.equal(model.isClassDeletable(viewsSelf.class), false);
    assert.equal(model.isClassForkable(viewsSelf.class), false);

    // Prebuilt declarative plugin view, standalone module/frame blocks, and unmirrored local:widgets.
    const fwGlance = mkClass({
      id: 'flywheel.glance', slug: 'glance', origin: 'builtin', plugin: 'flywheel', ring: 'ring1a',
      paradigm: 'imp.view@1', supported_surfaces: ['inline', 'glance', 'grid', 'pane', 'split', 'page'],
    });
    assert.equal(model.isPageBackedClass(fwGlance.class), false);
    assert.equal(model.isModuleClass(fwGlance.class), false);
    assert.equal(model.isClassInstantiable(fwGlance.class), true);
    assert.equal(model.isClassForkable(fwGlance.class), true);
    assert.equal(model.isClassEditable(fwGlance.class, 'plugin:flywheel'), false);
    assert.equal(model.isClassDeletable(fwGlance.class, 'plugin:flywheel'), false);
    assert.equal(model.buildOpenPageIntent(fwGlance.class), null);

    const modBlk = mkClass({
      id: 'workbench.feedback', slug: 'feedback', origin: 'builtin', plugin: 'workbench', ring: 'ring1a',
      paradigm: 'imp.module@1', supported_surfaces: ['pane'],
    });
    assert.equal(model.isPageBackedClass(modBlk.class), false);
    assert.equal(model.isModuleClass(modBlk.class), true);
    assert.equal(model.isClassInstantiable(modBlk.class), false);
    assert.equal(model.isClassForkable(modBlk.class), false);
    assert.equal(model.buildOpenPageIntent(modBlk.class), null);

    const plugFrame = mkClass({
      id: 'ext.widget', slug: 'widget', origin: 'plugin', plugin: 'ext', ring: 'ring2',
      paradigm: 'imp.frame@1', supported_surfaces: ['pane', 'grid'],
    });
    assert.equal(model.isClassInstantiable(plugFrame.class), true);
    assert.equal(model.isClassForkable(plugFrame.class), false);
    assert.equal(model.isClassDeletable(plugFrame.class, 'plugin:ext'), false);

    const localWidget: ViewClassRecord = {
      ...mkClass({ id: 'vc_local_card', slug: 'local_card', origin: 'user', ring: 'ring3a', paradigm: 'imp.view@1', disk_mirror_path: 'widgets/local_card.view.json' }),
      owner: 'local:widgets',
    };
    assert.equal(model.isClassDeletable(localWidget.class, localWidget.owner), false);
    assert.equal(model.isClassEditable(localWidget.class, localWidget.owner), false);
    assert.equal(model.isClassForkable(localWidget.class), true);
    assert.equal(model.isClassInstantiable(localWidget.class), true);
    // Non-grid user/workspace_repo/plugin classes cannot be placed as dashboard tiles
    // (mirrors backend surface check in packages/views/src/lifecycle/instances.rs).
    for (const origin of ['user', 'workspace_repo', 'plugin', 'builtin'] as const) {
      const pageOnly = mkClass({ id: `vc_page_${origin}`, slug: `page_${origin}`, origin, supported_surfaces: ['page', 'pane'] });
      const inlineOnly = mkClass({ id: `vc_inline_${origin}`, slug: `inline_${origin}`, origin, supported_surfaces: ['inline'] });
      const emptySurf = mkClass({ id: `vc_empty_${origin}`, slug: `empty_${origin}`, origin, supported_surfaces: [] });
      assert.equal(model.isClassInstantiable(pageOnly.class), false, `${origin} page/pane-only must not be grid-instantiable`);
      assert.equal(model.isClassInstantiable(inlineOnly.class), false, `${origin} inline-only must not be grid-instantiable`);
      assert.equal(model.isClassInstantiable(emptySurf.class), false, `${origin} empty surfaces must not be grid-instantiable`);
    }
    assert.equal(
      model.isClassInstantiable(mkClass({ origin: 'workspace_repo', supported_surfaces: ['grid', 'pane'] }).class),
      true,
    );
    const nonGridPlugin = mkClass({ origin: 'plugin', ring: 'ring1b', paradigm: 'imp.view@1', supported_surfaces: ['page', 'pane'] });
    assert.equal(model.isClassInstantiable(nonGridPlugin.class), false);
    assert.equal(model.isClassEditable(nonGridPlugin.class, 'plugin:ext'), false);
    assert.equal(model.isClassForkable(nonGridPlugin.class), true);
    assert.notEqual(
      model.classRowSig(localWidget, 0, false, false),
      model.classRowSig({ ...localWidget, owner: 'human:owner' }, 0, false, false),
    );
    assert.equal(model.buildOpenPageIntent({ slug: '__proto__', params_schema: {} }), null);
    assert.equal(model.pageDefaultsStorageKey('tasks.tasks'), 'views:page_defaults:tasks.tasks');
    assert.notEqual(
      model.classRowSig(chat, 1, false, false),
      model.classRowSig({ ...chat, class: { ...chat.class, origin: 'plugin' } }, 1, false, false),
    );
  });

  it('11b. parses unified filter tokens, hydrates/dedupes URL params, computes shortcuts, and drops catalog facet selects', () => {
    const catSrc = readFileSync(resolve(VIEWS_UI, 'views_catalog.ts'), 'utf8');
    assert.equal(/catalog-origin|catalog-status|catalog-filter-popover|\bmkSelect\b|\bsyncSelect\b|\bmkPopover\b|\bclosePopover\b|\bwatchCompact\b|@imp\/components\/select/.test(catSrc), false, 'views_catalog.ts must not keep facet <imp-select> dropdowns or filter popover');
    assert.match(catSrc, /imp-filter-box/);
    assert.match(catSrc, /registerPageSearch/);

    // Form-input <imp-select> controls in dialogs/host/inspector remain intact.
    const dlgSrc = readFileSync(resolve(VIEWS_UI, 'views_dialogs.ts'), 'utf8');
    for (const part of ['class-paradigm', 'move-surface', 'delete-instance-policy', 'delete-data-policy']) {
      assert.match(dlgSrc, new RegExp(part));
    }

    assert.equal(model.parseViewOrigin('REPO'), 'workspace_repo');
    assert.equal(model.parseViewOrigin('built-in'), 'builtin');
    assert.equal(model.parseViewOrigin('workspace_repo'), 'workspace_repo');
    assert.equal(model.parseViewOrigin('__proto__'), 'all');
    assert.equal(model.parseViewOrigin('unknown'), 'all');
    assert.equal(model.parseViewStatus('TRASHED'), 'trashed');
    assert.equal(model.parseViewStatus('deprecated'), 'deprecated');
    assert.equal(model.parseViewStatus('all'), 'all');
    assert.equal(model.parseViewStatus('deleted'), 'active');
    assert.equal(model.parseViewStatus('constructor'), 'active');

    assert.deepEqual(model.parseViewsFilterQuery(''), { text: '', terms: [] });
    assert.deepEqual(
      model.parseViewsFilterQuery('  ORIGIN:repo  IS:Trashed  Alpha   Beta  '),
      { origin: 'workspace_repo', status: 'trashed', text: 'Alpha Beta', terms: ['alpha', 'beta'] },
    );
    assert.deepEqual(
      model.parseViewsFilterQuery('is:builtin status:deprecated is:plugin status:all'),
      { origin: 'plugin', status: 'all', text: '', terms: [] },
    );
    assert.deepEqual(
      model.parseViewsFilterQuery('#origin:user #status:trashed note'),
      { origin: 'user', status: 'trashed', text: 'note', terms: ['note'] },
    );
    assert.deepEqual(
      model.parseViewsFilterQuery('is:user is:active'),
      { origin: 'user', status: 'active', text: '', terms: [] },
    );
    assert.deepEqual(
      model.parseViewsFilterQuery('foo:bar origin:bogus status:deleted is:all origin: origin:__proto__ is:constructor'),
      {
        text: 'foo:bar origin:bogus status:deleted is:all origin: origin:__proto__ is:constructor',
        terms: ['foo:bar', 'origin:bogus', 'status:deleted', 'is:all', 'origin:', 'origin:__proto__', 'is:constructor'],
      },
    );

    // Deep-link hydration & deduplication without lost filters.
    assert.deepEqual(
      model.resolveViewsFilterParams({ origin: 'plugin', status: 'trashed', q: 'foo' }),
      { origin: 'plugin', status: 'trashed', text: 'foo', query: 'origin:plugin status:trashed foo' },
    );
    assert.deepEqual(
      model.resolveViewsFilterParams({ origin: 'plugin', status: 'trashed', q: 'origin:plugin is:trashed foo bar' }),
      { origin: 'plugin', status: 'trashed', text: 'foo bar', query: 'origin:plugin status:trashed foo bar' },
    );
    assert.deepEqual(
      model.resolveViewsFilterParams({ origin: 'plugin', status: 'trashed', q: 'origin:all status:active foo' }),
      { origin: 'all', status: 'active', text: 'foo', query: 'foo' },
    );
    assert.deepEqual(
      model.resolveViewsFilterParams({ q: 'origin:repo is:deprecated' }),
      { origin: 'workspace_repo', status: 'deprecated', text: '', query: 'origin:workspace_repo status:deprecated' },
    );
    assert.deepEqual(
      model.resolveViewsFilterParams({}),
      { origin: 'all', status: 'active', text: '', query: '' },
    );

    const sample = [
      mkClass({ id: 'swarm.chat', slug: 'chat', title: 'Chat Stream', origin: 'builtin', plugin: 'swarm', description: 'Live graph' }),
      mkClass({ id: 'ext.radar', slug: 'radar', title: 'Radar', origin: 'plugin', plugin: 'ext', description: 'Tracks foo:bar signals' }),
      mkClass({ id: 'ext.old', slug: 'old-ext', title: 'Old Ext', origin: 'plugin', lifecycle: 'trashed', description: 'Archived foo' }),
      mkClass({ id: 'vc_user', slug: 'my-notes', title: 'My Notes', origin: 'user', description: 'Daily log' }),
      mkClass({ id: 'vc_dep', slug: 'legacy', title: 'Legacy Board', origin: 'user', lifecycle: 'deprecated' }),
      mkClass({ id: 'vc_repo', slug: 'repo-ops', title: 'Repo Ops', origin: 'workspace_repo', tainted: true, ring: 'ring3b' }),
      mkClass({ id: 'vc_del', slug: 'gone', title: 'Gone', origin: 'user', lifecycle: 'deleted' }),
    ];
    const ids = (q: string, origin?: 'all' | ViewClassBody['origin'], status?: 'all' | ViewClassBody['lifecycle']) =>
      model.filterClasses(sample, { q, ...(origin ? { origin } : {}), ...(status ? { status } : {}) }).map((r) => r.class.id);

    assert.deepEqual(ids(''), ['swarm.chat', 'vc_user', 'ext.radar', 'vc_repo']);
    assert.deepEqual(ids('status:trashed'), ['ext.old']);
    assert.deepEqual(ids('is:trashed'), ['ext.old']);
    assert.deepEqual(ids('status:deprecated'), ['vc_dep']);
    assert.deepEqual(ids('is:deprecated'), ['vc_dep']);
    assert.deepEqual(ids('status:all'), ['swarm.chat', 'vc_dep', 'vc_user', 'ext.old', 'ext.radar', 'vc_repo']);
    assert.deepEqual(ids('origin:builtin swarm graph'), ['swarm.chat']);
    assert.deepEqual(ids('is:builtin'), ['swarm.chat']);
    assert.deepEqual(ids('is:plugin'), ['ext.radar']);
    assert.deepEqual(ids('is:user'), ['vc_user']);
    assert.deepEqual(ids('origin:repo'), ['vc_repo']);
    assert.deepEqual(ids('origin:workspace_repo'), ['vc_repo']);
    assert.deepEqual(ids('origin:all', 'plugin', 'active'), ['swarm.chat', 'vc_user', 'ext.radar', 'vc_repo']);
    assert.deepEqual(ids('origin:plugin status:trashed foo'), ['ext.old']);
    assert.deepEqual(ids('foo:bar'), ['ext.radar']);
    assert.deepEqual(ids('nope:missing'), []);
    assert.deepEqual(ids('status:deleted'), []);
    assert.deepEqual(ids('active'), []);

    // Shortcut descriptors: 7 label-only non-default facets, cross-filtered counts, zero active at default.
    const defSc = model.buildViewsFilterShortcuts(sample, { origin: 'all', status: 'active' });
    assert.deepEqual(defSc, [
      { id: 'origin:user', label: 'User', active: false, count: 1 },
      { id: 'origin:builtin', label: 'Built-in', active: false, count: 1 },
      { id: 'origin:plugin', label: 'Plugin', active: false, count: 1 },
      { id: 'origin:workspace_repo', label: 'Repo', active: false, count: 1 },
      { id: 'status:deprecated', label: 'Deprecated', active: false, count: 1 },
      { id: 'status:trashed', label: 'Trashed', active: false, count: 1 },
      { id: 'status:all', label: 'All states', active: false, count: 6 },
    ]);
    assert.equal(defSc.some((s) => s.active || 'icon' in s), false);

    const plugTrashSc = model.buildViewsFilterShortcuts(sample, { origin: 'plugin', status: 'trashed' });
    assert.deepEqual(plugTrashSc.find((s) => s.id === 'origin:plugin'), { id: 'origin:plugin', label: 'Plugin', active: true, count: 1 });
    assert.deepEqual(plugTrashSc.find((s) => s.id === 'origin:user'), { id: 'origin:user', label: 'User', active: false });
    assert.deepEqual(plugTrashSc.find((s) => s.id === 'status:trashed'), { id: 'status:trashed', label: 'Trashed', active: true, count: 1 });
    assert.deepEqual(plugTrashSc.find((s) => s.id === 'status:all'), { id: 'status:all', label: 'All states', active: false, count: 2 });

    const base = { origin: 'plugin' as const, status: 'trashed' as const, text: 'foo' };
    assert.deepEqual(model.applyViewsFilterShortcut(base, 'origin:builtin', true), { origin: 'builtin', status: 'trashed', text: 'foo' });
    assert.deepEqual(model.applyViewsFilterShortcut(base, 'origin:plugin', false), { origin: 'all', status: 'trashed', text: 'foo' });
    assert.deepEqual(model.applyViewsFilterShortcut(base, 'status:trashed', false), { origin: 'plugin', status: 'active', text: 'foo' });
    assert.deepEqual(model.applyViewsFilterShortcut(base, 'status:deprecated', true), { origin: 'plugin', status: 'deprecated', text: 'foo' });
    assert.deepEqual(model.applyViewsFilterShortcut(base, 'unknown:x', true), base);

    // Hub catalog fetch always requests include_trashed=true so status:trashed|all resolves immediately.
    assert.match(readFileSync(resolve(VIEWS_UI, 'views_api.ts'), 'utf8'), /listClasses\(\{\s*includeTrashed:\s*true/);
  });

  it('12. M3: cycle-checks follows_selection + link_bindings, propagates selection/params, previews migrations, and blocks offline approveStagedClass', async () => {
    const src: ViewInstanceRecord = {
      ...mkInstance('vi_src', {}, {
        param_values: { channel: 'alpha' },
        filter_state: { status: 'blocked' },
        selection: {
          'human:owner': [{ id: 'task-42', field: 'owner', value: 'human:alice' }],
          'human:bob': [{ id: 'task-99', field: 'owner', value: 'human:bob' }],
        },
        link_bindings: [{ source_key: 'channel', target_instance: 'vi_dst', target_param: 'scope_channel' }],
      }),
    };
    const dst: ViewInstanceRecord = {
      ...mkInstance('vi_dst', {}, {
        param_values: { scope_channel: 'default', limit: 20 },
        link_bindings: [{ from_instance: 'vi_src', source_key: 'status', target_param: 'status_filter' }],
      }),
      follows_selection_of: 'vi_src',
    };
    assert.deepEqual(model.checkLinkCycles([src, dst]), { ok: true });
    const cycFollow = model.checkLinkCycles([src, dst], 'vi_src', src.instance.link_bindings, 'vi_dst');
    assert.equal(cycFollow.ok, false);
    if (!cycFollow.ok) assert.match(cycFollow.error, /E_VIEW_LINK_CYCLE/);
    const cycParam = model.checkLinkCycles([src, dst], 'vi_dst', [{ source_key: 'limit', target_instance: 'vi_src', target_param: 'x' }]);
    assert.equal(cycParam.ok, false);
    if (!cycParam.ok) assert.match(cycParam.error, /E_VIEW_LINK_CYCLE/);
    const cycSelf = model.checkLinkCycles([src], 'vi_src', [], 'vi_src');
    assert.equal(cycSelf.ok, false);

    const linkedOwner = model.resolveLinkedInstanceState(dst, [src, dst], 'human:owner');
    assert.equal(linkedOwner.paramValues['scope_channel'], 'alpha');
    assert.equal(linkedOwner.paramValues['status_filter'], 'blocked');
    assert.equal(linkedOwner.filterState['selected_id'], 'task-42');
    assert.equal(linkedOwner.filterState['owner'], 'human:alice');
    assert.deepEqual(linkedOwner.linkedFrom, ['vi_src']);
    const linkedBob = model.resolveLinkedInstanceState(dst, [src, dst], 'human:bob');
    assert.equal(linkedBob.filterState['selected_id'], 'task-99');
    assert.equal(linkedBob.filterState['owner'], 'human:bob');

    const migrated = model.previewParamMigrations(
      { q: 'bugs', tier: 'p0', legacy: 'drop-me' },
      [
        { from_version: 1, to_version: 2, op: 'rename', param: 'q', to_param: 'query' },
        { from_version: 1, to_version: 2, op: 'set_default', param: 'limit', default_value: 50 },
        { from_version: 1, to_version: 2, op: 'drop', param: 'legacy' },
        { from_version: 1, to_version: 2, op: 'map_value', param: 'tier', value_map: { p0: 'critical' } },
      ],
      1,
      2,
    );
    assert.deepEqual(migrated, { query: 'bugs', limit: 50, tier: 'critical' });
    assert.deepEqual(
      model.diffCapabilityManifests({ capabilities: ['ui.read', 'state.read'] }, { capabilities: ['ui.read', 'state.write:tasks'] }),
      { added: ['state.write:tasks'], removed: ['state.read'] },
    );

    let calls = 0;
    const fakeClient: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1',
      resolveUrl: (u) => u,
      fetch: async () => { calls++; throw new Error('offline must not fetch'); },
      json: async () => { calls++; throw new Error('offline must not fetch'); },
    };
    const offApi = api.createViewsApi(fakeClient, () => 'default', () => true);
    await assert.rejects(
      () => offApi.approveStagedClass({ class_id: 'vc_ops', staged_version: 2 }, new AbortController().signal),
      /E_OFFLINE_ONE_WAY/,
    );
    assert.equal(calls, 0);
    assert.equal(api.isViewsRelevantDelta({
      kind: 'delta',
      seq: 5,
      ops: [{ kind: 'put_edge', edge: { src: 'vc_ops', dst: 'node:cron_trigger:default:sync', kind: 'owns_trigger', actor: 'human:owner', createdAt: 1 } }],
    } as never), true);
  });

  it('13. enforces exclusive icon-only or label-only buttons (with aria-label + title), RTL icon flip, and compact CSS', async () => {
    const dom = await import('../views_dom.ts');
    interface FakeEl {
      tagName: string;
      className: string;
      textContent: string;
      dataset: Record<string, string>;
      attrs: Map<string, string>;
      children: FakeEl[];
      setAttribute(k: string, v: string): void;
      getAttribute(k: string): string | null;
      hasAttribute(k: string): boolean;
      removeAttribute(k: string): void;
      toggleAttribute(k: string, force?: boolean): boolean;
      appendChild(c: FakeEl): FakeEl;
      addEventListener(type: string, fn: () => void): void;
    }
    const mkFake = (tag: string): FakeEl => {
      const attrs = new Map<string, string>();
      const children: FakeEl[] = [];
      return {
        tagName: tag.toUpperCase(),
        className: '',
        textContent: '',
        dataset: {},
        attrs,
        children,
        setAttribute: (k, v) => { attrs.set(k, v); },
        getAttribute: (k) => attrs.get(k) ?? null,
        hasAttribute: (k) => attrs.has(k),
        removeAttribute: (k) => { attrs.delete(k); },
        toggleAttribute: (k, force) => {
          const on = force ?? !attrs.has(k);
          if (on) attrs.set(k, ''); else attrs.delete(k);
          return on;
        },
        appendChild: (c) => { children.push(c); return c; },
        addEventListener: () => {},
      };
    };
    const fakeDoc = {
      createElement: (tag: string) => mkFake(tag),
      createElementNS: (_ns: string, tag: string) => mkFake(tag),
    } as unknown as Document;

    // Icon-only button: sets icon-only, aria-label, default title, and never appends a text label.
    const ico = dom.mkButton(fakeDoc, '', {
      icon: 'plus',
      ariaLabel: 'New view',
      action: 'new-class',
      onAction: () => {},
    } as never) as unknown as FakeEl;
    assert.equal(ico.hasAttribute('icon-only'), true, 'icon button must set icon-only');
    assert.equal(ico.getAttribute('aria-label'), 'New view');
    assert.equal(ico.getAttribute('title'), 'New view', 'icon button must default title to aria-label');
    assert.deepEqual(ico.children.map((c) => c.tagName), ['SVG']);

    // Even if a non-empty label slips past types at runtime, mkButton never pairs icon + visible label.
    const forced = dom.mkButton(fakeDoc, 'Open' as never, {
      icon: 'arrow-right',
      ariaLabel: 'Open view',
      title: 'Custom tip',
      onAction: () => {},
    } as never) as unknown as FakeEl;
    assert.equal(forced.hasAttribute('icon-only'), true, 'icon button with stray label stays icon-only');
    assert.equal(forced.getAttribute('title'), 'Custom tip');
    assert.deepEqual(forced.children.map((c) => c.tagName), ['SVG'], 'mkButton must never render icon + text span');
    assert.equal(forced.children[0]?.hasAttribute('data-flip-rtl'), true, 'directional arrow-right must mark data-flip-rtl');
    assert.equal(ico.children[0]?.hasAttribute('data-flip-rtl'), false, 'symmetric plus must not mark data-flip-rtl');

    // Label-only button: renders strictly a text span with no icon-only attribute or SVG.
    const lbl = dom.mkButton(fakeDoc, 'Restore', { action: 'restore-class', onAction: () => {} }) as unknown as FakeEl;
    assert.equal(lbl.hasAttribute('icon-only'), false);
    assert.deepEqual(lbl.children.map((c) => [c.tagName, c.textContent]), [['SPAN', 'Restore']]);

    // Static scan of every production mkButton(...) call across packages/views/ui/*.ts.
    const combos: string[] = [];
    const missingAria: string[] = [];
    for (const f of readdirSync(VIEWS_UI).filter((n) => n.endsWith('.ts')).sort()) {
      const src = readFileSync(resolve(VIEWS_UI, f), 'utf8');
      for (const m of src.matchAll(/\bmkButton\(\s*doc\s*,\s*([^,]+?)\s*,\s*\{/g)) {
        const labelExpr = (m[1] ?? '').trim();
        const start = (m.index ?? 0) + m[0].length;
        let depth = 1;
        let i = start;
        let topOpts = '';
        while (i < src.length && depth > 0) {
          const ch = src[i]!;
          if (ch === '{') depth++;
          else if (ch === '}') depth--;
          if (depth === 1 && ch !== '{' && ch !== '}') topOpts += ch;
          i++;
        }
        const hasIcon = /(?:^|,)\s*icon\s*(?::|,)/.test(topOpts);
        if (!hasIcon) continue;
        const line = src.slice(0, m.index ?? 0).split('\n').length;
        if (labelExpr !== "''" && labelExpr !== '""') combos.push(`${f}:${line} (${labelExpr})`);
        if (!/(?:^|,)\s*ariaLabel\s*(?::|,)/.test(topOpts)) missingAria.push(`${f}:${line}`);
      }
    }
    assert.deepEqual(combos, [], `icon+word mkButton calls forbidden: ${combos.join(', ')}`);
    assert.deepEqual(missingAria, [], `icon-only mkButton calls missing ariaLabel: ${missingAria.join(', ')}`);

    const css = readFileSync(resolve(VIEWS_UI, 'views.css'), 'utf8');
    assert.doesNotMatch(css, /min-block-size:\s*180px/, 'dashboard tiles must drop bulky 180px floor');
    assert.doesNotMatch(css, /\.vw-scroll\s*\{[^}]*overflow-x:\s*clip/, '.vw-scroll must use overflow-x: hidden');
    if (/background-clip:\s*padding-box/.test(css)) {
      assert.match(css, /@media\s*\(\s*forced-colors:\s*none\s*\)/, 'padding-box hit rings must gate on forced-colors: none');
    }
    assert.match(css, /data-flip-rtl/, 'views.css must mirror directional icons in RTL');
  });
  it('15. task-392: collects compiled filter_bar select defaults excluding sort and non-param selects', () => {
    const doc = {
      schemaVersion: 1,
      id: 'd-fb',
      title: 'Filtered',
      root: {
        id: 'fb',
        tag: 'imp-toolbar',
        children: [
          { id: 'fb-search', tag: 'imp-filter-box', bind: { scope: 'param', key: 'q', default: '' } },
          { id: 'fb-filter-0', tag: 'imp-select', bind: { scope: 'param', key: 'status', default: 'all' } },
          { id: 'fb-filter-1', tag: 'imp-select', bind: { scope: 'param', key: 'owner' } },
          { id: 'fb-sort', tag: 'imp-select', bind: { scope: 'param', key: 'sort', default: 'newest' } },
          { id: 'form-filter-0', tag: 'imp-select', bind: { scope: 'form', key: 'role', default: 'worker' } },
        ],
      },
      nodes: [
        { id: 'fb2-filter-2', tag: 'imp-select', bind: { scope: 'param', key: 'tier', default: 'p1' } },
      ],
    } as unknown as UiDocument;
    const defs = model.collectDocFilterSelectDefaults(doc);
    assert.deepEqual([...defs.entries()], [
      ['fb-filter-0', 'all'],
      ['fb-filter-1', ''],
      ['fb2-filter-2', 'p1'],
    ]);
  });

  it('16. task-395: sweeps deleted-view ephemeral keys with exact boundaries, preserves drafts, and refreshes pages on SSE', async () => {
    const [stateMod, mountMod] = await Promise.all([
      import('@imp/core/state'),
      import('@imp/core/mount'),
    ]);
    assert.equal(model.formatCrossAppImpact(undefined), 'None');
    assert.equal(
      model.formatCrossAppImpact({
        tagged_node_count: 3,
        tag_attachment_count: 5,
        affected_tags: ['view:ops', 'view:slug:ops'],
        sibling_link_count: 2,
        overlay_instance_ref_count: 1,
      }),
      '3 tagged nodes (view:ops, view:slug:ops) · 2 sibling links · 1 overlay ref',
    );

    const saved = new Map<string, unknown>();
    const rootState = stateMod.createState({
      storeId: 'default',
      transport: {
        read: async () => ({ kind: 'sync_meta', storeUid: 'u1', asOfSeq: 1, schemaVersion: 1, eventsFloorSeq: 0 }),
        commit: async () => { throw new Error('unused'); },
        probeOp: async () => ({ status: 'missing' }),
        connect: (_c, onEv) => { onEv({ kind: 'status', state: 'live' }); },
      } as never,
      storage: {
        load: async () => null,
        saveCheckpoint: async () => {},
        saveOutbox: async () => {},
        loadOutbox: async () => [],
        getBlob: async () => null,
        saveLocal: async (k: string, v: unknown) => { if (v === undefined) saved.delete(k); else saved.set(k, v); },
        clearRemoteCache: async () => {},
        purge: async () => { saved.clear(); },
        close: () => {},
      } as never,
      channelFactory: null,
    });
    await rootState.ready;
    const guardedHost = mountMod.guardState(
      rootState as unknown as UiState,
      () => ({ capabilities: ['ui.read', 'state.read:views', 'state.write:views'] }),
      'widget:views.host',
      (c) => { throw new Error(c); },
    );
    const tainted = mountMod.guardState(
      rootState as unknown as UiState,
      () => ({ capabilities: ['ui.read'], tainted: true }),
      'widget:tainted',
      (c) => { throw new Error(c); },
    );
    assert.throws(() => tainted.clearLocalPrefix?.('persisted', 'block:x:'), /E_TAINT_BLOCKED/);
    assert.throws(() => guardedHost.clearLocalPrefix?.('persisted', '__proto__'), /E_PROTO_KEY/);

    // Seed owned keys (root + widget-namespaced), lookalike sibling keys, and unsent drafts.
    const mustClearOnPurge = [
      'view:vc_ops:sort',
      'block:views.ops:tab',
      'widget:views.ops:tab',
      'views:page_defaults:vc_ops',
      'views:page-defaults:vc_ops',
      'views:page-defaults:vc_ops:sub',
      'views:page_defaults:ops',
      'views:page-defaults:ops',
      'views:page_defaults:views.ops',
      'views:page-defaults:views.ops',
      'widget:views.host:views:page_defaults:vc_ops',
      'widget:views.catalog:views:page_defaults:vc_ops',
      'widget:views.page:view:vc_ops:filter',
    ];
    const mustClearOnCascade = ['block:vi_ops1:scroll', 'widget:views.dashboard:block:vi_ops1:open'];
    const mustKeep = [
      'view:vc_ops-2:sort',
      'view:vc_ops_2:sort',
      'block:views.ops-2:tab',
      'widget:views.ops-2:tab',
      'block:vi_ops10:scroll',
      'views:page_defaults:vc_ops-2',
      'views:page_defaults:vc_ops_2',
      'views:page-defaults:ops-2',
      'views:page_defaults:views.ops-2',
      'widget:views.host:views:page_defaults:vc_ops-2',
      'views:catalog:sections',
      'widget:views.catalog:views:catalog:sections',
      'workbench.drafts.v1',
      'omni:draft:main',
    ];
    for (const k of [...mustClearOnPurge, ...mustClearOnCascade, ...mustKeep]) {
      rootState.local('persisted', k, null).value = { k };
    }
    rootState.local('transient', 'view:vc_ops:hover', null).value = 'yes';
    rootState.local('persisted', 'block:vi_solo:col', null).value = 'asc';

    const pages = new Map<string, { payload: unknown }>();
    pages.set('snap:views_catalog', {
      payload: {
        v: 2,
        saved_at_ms: Date.now(),
        classes: [mkClass({ slug: 'ops' }, 1)],
        instances: [],
        rendered: {
          'c:vc_ops:1:aaaa:widget': { markdown: '# ops' },
          'c:vc_ops-2:1:bbbb:widget': { markdown: '# ops-2' },
          'i:vi_ops1:1:widget': { markdown: '# i1' },
        },
        details: { vc_ops: { record: mkClass({ slug: 'ops' }, 1) }, 'vc_ops-2': { record: mkClass({ slug: 'ops-2' }, 1) } },
      },
    });
    const cache: ViewsOfflineCacheLike = {
      peekPage: <T>(k: string) => (pages.get(k) as { payload: T } | undefined) ?? null,
      getPage: async <T>(k: string) => (pages.get(k) as { payload: T } | undefined) ?? null,
      putPage: async (inp) => { pages.set(inp.key, { payload: inp.payload }); return true; },
    };
    const client: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unused'); },
      json: async <T>(u: string): Promise<T> => (u.includes('/classes') ? { classes: [], truncated: false } : { instances: [], truncated: false }) as T,
    };
    const fakeDoc = { visibilityState: 'visible', defaultView: { navigator: { onLine: true }, addEventListener() {}, removeEventListener() {} }, addEventListener() {}, removeEventListener() {} } as unknown as Document;
    let deltaCb: ((ev: unknown) => void) | null = null;
    let refreshCount = 0;
    const ac = new AbortController();
    const hub = api.acquireViewsHub(fakeDoc, guardedHost as unknown as UiState, {
      client,
      state: rootState as unknown as UiState,
      offlineCache: cache,
      refreshPages: async () => { refreshCount += 1; },
      subscribeStoreDelta: ((fn: (ev: unknown) => void) => { deltaCb = fn; return () => { deltaCb = null; }; }) as never,
    } as never, ac.signal);
    hub.setCreateDraft('unsent new view prompt');

    // Reversible trash: refreshes pages, evicts caches, wipes cascaded instance keys, keeps class keys for restore.
    deltaCb?.({
      kind: 'delta', txSeq: 1, lastSeq: 1,
      ops: [{ kind: 'emit_event', eventKind: 'view.class.deleted', target: 'vc_ops', payload: { class_id: 'vc_ops', slug: 'ops', lifecycle: 'trashed', cascaded_instance_ids: ['vi_ops1'] } }],
    });
    assert.equal(refreshCount, 1);
    assert.equal(hub.getCachedDetail('vc_ops'), undefined);
    assert.ok(hub.getCachedDetail('vc_ops-2'));
    assert.equal(hub.getCachedRender('c:vc_ops:1:aaaa:widget'), undefined);
    assert.equal(hub.getCachedRender('i:vi_ops1:1:widget'), undefined);
    assert.ok(hub.getCachedRender('c:vc_ops-2:1:bbbb:widget'));
    for (const k of mustClearOnCascade) assert.equal(rootState.local('persisted', k, null).peek(), null, k);
    for (const k of mustClearOnPurge) assert.deepEqual(rootState.local('persisted', k, null).peek(), { k }, `kept during trash: ${k}`);

    // Permanent delete: wipes all class keys (root + widget-namespaced + transient), keeps lookalikes & drafts.
    deltaCb?.({
      kind: 'delta', txSeq: 2, lastSeq: 2,
      ops: [{ kind: 'emit_event', eventKind: 'view.class.deleted', target: 'vc_ops', payload: { class_id: 'vc_ops', slug: 'ops', lifecycle: 'deleted' } }],
    });
    assert.equal(refreshCount, 2);
    for (const k of mustClearOnPurge) {
      assert.equal(rootState.local('persisted', k, null).peek(), null, `cleared: ${k}`);
      assert.equal(saved.has(k), false, `deleted from storage: ${k}`);
    }
    assert.equal(rootState.local('transient', 'view:vc_ops:hover', null).peek(), null);
    for (const k of mustKeep) assert.deepEqual(rootState.local('persisted', k, null).peek(), { k }, `preserved: ${k}`);
    assert.equal(hub.getCreateDraft(), 'unsent new view prompt');

    // soft_closed keeps block:vi_solo:*, closed wipes it; both refresh pages.
    deltaCb?.({
      kind: 'delta', txSeq: 3, lastSeq: 3,
      ops: [{ kind: 'emit_event', eventKind: 'view.instance.deleted', target: 'vi_solo', payload: { instance_id: 'vi_solo', lifecycle: 'soft_closed' } }],
    });
    assert.equal(refreshCount, 3);
    assert.equal(rootState.local('persisted', 'block:vi_solo:col', null).peek(), 'asc');
    deltaCb?.({
      kind: 'delta', txSeq: 4, lastSeq: 4,
      ops: [{ kind: 'emit_event', eventKind: 'view.instance.deleted', target: 'vi_solo', payload: { instance_id: 'vi_solo', lifecycle: 'closed' } }],
    });
    assert.equal(refreshCount, 4);
    assert.equal(rootState.local('persisted', 'block:vi_solo:col', null).peek(), null);

    // Other-store delta is ignored.
    rootState.local('persisted', 'block:vi_other:x', null).value = 1;
    deltaCb?.({
      kind: 'delta', storeId: 'other', txSeq: 5, lastSeq: 5,
      ops: [{ kind: 'emit_event', eventKind: 'view.instance.deleted', target: 'vi_other', payload: { instance_id: 'vi_other', lifecycle: 'closed' } }],
    });
    assert.equal(refreshCount, 4);
    assert.equal(rootState.local('persisted', 'block:vi_other:x', null).peek(), 1);

    // Creating a surface="page" instance refreshes dynamic pages; grid creation does not.
    deltaCb?.({
      kind: 'delta', txSeq: 6, lastSeq: 6,
      ops: [{ kind: 'emit_event', eventKind: 'view.instance.created', target: 'vi_grid', payload: { instance_id: 'vi_grid', surface: 'grid' } }],
    });
    assert.equal(refreshCount, 4);
    deltaCb?.({
      kind: 'delta', txSeq: 7, lastSeq: 7,
      ops: [{ kind: 'emit_event', eventKind: 'view.instance.created', target: 'vi_pg', payload: { instance_id: 'vi_pg', surface: 'page', page_slug: 'v_pg' } }],
    });
    assert.equal(refreshCount, 5);

    ac.abort();
    rootState.dispose();
  });

  it('17. task-fw-6df5f4cd36d64514: drops catalog row +, restores New View focus without stacking, and runs addDashboardInstance with 0ms overlay, dedup, Undo & rollback', async () => {
    const [dialogs, hostMod, catMod, doors] = await Promise.all([
      import('../views_dialogs.ts'),
      import('../views_host.ts'),
      import('../views_catalog.ts'),
      import('@imp/core/doors'),
    ]);

    // Catalog omits per-row add-instance; bare plus is reserved strictly for New view (new-class).
    const catSrc = readFileSync(resolve(VIEWS_UI, 'views_catalog.ts'), 'utf8');
    const dashSrc = readFileSync(resolve(VIEWS_UI, 'views_dashboard.ts'), 'utf8');
    const hostSrc = readFileSync(resolve(VIEWS_UI, 'views_host.ts'), 'utf8');
    assert.doesNotMatch(catSrc, /add-instance/, 'views_catalog.ts must remove per-row add-instance');
    assert.doesNotMatch(dashSrc, /icon:\s*['"]plus['"]|['"]Add tile['"]|['"]Add view['"]/, 'dashboard must use explicit Add to dashboard label');
    assert.doesNotMatch(hostSrc, /icon:\s*['"]plus['"]|['"]Add tile['"]|['"]Add view['"]/, 'host must use explicit Add to dashboard label');
    assert.equal((catSrc.match(/icon:\s*['"]plus['"]/g) ?? []).length, 2, 'only topbar + standalone new-class use plus icon');
    assert.ok(dashSrc.includes("'Add to dashboard'") && hostSrc.includes("'Add to dashboard'"));

    // Pending-instance predicate matches only optimistic node_version=0 constructing records.
    const isPending = (model as Record<string, unknown>)['isPendingInstance'] as ((r: ViewInstanceRecord) => boolean) | undefined;
    assert.equal(typeof isPending, 'function', 'views_model must export isPendingInstance');
    assert.equal(isPending!(mkInstance('vi_p', {}, { lifecycle: 'constructing' }, 0)), true);
    assert.equal(isPending!(mkInstance('vi_p', {}, { lifecycle: 'constructing' }, 1)), false);
    assert.equal(isPending!(mkInstance('vi_p', {}, { lifecycle: 'active' }, 0)), false);
    assert.equal(isPending!(mkInstance('vi_p', {}, { lifecycle: 'active' }, 1)), false);

    // addDashboardInstance: 0ms overlay, IDB cleanliness, dedup, order, Undo, 400/403/409/500/401 rollback, scope wipe.
    const addDash = (dialogs as Record<string, unknown>)['addDashboardInstance'] as (opts: Record<string, unknown>) => Promise<ViewInstanceRecord | null>;
    assert.equal(typeof addDash, 'function', 'views_dialogs must export addDashboardInstance');

    const gridCls = mkClass({
      id: 'vc_grid', slug: 'grid', title: 'Grid Card',
      supported_surfaces: ['grid', 'pane'],
      params_schema: { scope: { type: 'string', default: 'all' }, note: { type: 'string' } },
    });
    const pageOnlyCls = mkClass({
      id: 'vc_page_only', slug: 'page-only', title: 'Page Only',
      supported_surfaces: ['page', 'pane'],
    });
    const existing = mkInstance('vi_gap', { workbench_id: 'ops', order: 11 }, { class_id: 'vc_grid' }, 1);
    let serverInsts: ViewInstanceRecord[] = [existing];
    let listGets = 0;
    const createCalls: Array<{ body: Record<string, unknown>; resolve: (v: unknown) => void; reject: (e: unknown) => void }> = [];
    const deleteCalls: Array<{ url: string; body: Record<string, unknown> }> = [];
    const presenceCalls: unknown[] = [];
    const client: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unexpected'); },
      json: async <T>(url: string, init?: { method?: string; body?: unknown }): Promise<T> => {
        const method = init?.method ?? 'GET';
        const parsed = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : (init?.body ?? {}) as Record<string, unknown>;
        if (method === 'GET' && url.includes('/api/views/classes')) return { classes: [gridCls, pageOnlyCls], truncated: false } as T;
        if (method === 'GET' && url.includes('/api/views/instances')) { listGets++; return { instances: serverInsts, truncated: false } as T; }
        if (method === 'POST' && url.includes('/api/views/triggers/presence')) { presenceCalls.push(parsed); return { ok: true } as T; }
        if (method === 'POST' && /\/api\/views\/instances\/[^/]+\/delete/.test(url)) {
          deleteCalls.push({ url, body: parsed });
          const id = String(parsed['instance_id']);
          const closed = mkInstance(id, { workbench_id: 'ops', order: 12 }, { class_id: 'vc_grid', lifecycle: 'soft_closed' }, 2);
          serverInsts = serverInsts.map((r) => (r.instance.id === id ? closed : r));
          return { record: closed } as T;
        }
        if (method === 'POST' && url.includes('/api/views/instances')) {
          return await new Promise<T>((res, rej) => createCalls.push({ body: parsed, resolve: res as (v: unknown) => void, reject: rej }));
        }
        return { ok: true } as T;
      },
    };
    const stored = new Map<string, { payload: Record<string, unknown> }>();
    const cache: ViewsOfflineCacheLike = {
      getPage: async <T>(k: string) => (stored.get(k) as { payload: T } | undefined) ?? null,
      putPage: async (inp) => { stored.set(inp.key, { payload: inp.payload as Record<string, unknown> }); return true; },
    };
    const syncSig = reactiveMod.signal({
      phase: 'live' as 'live' | 'offline' | 'paused_auth', storeId: 'proj-plus', lastSeq: 1,
      pendingCount: 0, conflictCount: 0, unknownCount: 0,
    });
    const fakeState = {
      sync: syncSig,
      local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb),
    } as unknown as UiState;
    const fakeDoc = {
      visibilityState: 'visible', defaultView: null, addEventListener() {}, removeEventListener() {},
    } as unknown as Document;
    const ac = new AbortController();
    const hub = api.acquireViewsHub(fakeDoc, fakeState, { client, offlineCache: cache, getStoreId: () => 'proj-plus' }, ac.signal);
    await hub.refresh({ force: true });
    const cachedIds = (): string[] => {
      const p = stored.get(model.viewsSnapKey('proj-plus'))?.payload as { instances?: ViewInstanceRecord[] } | undefined;
      return (p?.instances ?? []).map((r) => r.instance.id);
    };

    // Non-grid and offline fail closed with 0 POSTs and 0 overlays.
    assert.equal(await addDash({ doc: fakeDoc, hub, cls: pageOnlyCls, workbenchId: 'ops', signal: ac.signal }), null);
    assert.equal(createCalls.length, 0);
    assert.equal(hub.snapshot.peek().instances.length, 1);
    syncSig.value = { ...syncSig.peek(), phase: 'offline' };
    assert.equal(await addDash({ doc: fakeDoc, hub, cls: gridCls, workbenchId: 'ops', signal: ac.signal }), null);
    assert.equal(createCalls.length, 0);
    assert.equal(hub.snapshot.peek().instances.length, 1);
    syncSig.value = { ...syncSig.peek(), phase: 'live' };

    // 0ms overlay + single-flight dedup + non-contiguous order + commit + Undo.
    const createdIds: string[] = [];
    const undoneIds: string[] = [];
    const undoBefore = doors.defaultUndoStack.humanEntries().length;
    const ovRev0 = hub.overlayRev.peek();
    assert.equal(ovRev0, 0, 'refresh must not bump overlayRev');
    const p1 = addDash({
      doc: fakeDoc, hub, cls: gridCls, workbenchId: 'ops', signal: ac.signal,
      onCreated: (r: ViewInstanceRecord) => createdIds.push(r.instance.id),
      onUndone: (r: ViewInstanceRecord) => undoneIds.push(r.instance.id),
    });
    const pDup = addDash({ doc: fakeDoc, hub, cls: gridCls, workbenchId: 'ops', signal: ac.signal });
    assert.equal(await pDup, null, 'concurrent add for same workbench+view deduplicates');
    assert.equal(createCalls.length, 1);
    assert.deepEqual(createCalls[0]!.body, { class_id: 'vc_grid', workbench_id: 'ops', surface: 'grid', order: 12 });
    const mid = hub.snapshot.peek().instances;
    assert.equal(mid.length, 2, 'pending instance projected at 0ms');
    const pendRec = mid.find((r) => r.instance.id !== 'vi_gap')!;
    assert.equal(isPending!(pendRec), true);
    assert.deepEqual(pendRec.instance.param_values, { scope: 'all' });
    assert.deepEqual(cachedIds(), ['vi_gap'], 'pending overlay must not persist into IDB');
    assert.equal(hub.overlayRev.peek(), ovRev0 + 1, 'overlay apply bumps overlayRev for P0 flush');

    const committed = mkInstance('vi_real_1', { workbench_id: 'ops', order: 12 }, { class_id: 'vc_grid', param_values: { scope: 'all' } }, 1);
    serverInsts = [existing, committed];
    createCalls.shift()!.resolve(committed);
    assert.equal((await p1)?.instance.id, 'vi_real_1');
    assert.equal(hub.overlayRev.peek(), ovRev0 + 2, 'overlay commit bumps overlayRev for P0 flush');
    assert.deepEqual(hub.snapshot.peek().instances.map((r) => r.instance.id), ['vi_gap', 'vi_real_1']);
    assert.deepEqual(cachedIds(), ['vi_gap', 'vi_real_1']);
    assert.deepEqual(createdIds, ['vi_real_1']);
    const entries = doors.defaultUndoStack.humanEntries();
    assert.equal(entries.length, undoBefore + 1);
    assert.equal(entries.at(-1)?.commandId, 'views.instance.create');
    await doors.defaultUndoStack.undo();
    assert.equal(deleteCalls.length, 1);
    assert.equal(deleteCalls[0]!.body['instance_id'], 'vi_real_1');
    assert.deepEqual(undoneIds, ['vi_real_1']);
    assert.deepEqual(hub.snapshot.peek().instances.filter(model.isLiveInstance).map((r) => r.instance.id), ['vi_gap']);

    // Rollback on 400, 403 (read-only), 409 (triggers refresh), 500, and 401.
    for (const status of [400, 403, 409, 500, 401]) {
      const getsBefore = listGets;
      const ovBefore = hub.overlayRev.peek();
      const undoN = doors.defaultUndoStack.humanEntries().length;
      let called = false;
      const pf = addDash({
        doc: fakeDoc, hub, cls: gridCls, workbenchId: 'ops', signal: ac.signal,
        onCreated: () => { called = true; },
      });
      assert.equal(hub.snapshot.peek().instances.filter(model.isLiveInstance).length, 2, `0ms overlay before ${status}`);
      const err = Object.assign(new Error(`fail ${status}`), { status });
      createCalls.shift()!.reject(err);
      assert.equal(await pf, null, `${status} returns null`);
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(called, false, `${status} must not invoke onCreated`);
      assert.equal(doors.defaultUndoStack.humanEntries().length, undoN, `${status} must not push undo`);
      assert.deepEqual(hub.snapshot.peek().instances.filter(model.isLiveInstance).map((r) => r.instance.id), ['vi_gap'], `${status} rolls back overlay`);
      assert.equal(cachedIds().some((id) => id.startsWith('vi_pending_')), false, `${status} keeps IDB clean`);
      assert.equal(hub.overlayRev.peek(), ovBefore + 2, `${status} bumps overlayRev on apply + rollback only`);
      if (status === 409) assert.ok(listGets > getsBefore, '409 conflict triggers refresh');
    }

    // Pending instance passed directly to createViewSurface skips trigger presence.
    const mkMiniDoc = () => {
      const listeners = new WeakMap<object, Map<string, Array<(e: unknown) => void>>>();
      let openEditor: Record<string, unknown> | null = null;
      const d: Record<string, unknown> = {
        visibilityState: 'visible', activeElement: null, defaultView: null,
        addEventListener() {}, removeEventListener() {},
        querySelector: (sel: string) => (sel.includes('views-editor-dialog') ? openEditor : null),
        querySelectorAll: () => [],
      };
      const mk = (tag: string, connected = false): Record<string, unknown> => {
        const attrs = new Map<string, string>();
        const kids: Array<Record<string, unknown>> = [];
        const ds: Record<string, string> = {};
        const n: Record<string, unknown> = {
          tagName: tag.toUpperCase(), className: '', textContent: '', value: '', hidden: false, open: false,
          parentNode: null, ownerDocument: d, dataset: ds, childNodes: kids, children: kids,
          isConnected: connected, focusCount: 0,
          get firstChild() { return kids[0] ?? null; },
          get nextSibling() {
            const p = n['parentNode'] as { childNodes: unknown[] } | null;
            if (!p) return null;
            const i = p.childNodes.indexOf(n);
            return i >= 0 ? (p.childNodes[i + 1] ?? null) : null;
          },
          setAttribute(k: string, v: string) { attrs.set(k, String(v)); },
          getAttribute(k: string) { return attrs.get(k) ?? null; },
          hasAttribute(k: string) { return attrs.has(k); },
          removeAttribute(k: string) { attrs.delete(k); },
          toggleAttribute(k: string, f?: boolean) { const on = f ?? !attrs.has(k); if (on) attrs.set(k, ''); else attrs.delete(k); return on; },
          insertBefore(c: Record<string, unknown>, ref: Record<string, unknown> | null) {
            const i = ref ? kids.indexOf(ref) : -1;
            if (i >= 0) kids.splice(i, 0, c); else kids.push(c);
            c['parentNode'] = n; return c;
          },
          appendChild(c: Record<string, unknown>) { return (n['insertBefore'] as (a: Record<string, unknown>, b: null) => unknown)(c, null); },
          append(...cs: Array<Record<string, unknown>>) { for (const c of cs) (n['appendChild'] as (a: Record<string, unknown>) => unknown)(c); },
          removeChild(c: Record<string, unknown>) { const i = kids.indexOf(c); if (i >= 0) { kids.splice(i, 1); c['parentNode'] = null; } return c; },
          remove() { (n['parentNode'] as { removeChild?: (a: Record<string, unknown>) => unknown } | null)?.removeChild?.(n); },
          focus() { n['focusCount'] = Number(n['focusCount']) + 1; d['activeElement'] = n; },
          contains(o: unknown) { return o === n; },
          closest: () => null,
          querySelector: () => null,
          querySelectorAll: () => [],
          addEventListener(t: string, fn: (e: unknown) => void) {
            let m = listeners.get(n); if (!m) listeners.set(n, (m = new Map()));
            const arr = m.get(t) ?? []; arr.push(fn); m.set(t, arr);
          },
          removeEventListener() {},
          dispatchEvent(ev: { type: string; target?: unknown }) {
            const arr = listeners.get(n)?.get(ev.type) ?? [];
            for (const fn of [...arr]) fn({ ...ev, target: ev.target ?? n });
            return true;
          },
        };
        return n;
      };
      const body = mk('body', true);
      d['body'] = body;
      d['createElement'] = (t: string) => mk(t);
      d['createElementNS'] = (_ns: string, t: string) => mk(t);
      return { d, body, mk, setOpenEditor: (el: Record<string, unknown> | null) => { openEditor = el; } };
    };
    const mini = mkMiniDoc();
    const mdCls = mkClass({ id: 'vc_md_p', slug: 'md-p', paradigm: 'imp.markdown@1', spec: { content: 'hi' } });
    const surf = hostMod.createViewSurface({ doc: mini.d as unknown as Document, hub, state: fakeState, scopeId: 't-pend' });
    surf.update({ cls: mdCls, instance: mkInstance('vi_pending_x', {}, { class_id: 'vc_md_p', lifecycle: 'constructing' }, 0), offline: false });
    await Promise.resolve();
    assert.equal(presenceCalls.length, 0, 'pending instance must not post trigger presence');
    surf.dispose();

    // openClassEditorDialog: restores focus to returnFocus on close, skips disabled/aborted, prevents duplicate stacking.
    const trigger = mini.mk('button', true);
    dialogs.openClassEditorDialog({
      doc: mini.d as unknown as Document, hub, signal: ac.signal,
      returnFocus: trigger as unknown as HTMLElement,
    } as Parameters<typeof dialogs.openClassEditorDialog>[0]);
    const dlg1 = (mini.body['childNodes'] as Array<Record<string, unknown>>).at(-1)!;
    assert.equal((dlg1['dataset'] as Record<string, string>)['part'], 'views-editor-dialog');
    mini.setOpenEditor(dlg1);
    const countBeforeDup = (mini.body['childNodes'] as unknown[]).length;
    dialogs.openClassEditorDialog({ doc: mini.d as unknown as Document, hub, signal: ac.signal });
    assert.equal((mini.body['childNodes'] as unknown[]).length, countBeforeDup, 'must not stack duplicate New View dialog');
    mini.setOpenEditor(null);
    (dlg1['dispatchEvent'] as (ev: { type: string; target?: unknown }) => boolean)({ type: 'imp-close', target: dlg1 });
    assert.equal(trigger['focusCount'], 1, 'closing New View restores focus to invoking trigger');

    const disTrigger = mini.mk('button', true);
    (disTrigger['setAttribute'] as (k: string, v: string) => void)('disabled', '');
    dialogs.openClassEditorDialog({
      doc: mini.d as unknown as Document, hub, signal: ac.signal,
      returnFocus: disTrigger as unknown as HTMLElement,
    } as Parameters<typeof dialogs.openClassEditorDialog>[0]);
    const dlg2 = (mini.body['childNodes'] as Array<Record<string, unknown>>).at(-1)!;
    (dlg2['dispatchEvent'] as (ev: { type: string; target?: unknown }) => boolean)({ type: 'imp-close', target: dlg2 });
    assert.equal(disTrigger['focusCount'], 0, 'must not focus disabled trigger');

    const abortTrigger = mini.mk('button', true);
    const dlgAc = new AbortController();
    dialogs.openClassEditorDialog({
      doc: mini.d as unknown as Document, hub, signal: dlgAc.signal,
      returnFocus: abortTrigger as unknown as HTMLElement,
    } as Parameters<typeof dialogs.openClassEditorDialog>[0]);
    dlgAc.abort();
    assert.equal(abortTrigger['focusCount'], 0, 'must not steal focus on parent abort');

    // createViewsTopbarSync forwards trigger to onCreate.
    let seenTrigger: unknown = null;
    let dispatchedActions: Array<Record<string, unknown>> = [];
    const wrap = mini.mk('section', true);
    wrap['closest'] = () => ({});
    wrap['dispatchEvent'] = (ev: CustomEvent<{ actions: Array<Record<string, unknown>> }>) => { dispatchedActions = ev.detail.actions; return true; };
    const tb = catMod.createViewsTopbarSync({
      wrap: wrap as unknown as HTMLElement,
      actionsEl: mini.mk('div') as unknown as HTMLElement,
      newBtn: mini.mk('button') as unknown as HTMLElement,
      refreshBtn: mini.mk('button') as unknown as HTMLElement,
      signal: ac.signal,
      onCreate: ((t?: HTMLElement) => { seenTrigger = t; }) as () => void,
      onRefresh: () => {},
    });
    tb.sync({ inViews: true, hideTrigger: false, offline: false, loading: false });
    const createAct = dispatchedActions.find((a) => a['id'] === 'new-class')!;
    (createAct['onActivate'] as (t: unknown) => void)(trigger);
    assert.equal(seenTrigger, trigger);

    // Scope switch (paused_auth) mid-flight drops stale commit, onCreated, and undo entry.
    let wipeCreated = false;
    const undoPreWipe = doors.defaultUndoStack.humanEntries().length;
    const pWipe = addDash({
      doc: fakeDoc, hub, cls: gridCls, workbenchId: 'ops', signal: ac.signal,
      onCreated: () => { wipeCreated = true; },
    });
    syncSig.value = { ...syncSig.peek(), phase: 'paused_auth' };
    createCalls.shift()!.resolve(mkInstance('vi_stale', { workbench_id: 'ops', order: 12 }, { class_id: 'vc_grid' }, 1));
    assert.equal(await pWipe, null);
    assert.equal(wipeCreated, false);
    assert.equal(hub.snapshot.peek().instances.length, 0);
    assert.equal(doors.defaultUndoStack.humanEntries().length, undoPreWipe);

    ac.abort();
  });

  it('18. collects authored *-filter select defaults from doc.params and projects declarative content idempotently', async () => {
    const doc = {
      schemaVersion: 1,
      id: 'd-rq',
      params: { relation: { default: 'all', url: true }, sort: { default: 'newest' } },
      root: {
        id: 'root',
        tag: 'imp-stack',
        children: [
          { id: 'scope-filter', tag: 'imp-select', bind: { scope: 'param', key: 'relation' } },
          { id: 'override-filter', tag: 'imp-select', bind: { scope: 'param', key: 'relation', default: 'incoming' } },
          { id: 'scope-sort', tag: 'imp-select', bind: { scope: 'param', key: 'sort' } },
          { id: 'form-filter', tag: 'imp-select', bind: { scope: 'form', key: 'relation' } },
        ],
      },
    } as unknown as UiDocument;
    assert.deepEqual([...model.collectDocFilterSelectDefaults(doc).entries()], [
      ['scope-filter', 'all'],
      ['override-filter', 'incoming'],
    ]);

    const hostMod = await import('../views_host.ts') as { syncDocContent?: (box: HTMLElement) => void };
    assert.equal(typeof hostMod.syncDocContent, 'function', 'views_host exports syncDocContent');

    class NodeEl {
      readonly tagName: string;
      readonly ownerDocument: { createElement: (t: string) => NodeEl };
      readonly attrs = new Map<string, string>();
      readonly children: NodeEl[] = [];
      parentElement: NodeEl | null = null;
      className = '';
      textContent = '';
      hidden = false;
      src = '';
      constructor(tag: string, od: { createElement: (t: string) => NodeEl }) { this.tagName = tag.toUpperCase(); this.ownerDocument = od; }
      get firstChild(): NodeEl | null { return this.children[0] ?? null; }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      appendChild(c: NodeEl): NodeEl { c.remove(); c.parentElement = this; this.children.push(c); return c; }
      insertBefore(c: NodeEl, ref: NodeEl | null): NodeEl {
        c.remove(); c.parentElement = this;
        const i = ref ? this.children.indexOf(ref) : -1;
        if (i >= 0) this.children.splice(i, 0, c); else this.children.push(c);
        return c;
      }
      remove(): void {
        if (!this.parentElement) return;
        const i = this.parentElement.children.indexOf(this);
        if (i >= 0) this.parentElement.children.splice(i, 1);
        this.parentElement = null;
      }
      querySelectorAll(sel: string): NodeEl[] {
        const parts = sel.split(',').map((s) => s.trim());
        const out: NodeEl[] = [];
        const walk = (n: NodeEl): void => {
          for (const c of n.children) {
            if (parts.some((p) => {
              const m = /^([a-z0-9-]+)(?:\[([a-z0-9-]+)\])?$/i.exec(p);
              return Boolean(m && c.tagName === m[1]!.toUpperCase() && (!m[2] || c.hasAttribute(m[2])));
            })) out.push(c);
            walk(c);
          }
        };
        walk(this);
        return out;
      }
    }
    const fdoc = { createElement: (t: string) => new NodeEl(t, fdoc) };
    const box = fdoc.createElement('div');
    const md = box.appendChild(fdoc.createElement('imp-markdown'));
    md.setAttribute('markdown', '[#1](https://example.com/1)');
    const badge = box.appendChild(fdoc.createElement('imp-badge'));
    badge.setAttribute('text', '0');
    const btn = box.appendChild(fdoc.createElement('imp-button'));
    btn.setAttribute('label', 'Refresh');
    const ov = btn.appendChild(fdoc.createElement('span'));
    ov.setAttribute('data-part', 'overlay');
    const callout = box.appendChild(fdoc.createElement('imp-callout'));
    callout.setAttribute('text', 'Synced now');
    const cBody = callout.appendChild(fdoc.createElement('div'));
    cBody.setAttribute('data-part', 'body');
    const list = box.appendChild(fdoc.createElement('imp-list'));
    list.setAttribute('empty-label', 'No matching rows');
    const row = list.appendChild(fdoc.createElement('imp-row'));
    row.setAttribute('badge', 'P1');
    row.hidden = true;

    hostMod.syncDocContent!(box as unknown as HTMLElement);
    hostMod.syncDocContent!(box as unknown as HTMLElement);
    assert.equal(md.src, '[#1](https://example.com/1)');
    assert.equal(badge.children.length, 1);
    assert.equal(badge.children[0]!.textContent, '0');
    assert.equal(btn.children.length, 2);
    assert.equal(btn.children[0]!.textContent, 'Refresh');
    assert.equal(btn.children[1], ov);
    assert.equal(cBody.children.length, 1);
    assert.equal(cBody.children[0]!.textContent, 'Synced now');
    assert.equal(row.children.length, 1);
    assert.equal(row.children[0]!.tagName, 'IMP-BADGE');
    assert.equal(row.children[0]!.textContent, 'P1');
    assert.equal(list.children.length, 2);
    assert.equal(list.children[1]!.textContent, 'No matching rows');

    // Update badge, remove row badge, and reveal row -> empty hint disappears.
    badge.setAttribute('text', '3');
    row.removeAttribute('badge');
    row.hidden = false;
    hostMod.syncDocContent!(box as unknown as HTMLElement);
    assert.equal(badge.children[0]!.textContent, '3');
    assert.equal(row.children.length, 0);
    assert.equal(list.children.length, 1);
  });

  it('19. classifies view nav drag/pin targets and enforces promotable, tainted, read-only, disabled & offline guards (task-411)', () => {
    const vm = model as unknown as Record<string, unknown>;
    const resolveTarget = vm['resolveViewNavTarget'] as (
      rec: ReturnType<typeof mkClass>,
      opts: {
        readonly promo: ReturnType<typeof mkInstance> | null;
        readonly pinned: ReadonlySet<string>;
        readonly known?: ReadonlySet<string> | null;
        readonly offline: boolean;
      },
    ) => {
      readonly kind: 'page' | 'promoted' | 'promote' | 'blocked';
      readonly pageId: string;
      readonly pinned: boolean;
      readonly draggable: boolean;
      readonly reason?: string;
    };
    assert.equal(typeof resolveTarget, 'function', 'resolveViewNavTarget exported');

    const known = new Set(['chat', 'diff', 'v_ops']);
    const pinned = new Set(['chat']);
    const pageSpec = (page_id: string, nav: 'primary' | 'actions' | 'none') => ({
      page_id, nav, nav_order: 20, default_priority: 100, mode: 'module' as const, layout: 'pane' as const,
      params: [], param_defaults: {}, filter_params: [], unwind_params: [], aliases: [], omnibox: true, focus: true,
    });

    // Built-in / plugin page-backed views (unpinned & pinned work offline; disabled/unknown blocked).
    const diffRec = { ...mkClass({ id: 'diff.diff', slug: 'diff', origin: 'plugin', ring: 'ring1b', paradigm: 'imp.module@1', page: pageSpec('diff', 'none') }), owner: 'plugin:diff' };
    assert.deepEqual(resolveTarget(diffRec, { promo: null, pinned, known, offline: false }), { kind: 'page', pageId: 'diff', pinned: false, draggable: true });
    assert.deepEqual(resolveTarget(diffRec, { promo: null, pinned, known, offline: true }), { kind: 'page', pageId: 'diff', pinned: false, draggable: true });
    const chatRec = { ...mkClass({ id: 'swarm.chat', slug: 'chat', origin: 'builtin', ring: 'ring1a', paradigm: 'imp.module@1', page: pageSpec('chat', 'primary') }), owner: 'plugin:swarm' };
    assert.deepEqual(resolveTarget(chatRec, { promo: null, pinned, known, offline: false }), { kind: 'page', pageId: 'chat', pinned: true, draggable: true });
    const offPlugin = { ...mkClass({ id: 'gone.gone', slug: 'gone', origin: 'plugin', ring: 'ring1b', paradigm: 'imp.module@1', page: pageSpec('gone', 'none') }), owner: 'plugin:gone' };
    assert.equal(resolveTarget(offPlugin, { promo: null, pinned, known, offline: false }).draggable, false);
    assert.equal(resolveTarget(offPlugin, { promo: null, pinned, known, offline: false }).reason, 'disabled');

    // Promoted v_<slug>: unpinned blocked offline; already-pinned reorderable offline.
    const userRec = mkClass({ id: 'vc_ops', slug: 'ops', origin: 'user', ring: 'ring3a', paradigm: 'imp.view@1', supported_surfaces: ['grid', 'page'] });
    const promo = mkInstance('vi_ops', { page_slug: 'v_ops', page_nav: 'none', order: 0 }, { class_id: 'vc_ops', surface: 'page' });
    assert.deepEqual(resolveTarget(userRec, { promo, pinned, known, offline: false }), { kind: 'promoted', pageId: 'v_ops', pinned: false, draggable: true });
    assert.deepEqual(resolveTarget(userRec, { promo, pinned, known, offline: true }), { kind: 'promoted', pageId: 'v_ops', pinned: false, draggable: false, reason: 'offline' });
    assert.deepEqual(resolveTarget(userRec, { promo, pinned: new Set(['chat', 'v_ops']), known, offline: true }), { kind: 'promoted', pageId: 'v_ops', pinned: true, draggable: true });

    // Unpromoted Store-backed user/declarative View Class.
    assert.deepEqual(resolveTarget(userRec, { promo: null, pinned, known, offline: false }), { kind: 'promote', pageId: 'v_ops', pinned: false, draggable: true });
    assert.deepEqual(resolveTarget(userRec, { promo: null, pinned, known, offline: true }), { kind: 'promote', pageId: 'v_ops', pinned: false, draggable: false, reason: 'offline' });
    const pageOnly = mkClass({ id: 'vc_pg', slug: 'pg', origin: 'user', ring: 'ring3a', paradigm: 'imp.markdown@1', supported_surfaces: ['page'] });
    assert.equal(resolveTarget(pageOnly, { promo: null, pinned, known, offline: false }).draggable, true);

    // Guards: non-page, tainted/Ring 3b, trashed, standalone module, and projected read-only (local:widgets / plugin).
    const gridOnly = mkClass({ id: 'vc_grid', slug: 'grid-only', supported_surfaces: ['grid', 'pane'] });
    assert.equal(resolveTarget(gridOnly, { promo: null, pinned, known, offline: false }).reason, 'unsupported_surface');
    const tainted = mkClass({ id: 'vc_repo', slug: 'repo', origin: 'workspace_repo', ring: 'ring3b', tainted: true, supported_surfaces: ['grid', 'page'] });
    assert.equal(resolveTarget(tainted, { promo: null, pinned, known, offline: false }).reason, 'tainted');
    assert.equal(resolveTarget(tainted, { promo, pinned, known, offline: false }).draggable, false);
    const trashed = mkClass({ id: 'vc_old', slug: 'old', lifecycle: 'trashed', supported_surfaces: ['page'] });
    assert.equal(resolveTarget(trashed, { promo: null, pinned, known, offline: false }).reason, 'lifecycle');
    const modBlk = { ...mkClass({ id: 'ext.blk', slug: 'blk', origin: 'plugin', ring: 'ring1b', paradigm: 'imp.module@1', supported_surfaces: ['page'] }), owner: 'plugin:ext' };
    assert.equal(resolveTarget(modBlk, { promo: null, pinned, known, offline: false }).draggable, false);
    const localWidget = { ...mkClass({ id: 'vc_local', slug: 'local', origin: 'user', ring: 'ring3a', supported_surfaces: ['grid', 'page'] }), owner: 'local:widgets' };
    assert.equal(resolveTarget(localWidget, { promo: null, pinned, known, offline: false }).reason, 'read_only');
    const pluginDecl = { ...mkClass({ id: 'flywheel.glance', slug: 'glance', origin: 'plugin', ring: 'ring1b', paradigm: 'imp.view@1', supported_surfaces: ['grid', 'page'] }), owner: 'plugin:flywheel' };
    assert.equal(resolveTarget(pluginDecl, { promo: null, pinned, known, offline: false }).reason, 'read_only');
  });

  it('20. task-358: bindDocSelection honors imp-list data-row-key and callWidgetAction forwards offline on two-way', async () => {
    const domMod = await import('../views_dom.ts');
    const listeners = new Map<string, (ev: unknown) => void>();
    const box = {
      ownerDocument: { activeElement: null },
      contains: () => true,
      querySelectorAll: () => [],
      addEventListener: (type: string, fn: (ev: unknown) => void) => { listeners.set(type, fn); },
    };
    const patches: unknown[] = [];
    const form = {
      src_attention: {
        default: [
          { subject: 'binding:a', meta: { key: 'k-a' }, title: 'Alpha', expected_revision: 'fp-a' },
          { id: 'row-2', subject: 'binding:b', meta: { key: 'k-b' }, title: 'Beta', expected_revision: 'fp-b' },
        ],
      },
    } as unknown as UiDocument['form'];
    const ac = new AbortController();
    domMod.bindDocSelection(box as unknown as HTMLElement, (p) => { patches.push(...p); }, () => form, ac.signal);
    const clickListRow = (nodeId: string, listRowKey: string | null, itemKey: string): void => {
      const listEl = {
        getAttribute: (k: string) => (k === 'data-node-id' ? nodeId : k === 'data-source' ? 'attention' : k === 'data-row-key' ? listRowKey : null),
      };
      const rowEl = {
        getAttribute: (k: string) => (k === 'data-row-key' ? itemKey : null),
        closest: (sel: string) => (sel === 'imp-list[data-select-as]' ? listEl : sel.includes('imp-row') ? rowEl : null),
      };
      listeners.get('click')!({ target: rowEl });
    };
    clickListRow('l1', 'subject', 'binding:a');
    clickListRow('l2', 'meta.key', 'k-b');
    clickListRow('l3', null, 'row-2');
    assert.deepEqual(patches, [
      { op: 'form.set', key: 'selected', value: { subject: 'binding:a', meta: { key: 'k-a' }, title: 'Alpha', expected_revision: 'fp-a' } },
      { op: 'form.set', key: 'selected', value: { id: 'row-2', subject: 'binding:b', meta: { key: 'k-b' }, title: 'Beta', expected_revision: 'fp-b' } },
      { op: 'form.set', key: 'selected', value: { id: 'row-2', subject: 'binding:b', meta: { key: 'k-b' }, title: 'Beta', expected_revision: 'fp-b' } },
    ]);

    const sent: Array<Record<string, unknown>> = [];
    const vapi = api.createViewsApi(
      { json: async (_u: string, init?: RequestInit) => { sent.push(JSON.parse(String(init?.body)) as Record<string, unknown>); return { ok: true }; } } as never,
      () => 'default',
      () => true,
    );
    await vapi.callWidgetAction(
      { clientOpId: 'op-off-tw', commandId: 'triage_accept', method: 'flywheel.triage.accept', args: { binding_id: 'b1', expected_revision: 'r1' }, door: 'two-way' },
      { classId: 'flywheel.flywheel' },
    );
    assert.equal(sent[0]?.['offline'], true);
    ac.abort();
  });

  it('21. groups catalog rows into Pinned (live nav order) and Unpinned (filterClasses order) and guards persisted section state', () => {
    const key = model.CATALOG_SECTIONS_KEY;
    const readSecs = model.readCatalogSections;
    const groupByPin = model.groupCatalogByPin;

    assert.equal(key, 'views:catalog:sections');

    // Default open; only strict boolean false collapses; malformed values reset to true.
    for (const bad of [undefined, null, false, true, 0, 'false', [], { pinned: 'false', unpinned: 0 }, { pinned: null, unpinned: {} }]) {
      assert.deepEqual(readSecs(bad), { pinned: true, unpinned: true });
    }
    assert.deepEqual(readSecs({ pinned: false }), { pinned: false, unpinned: true });
    assert.deepEqual(readSecs({ unpinned: false }), { pinned: true, unpinned: false });
    assert.deepEqual(readSecs({ pinned: false, unpinned: false, extra: 1 }), { pinned: false, unpinned: false });

    // Key stays outside deletedViewLocalTargets prefixes and exact keys.
    for (const target of [
      { classId: 'vc_ops', slug: 'ops', instanceIds: ['vi_1'] },
      { classId: 'vc_sections', slug: 'sections', instanceIds: ['vi_sections'] },
      { classId: 'vc_catalog', slug: 'catalog', instanceIds: ['vi_cat'] },
    ]) {
      const { prefixes, exact } = model.deletedViewLocalTargets(target);
      assert.equal(exact.includes(key), false, `exact hit for ${target.slug}`);
      assert.equal(prefixes.some((p) => key.startsWith(p)), false, `prefix hit for ${target.slug}`);
    }

    // Live nav order for Pinned (with stable filterClasses fallback for unlisted/duplicate IDs);
    // Unpinned preserves filterClasses order (including unpinned default-primary Views & non-pinnable rows).
    const mkPage = (id: string, pageId: string, title: string, nav: 'primary' | 'actions' | 'none', navOrder: number): ViewClassRecord => ({
      ...mkClass({
        id,
        slug: pageId,
        title,
        origin: 'builtin',
        ring: 'ring1a',
        paradigm: 'imp.module@1',
        page: { page_id: pageId, nav, nav_order: navOrder, default_priority: navOrder, layout: 'pane', widget: id },
      }),
      owner: 'plugin:test',
    });
    const userPinned = mkClass({ id: 'vc_ops', slug: 'ops', title: 'Ops', supported_surfaces: ['grid', 'page'] });
    const userUnpinned = mkClass({ id: 'vc_notes', slug: 'notes', title: 'Notes', supported_surfaces: ['grid', 'page'] });
    const gridOnly = mkClass({ id: 'vc_grid', slug: 'grid', title: 'Grid Only', supported_surfaces: ['grid'] });
    const filtered = model.filterClasses([
      userUnpinned,
      gridOnly,
      userPinned,
      mkPage('diff.diff', 'diff', 'Diff', 'none', 80),
      mkPage('workbench.settings', 'settings', 'Settings', 'actions', 90),
      mkPage('models.quota', 'quota', 'Quota', 'primary', 50),
      mkPage('views.views', 'views', 'Views', 'primary', 45),
      mkPage('swarm.agents', 'agents', 'Agents', 'primary', 40),
      mkPage('swarm.chat', 'chat', 'Chat', 'primary', 10),
    ], { q: '', origin: 'all', status: 'active' });

    const pinnedOrder = ['chat', 'quota', 'v_ops', 'agents', 'settings', 'diff'];
    const pinnedSet = new Set(pinnedOrder);
    const known = new Set(['chat', 'agents', 'views', 'quota', 'settings', 'diff']);
    const classified = filtered.map((rec) => {
      const t = model.resolveViewNavTarget(rec, { promo: null, pinned: pinnedSet, known, offline: false });
      return { id: rec.class.id, navPinned: t.pinned, navPageId: t.kind === 'blocked' ? '' : t.pageId };
    });
    const grouped = groupByPin(classified, pinnedOrder);
    assert.deepEqual(
      grouped.pinned.map((x) => x.id),
      ['swarm.chat', 'models.quota', 'vc_ops', 'swarm.agents', 'workbench.settings', 'diff.diff'],
    );
    assert.deepEqual(
      grouped.unpinned.map((x) => x.id),
      ['views.views', 'vc_grid', 'vc_notes'],
    );

    // Unlisted pinned entries fall back stably to input (filterClasses) order; duplicate nav IDs use first rank.
    const fallback = groupByPin([
      { id: 'a', navPinned: true, navPageId: 'v_a' },
      { id: 'b', navPinned: true, navPageId: 'v_b' },
      { id: 'c', navPinned: true, navPageId: 'v_c' },
      { id: 'd', navPinned: true, navPageId: 'v_d' },
    ], ['v_c', 'v_b', 'v_c']);
    assert.deepEqual(fallback.pinned.map((x) => x.id), ['c', 'b', 'a', 'd']);
    assert.deepEqual(fallback.unpinned, []);

    // Standalone (no pinnedOrder): preserves filterClasses order and partitions by navPinned.
    const solo = groupByPin([
      { id: 'p1', navPinned: false, navPageId: '' },
      { id: 'p2', navPinned: true, navPageId: 'v_alpha' },
      { id: 'p3', navPinned: false, navPageId: 'v_beta' },
      { id: 'p4', navPinned: true, navPageId: 'v_gamma' },
    ], null);
    assert.deepEqual(solo.pinned.map((x) => x.id), ['p2', 'p4']);
    assert.deepEqual(solo.unpinned.map((x) => x.id), ['p1', 'p3']);
    assert.deepEqual(groupByPin([], ['chat']), { pinned: [], unpinned: [] });
  });

  it('22. task-512: enables sticky headers on Catalog, Host/Inspector sections, open details, and scrollable declarative docs (skipping sticky="false")', async () => {
    const domMod = await import('../views_dom.ts');
    const catSrc = readFileSync(resolve(VIEWS_UI, 'views_catalog.ts'), 'utf8');
    const hostSrc = readFileSync(resolve(VIEWS_UI, 'views_host.ts'), 'utf8');
    const inspSrc = readFileSync(resolve(VIEWS_UI, 'views_inspector.ts'), 'utf8');
    const idxSrc = readFileSync(resolve(VIEWS_UI, 'index.ts'), 'utf8');
    const css = readFileSync(resolve(VIEWS_UI, 'views.css'), 'utf8');
    assert.doesNotMatch(idxSrc, /components\/section/, 'packages/views/ui/index.ts must stay untouched');
    assert.match(catSrc, /attachStickySections/);
    assert.match(catSrc, /setAttribute\('sticky',\s*''\)/);
    assert.match(catSrc, /closest\('\[data-imp-sticky-head\]'\)/, 'catalog row drag ignores stuck headers');
    assert.match(hostSrc, /attachStickySections/);
    assert.match(hostSrc, /enableDocStickySections/);
    assert.match(inspSrc, /impStickySection/);
    assert.match(css, /scroll-padding-block-start:\s*calc\(var\(--_sticky-base,\s*0px\)\s*\+\s*var\(--_sticky-stack-h,\s*0px\)/);
    assert.doesNotMatch(css, /data-imp-host='ios'/);
    assert.match(css, /forced-colors:\s*active/);

    // Verify mkDetails anchors collapse while sum still exposes its pre-collapse sticky inset (before setting impStickyCollapsed='true').
    let collapsedDuringRead: string | undefined;
    const scroller = {
      parentElement: null,
      clientTop: 0,
      scrollTop: 200,
      ownerDocument: null as unknown,
      getBoundingClientRect: () => ({ top: 0, bottom: 500, height: 500 }),
    };
    const toggleListeners: Array<() => void> = [];
    const fakeDoc = {
      documentElement: {},
      defaultView: {
        getComputedStyle: (node: Record<string, unknown>) => {
          if (node === scroller) return { overflowY: 'auto', getPropertyValue: () => '0px' };
          const ds = node['dataset'] as Record<string, string>;
          collapsedDuringRead = ds['impStickyCollapsed'];
          return { insetBlockStart: ds['impStickyCollapsed'] === 'true' ? 'auto' : '24px', top: 'auto', getPropertyValue: () => '' };
        },
      },
      createElement: (tag: string) => {
        const node: Record<string, unknown> = {
          tagName: tag.toUpperCase(),
          className: '',
          textContent: '',
          open: false,
          dataset: {} as Record<string, string>,
          parentElement: null,
          ownerDocument: null,
          addEventListener: (ev: string, fn: () => void) => { if (ev === 'toggle') toggleListeners.push(fn); },
          dispatchEvent: () => true,
          append: (...kids: Array<Record<string, unknown>>) => { for (const k of kids) k['parentElement'] = node; },
          closest: () => node['parentElement'],
          getBoundingClientRect: () => ({ top: -100, bottom: 400, height: 500 }),
        };
        node['ownerDocument'] = fakeDoc;
        return node;
      },
    };
    scroller.ownerDocument = fakeDoc;
    const det = domMod.mkDetails(fakeDoc as never, 'test-det', 'Test', true) as unknown as Record<string, unknown>;
    det['parentElement'] = scroller;
    det['open'] = false;
    for (const fn of toggleListeners) fn();
    assert.equal(collapsedDuringRead, 'false', 'anchorCollapsedStickyHeader must run before impStickyCollapsed flips to true');
    assert.equal(scroller.scrollTop, 76, 'collapse anchors scrollTop accounting for 24px iOS sticky inset');

    // Verify enableDocStickySections opts in mounted <imp-section>s while honoring sticky="false" and skipping non-sticky boxes.
    const mkFakeSec = (stickyAttr: string | null) => {
      const attrs = new Map<string, string>();
      if (stickyAttr !== null) attrs.set('sticky', stickyAttr);
      return {
        getAttribute: (k: string) => attrs.get(k) ?? null,
        hasAttribute: (k: string) => attrs.has(k),
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
        attrs,
      };
    };
    const sAuto = mkFakeSec(null);
    const sOptOut = mkFakeSec('false');
    const sAlready = mkFakeSec('');
    let dispatched = 0;
    const stickyBox = {
      dataset: { vwStickyDocs: 'true' },
      querySelectorAll: () => [sAuto, sOptOut, sAlready],
      dispatchEvent: () => { dispatched += 1; return true; },
    };
    domMod.enableDocStickySections(stickyBox as never);
    assert.equal(sAuto.attrs.get('sticky'), '');
    assert.equal(sOptOut.attrs.get('sticky'), 'false');
    assert.equal(sAlready.attrs.get('sticky'), '');
    assert.equal(dispatched, 1);

    const compactSec = mkFakeSec(null);
    domMod.enableDocStickySections({
      dataset: {},
      querySelectorAll: () => [compactSec],
      dispatchEvent: () => { dispatched += 1; return true; },
    } as never);
    assert.equal(compactSec.attrs.has('sticky'), false, 'compact/inline/glance boxes stay non-sticky');
  });

  it('23. Option B Direct-Store mode emits 0 /api/views/* or /api/ops/* calls across catalog, instances, outbox probe, frame minting, and 401/403/409 errors', async () => {
    const [clientMod, stateMod, frameMod, dsMod, shcMod, domMod] = await Promise.all([
      import('@imp/core/host/client'),
      import('@imp/core/state'),
      import('@imp/components/frame'),
      import('../../../../clients/web/shell/direct_store_transport.ts'),
      import('../../../../clients/web/shell/store_http_client.ts'),
      import('../views_dom.ts'),
    ]);
    type StoredNode = { id: string; tags: string[]; owner: string; body: Record<string, unknown>; version: number; updated_at: number };
    const nodes = new Map<string, StoredNode>();
    const edges: Array<{ src: string; dst: string; kind: string; created_at: number }> = [];
    const opsLog = new Map<string, { status: string; seq: number; hash: string; outcome: unknown }>();
    const seenPaths: string[] = [];
    let headSeq = 5;
    let forceStatus = 0;
    let releaseFirstCommit: (() => void) | null = null;
    const firstCommitGate = new Promise<void>((ok) => { releaseFirstCommit = ok; });
    let holdFirstCommit = true;
    let dropNextUpdateAck = false;

    const c1 = mkClass({ id: 'vc_zeta', slug: 'zeta', title: 'Zeta' });
    const c2 = mkClass({
      id: 'vc_alpha',
      slug: 'alpha',
      title: 'Alpha',
      paradigm: 'imp.view@1',
      spec: {
        v: 1,
        id: 'alpha',
        title: 'Alpha View',
        layout: 'stack',
        sources: { tasks: { read: { Nodes: { tags: ['task'], limit: 10 } } } },
        atoms: [{ id: 'a1', kind: 'list', source: 'tasks' }],
      },
    });
    const cFrame = mkClass({
      id: 'vc_frame-demo',
      slug: 'frame-demo',
      title: 'Frame Demo',
      paradigm: 'imp.frame@1',
      supported_surfaces: ['pane', 'grid'],
      spec: { title: 'Frame Demo', protocol: 'imp', module_ts: 'export default function(){}' },
    });
    for (const c of [c1, c2, cFrame]) {
      nodes.set(c.class.id, {
        id: c.class.id,
        tags: ['view_class', `view:slug:${c.class.slug}`, 'status:active'],
        owner: 'human:owner',
        body: c.class as unknown as Record<string, unknown>,
        version: 1,
        updated_at: 1000,
      });
    }
    const inst0 = mkInstance('vi_seed', { order: 2 }, { class_id: 'vc_alpha' }, 1);
    nodes.set(inst0.instance.id, {
      id: inst0.instance.id,
      tags: ['view_instance', 'view:class:vc_alpha', 'status:active'],
      owner: 'human:owner',
      body: inst0.instance as unknown as Record<string, unknown>,
      version: 1,
      updated_at: 1000,
    });
    edges.push({ src: 'vi_seed', dst: 'node:vi_other', kind: 'follows_selection', created_at: 1000 });

    const srv = createServer((req, res) => {
      const path = (req.url ?? '/').split('?')[0] ?? '/';
      seenPaths.push(path);
      const chunks: Buffer[] = [];
      req.on('data', (c: Buffer) => chunks.push(c));
      req.on('end', () => {
        void (async () => {
        const send = (code: number, obj: unknown) => {
          res.writeHead(code, { 'content-type': 'application/json' });
          res.end(JSON.stringify(obj));
        };
        if (forceStatus > 0) {
          const st = forceStatus;
          forceStatus = 0;
          return send(st, { code: st === 401 ? 'auth_required' : st === 403 ? 'E_PERMISSION_DENIED' : 'E_PRECONDITION_FAILED', error: `Forced ${st}` });
        }
        const raw = Buffer.concat(chunks).toString('utf8');
        const body = raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
        if (path === '/api/frame' && req.method === 'POST') {
          return send(200, { url: '/api/frame/cap_test_1', initNonce: 'nonce_1' });
        }
        if (path === '/api/v1/events' && req.method === 'GET') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'store_1', schema_version: 1, head_seq: headSeq, events_floor_seq: 0, boot_id: 'boot_1' })}\n\n`);
          req.on('close', () => res.end());
          return;
        }
        if (path === '/api/v1/query' && req.method === 'POST') {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          const items = [...nodes.values()]
            .filter((n) => n.tags.includes(tag))
            .map((n) => ({
              created_at: n.updated_at,
              node: n,
              ...(q['include_out_edges'] ? { out_edges: edges.filter((e) => e.src === n.id) } : {}),
            }));
          return send(200, { result: { items, exhausted: true } });
        }
        if (path === '/api/v1/read' && req.method === 'POST') {
          const r = (body['read'] ?? {}) as Record<string, unknown>;
          if (body['read'] === 'SyncMeta' || r === 'SyncMeta' as unknown) {
            return send(200, { result: { SyncMeta: { store_uid: 'store_1', schema_version: 1, head_seq: headSeq, events_floor_seq: 0 } } });
          }
          if (r['Node']) {
            const id = String((r['Node'] as Record<string, unknown>)['id']);
            return send(200, { result: { Node: nodes.get(id) ?? null } });
          }
          if (r['Nodes']) {
            const tags = ((r['Nodes'] as Record<string, unknown>)['tags'] as string[]) ?? [];
            const matched = [...nodes.values()].filter((n) => tags.every((t) => n.tags.includes(t)));
            return send(200, { result: { Nodes: matched } });
          }
          return send(200, { result: { Edges: [] } });
        }
        if (path === '/api/v1/commit' && req.method === 'POST') {
          const opId = String(body['client_op_id'] ?? '');
          if (holdFirstCommit && opId === 'op_create_1') {
            holdFirstCommit = false;
            await firstCommitGate;
          }
          if (opId && opsLog.has(opId)) {
            const prev = opsLog.get(opId)!;
            const reqHash = JSON.stringify({ preconditions: body['preconditions'] ?? [], ops: body['ops'] ?? [] });
            if (prev.hash !== reqHash) {
              return send(409, { code: 'E_IDEMPOTENCY_MISMATCH', error: `Idempotency hash mismatch on '${opId}'` });
            }
            return send(200, { ...(prev.outcome as Record<string, unknown>), deduped: true });
          }
          for (const pre of (body['preconditions'] as Array<Record<string, unknown>>) ?? []) {
            const nv = pre['NodeVersion'] as Record<string, unknown> | undefined;
            if (nv) {
              const id = String(nv['id']);
              const exp = Number(nv['expected']);
              const cur = nodes.get(id)?.version ?? 0;
              if (cur !== exp) {
                return send(409, { code: 'E_PRECONDITION_FAILED', error: `CAS conflict on node '${id}': expected version ${exp}, got ${cur}`, server_version: cur });
              }
            }
          }
          const committedNodes: StoredNode[] = [];
          for (const op of (body['ops'] as Array<Record<string, unknown>>) ?? []) {
            if (op['PutNode']) {
              const pn = op['PutNode'] as Record<string, unknown>;
              const id = String(pn['id']);
              const next: StoredNode = {
                id,
                tags: (pn['tags'] as string[]) ?? [],
                owner: 'human:owner',
                body: (pn['body'] as Record<string, unknown>) ?? {},
                version: (nodes.get(id)?.version ?? 0) + 1,
                updated_at: Date.now(),
              };
              nodes.set(id, next);
              committedNodes.push(next);
            } else if (op['PutEdge']) {
              const pe = op['PutEdge'] as { src: string; dst: string; kind: string };
              edges.push({ src: pe.src, dst: pe.dst, kind: pe.kind, created_at: Date.now() });
            } else if (op['DeleteNode']) {
              nodes.delete(String((op['DeleteNode'] as Record<string, unknown>)['id']));
            }
          }
          headSeq += 1;
          const reqHash = JSON.stringify({ preconditions: body['preconditions'] ?? [], ops: body['ops'] ?? [] });
          const outcome = { nodes: committedNodes, edges: [], table_rows: [], deleted_rows: [], events: [], head_seq: headSeq, client_op_id: opId, deduped: false };
          if (opId) opsLog.set(opId, { status: 'committed', seq: headSeq, hash: reqHash, outcome });
          if (dropNextUpdateAck && JSON.stringify(body['ops']).includes('view.instance.updated')) {
            dropNextUpdateAck = false;
            return send(503, { error: 'Dropped ack after commit' });
          }
          return send(200, outcome);
        }
        if (path.startsWith('/api/v1/ops/') && req.method === 'GET') {
          const opId = decodeURIComponent(path.slice('/api/v1/ops/'.length));
          const hit = opsLog.get(opId);
          if (!hit) return send(404, { code: 'E_NOT_FOUND', error: `Op '${opId}' not found` });
          return send(200, { record: { client_op_id: opId, status: hit.status, seq: hit.seq, outcome: hit.outcome } });
        }
        return send(404, { error: `Unexpected route ${path}` });
        })();
      });
    });

    await new Promise<void>((ok) => srv.listen(0, '127.0.0.1', ok));
    const addr = srv.address() as { port: number };
    const baseUrl = `http://127.0.0.1:${addr.port}`;
    const ac = new AbortController();

    try {
      const client = clientMod.createImpClient({ baseUrl, readCoalescer: false, useSharedWorker: false });
      const pool = new shcMod.StoreConnectionPool();
      pool.register('default', { baseUrl });
      const transport = dsMod.createDirectStoreTransport({
        pool,
        stores: [{ id: 'default', url: baseUrl }],
        activeStoreId: 'default',
        signal: ac.signal,
      });

      const fakeDoc = {
        visibilityState: 'visible',
        defaultView: null,
        addEventListener() {},
        removeEventListener() {},
      } as unknown as Document;

      // 1. Outbox-first 0 ms Pending -> /api/v1/commit -> /api/v1/ops/{op} probe -> DirectStoreTransport
      const controller = stateMod.createState({
        storeId: 'default',
        transport,
        storage: null,
        channelFactory: null,
      });
      await controller.ready;
      const liveDl = Date.now() + 2000;
      while (controller.sync.peek().phase !== 'live') {
        if (Date.now() >= liveDl) throw new Error('Timed out waiting for DirectStoreTransport live phase');
        await new Promise((r) => setTimeout(r, 10));
      }
      const hub = api.acquireViewsHub(fakeDoc, controller, {
        client,
        frameBridge: { client, transport },
        getStoreId: () => 'default',
      }, ac.signal);

      // List & sort classes + instances (with out_edges follows_selection_of).
      await hub.refresh({ force: true });
      const snap = hub.snapshot.peek();
      assert.deepEqual(snap.classes.map((c) => c.class.slug), ['alpha', 'frame-demo', 'zeta']);
      const seedInst = snap.instances.find((i) => i.instance.id === 'vi_seed');
      assert.equal(seedInst?.follows_selection_of, 'vi_other');

      // fetchDetail in Direct-Store mode bypasses legacy o.fetch(/api/views/classes/...)!
      let legacyFetchCalled = false;
      const detail = await hub.fetchDetail('vc_alpha', ac.signal, {
        fetch: async () => { legacyFetchCalled = true; throw new Error('legacy fetch must not be called'); },
      });
      assert.equal(legacyFetchCalled, false);
      assert.equal(detail.record.class.slug, 'alpha');

      // Client-side imp.view@1 rendering + imp.frame@1 -> StaticUiHost /api/frame minting.
      const viewRendered = await hub.fetchRender({ class_id: 'vc_alpha', version: 1, mode: 'widget' }, 'k-alpha', ac.signal);
      assert.equal(viewRendered.paradigm, 'imp.view@1');
      assert.equal(viewRendered.ui_document?.queries?.['tasks']?.kind, 'nodes');
      const frameRendered = await hub.fetchRender({ class_id: 'vc_frame-demo', version: 1, mode: 'widget' }, 'k-frame', ac.signal);
      assert.equal(frameRendered.paradigm, 'imp.frame@1');
      const mintFrame = frameMod.createHttpFrameMinter({ client });
      const minted = await mintFrame({ title: frameRendered.title ?? 'Frame', protocol: 'imp', ...(frameRendered.src_module && { srcModule: frameRendered.src_module }) }, ac.signal);
      assert.equal(minted.url, '/api/frame/cap_test_1');

      // Outbox-first 0 ms Pending create + chained move (using /api/v1/ops/* probe, zero /api/ops/*).
      const pendingId = model.viewsTempId('vi_pending_', 'op_create_1');
      const pendingRec = {
        node_version: 0,
        owner: 'human:owner',
        updated_at_ms: Date.now(),
        instance: {
          id: pendingId,
          class_id: 'vc_alpha',
          upgrade_policy: 'follow_latest' as const,
          surface: 'grid' as const,
          placement: { workbench_id: 'default', order: 0, size_slot: 'md' as const, pinned: false },
          param_values: {},
          filter_state: {},
          lifecycle: 'active' as const,
        },
      };
      const crEntry = await hub.enqueueCreate({ class_id: 'vc_alpha', workbench_id: 'default', surface: 'grid', order: 0 }, pendingRec, 'Add alpha', 'op_create_1');
      assert.ok(crEntry);
      // Frame-0 Pending status visible synchronously before server ack.
      const b0 = hub.commitBadgeFor(pendingId);
      assert.equal(b0?.state, 'pending');
      assert.equal(b0?.label, 'Pending');
      assert.ok(hub.snapshot.peek().instances.some((i) => i.instance.id === pendingId));
      const mvEntry = await hub.enqueueMove({ instance_id: pendingId, order: 3, expected_version: 0 }, 'Move alpha');
      assert.ok(mvEntry);
      releaseFirstCommit?.();

      // Wait for outbox flush via /api/v1/commit, then exercise dropped-ack probeOp via /api/v1/ops/{op}.
      const dl = Date.now() + 3000;
      while (hub.outbox!.outbox.peek().some((e) => e.status === 'queued' || e.status === 'inflight')) {
        if (Date.now() >= dl) throw new Error('Timed out waiting for Direct-Store outbox flush');
        await new Promise((r) => setTimeout(r, 10));
      }
      const createdId = hub.resolveInstanceId(pendingId);
      assert.ok(createdId.startsWith('vi_') && createdId !== pendingId);
      assert.equal(nodes.get(createdId)?.version, 2);
      assert.equal((nodes.get(createdId)?.body['placement'] as Record<string, unknown>)?.['order'], 3);

      // Dropped-ack triggers probeOp -> GET /api/v1/ops/{op} (zero /api/ops/*) with real { record } envelope.
      dropNextUpdateAck = true;
      const updEntry = await hub.enqueueUpdate({ instance_id: createdId, expected_version: 2, title_override: 'Probed' }, 'Rename');
      assert.ok(updEntry);
      const dl2 = Date.now() + 3000;
      while (true) {
        const cur = hub.outbox!.outbox.peek().find((e) => e.clientOpId === updEntry.clientOpId);
        if (!cur || cur.status === 'acked') break;
        assert.notEqual(cur.status, 'unknown', 'probeOp must resolve committed, not unknown');
        assert.notEqual(cur.status, 'failed');
        assert.notEqual(cur.status, 'conflict');
        if (Date.now() >= dl2) throw new Error('Timed out waiting for Direct-Store probeOp flush');
        await new Promise((r) => setTimeout(r, 10));
      }
      assert.equal(nodes.get(createdId)?.version, 3);
      assert.equal(nodes.get(createdId)?.body['title_override'], 'Probed');
      // Also verify probeDirectOp client.fetch fallback unwraps { record } envelope.
      const fallbackProbed = await domMod.probeDirectOp(client, 'default', 'op_create_1', ac.signal);
      assert.equal(fallbackProbed?.committed, true);
      assert.equal(fallbackProbed?.headSeq, 6);
      assert.ok(fallbackProbed?.outcome);

      // Idempotent client_op_id replay (>=5ms later, strict request_hash equality) + clear_* flags + taint clamping.
      const dedupCreate = await hub.api.createInstance({ class_id: 'vc_alpha', workbench_id: 'default', surface: 'grid' }, ac.signal, 'op_create_1');
      assert.equal(dedupCreate.instance.id, createdId);
      await hub.api.callWidgetAction({ clientOpId: 'op_act_1', commandId: 'act1', method: 'tasks.board.nudge', args: { id: 't1' }, door: 'two-way' }, { classId: 'vc_alpha' });
      await new Promise((r) => setTimeout(r, 5));
      await hub.api.callWidgetAction({ clientOpId: 'op_act_1', commandId: 'act1', method: 'tasks.board.nudge', args: { id: 't1' }, door: 'two-way' }, { classId: 'vc_alpha' });
      assert.ok(nodes.get('cmd:op_act_1')?.tags.includes('agent_command'));
      assert.ok(edges.some((e) => e.src === 'cmd:op_act_1' && e.dst === 'agent:lead' && e.kind === 'assigned_to'), 'widget action is addressed to the lead');
      const reqMsg = await hub.api.requestClass({ body: 'Create view', channel: 'design' }, ac.signal, 'op_msg_1');
      await new Promise((r) => setTimeout(r, 5));
      const reqMsg2 = await hub.api.requestClass({ body: 'Create view', channel: 'design' }, ac.signal, 'op_msg_1');
      assert.equal(reqMsg.message?.id, 'msg-op_msg_1');
      assert.equal(reqMsg2.deduped, true);
      // clear_container_id / clear_grid / clear_tier / clear_title_override actually clear without mutating frozen tier_deltas.
      await hub.api.moveInstance({ instance_id: createdId, expected_version: 3, container_id: 'c1', grid: { col: 1, row: 1, col_span: 2, row_span: 1 }, tier_deltas: { wide: { order: 7 } } }, ac.signal, 'op_set_pl');
      Object.freeze((nodes.get(createdId)!.body['placement'] as Record<string, unknown>)['tier_deltas']);
      const clearedMv = await hub.api.moveInstance({ instance_id: createdId, expected_version: 4, clear_container_id: true, clear_grid: true, clear_tier: 'wide' }, ac.signal, 'op_clr_pl');
      assert.equal(clearedMv.record.instance.placement.container_id, undefined);
      assert.equal(clearedMv.record.instance.placement.grid, undefined);
      assert.equal(clearedMv.record.instance.placement.tier_deltas, undefined);
      const clearedUpd = await hub.api.updateInstance({ instance_id: createdId, expected_version: 5, clear_title_override: true }, ac.signal, 'op_clr_title');
      assert.equal(clearedUpd.instance.title_override, undefined);
      // Tainted imp.doc@1 strips stripped node.on completely + tainted imp.view@1 preserves state.read:*.
      nodes.set('vc_tainted-doc', {
        id: 'vc_tainted-doc', tags: ['view_class', 'view:slug:tainted-doc', 'status:active'], owner: 'human:owner', version: 1, updated_at: 1000,
        body: { ...c1.class, id: 'vc_tainted-doc', slug: 'tainted-doc', paradigm: 'imp.doc@1', tainted: true, spec: { schemaVersion: 1, id: 'tainted-doc', capabilities: { capabilities: ['ui.read', 'state.read:task', 'state.write:task'], reads: ['task'], writes: ['task'] }, root: { id: 'r', tag: 'imp-button', props: { label: 'X' }, on: { 'imp-click': { open: { view: 'x' } } } } } },
      });
      const tdRender = await hub.api.renderView({ class_id: 'vc_tainted-doc', version: 1, mode: 'widget' }, ac.signal);
      assert.equal((tdRender.ui_document?.root as { on?: unknown }).on, undefined);
      assert.deepEqual(tdRender.ui_document?.capabilities?.capabilities, ['ui.read', 'state.read:task']);
      assert.deepEqual(tdRender.ui_document?.capabilities?.reads, ['task']);
      const plan = await hub.api.deletePlan({ class_id: 'vc_alpha' }, ac.signal);
      assert.ok(plan.live_instances.length >= 2);
      await assert.rejects(() => hub.api.deleteClass({ class_id: 'vc_alpha', plan_hash: plan.plan_hash, instance_policy: 'block_if_active' }, ac.signal), (e: unknown) => model.viewErrorStatus(e) === 409);

      // Read/write error handling: 409 CAS, 403 Permission, 401 AuthRequired.
      await assert.rejects(
        () => hub.api.moveInstance({ instance_id: createdId, order: 9, expected_version: 1 }, ac.signal, 'op_cas_409'),
        (e: unknown) => model.isViewConflictError(e),
      );
      forceStatus = 403;
      await assert.rejects(
        () => hub.api.moveInstance({ instance_id: createdId, order: 9, expected_version: 6 }, ac.signal, 'op_perm_403'),
        (e: unknown) => model.viewErrorStatus(e) === 403,
      );
      forceStatus = 401;
      await hub.refresh({ force: true });
      assert.equal(hub.snapshot.peek().classes.length, 0, '401 wipes cached classes');

      // Verify ZERO legacy route calls were emitted.
      assert.ok(seenPaths.includes('/api/v1/query'));
      assert.ok(seenPaths.includes('/api/v1/read'));
      assert.ok(seenPaths.includes('/api/v1/commit'));
      assert.ok(seenPaths.some((p) => p.startsWith('/api/v1/ops/')));
      assert.ok(seenPaths.includes('/api/frame'));
      const legacyHits = seenPaths.filter((p) =>
        p.startsWith('/api/views') || p.startsWith('/api/ops') || p.startsWith('/api/nodes') || p.startsWith('/api/reply') || p.startsWith('/api/plugins/widgets'),
      );
      assert.deepEqual(legacyHits, [], `Direct-Store mode emitted legacy routes: ${legacyHits.join(', ')}`);

      controller.dispose();
      transport.close();
    } finally {
      ac.abort();
      srv.closeAllConnections?.();
      await new Promise<void>((ok) => srv.close(() => ok()));
    }
  });

  it('24. RC S8e: enforces fail-closed render caching (tainted/ring3b/frozen/frame/rpc/events/unknown), legacy v2 filtering, class flip pruning, nocache vs force, and 403/404 vs 401 eviction', async () => {
    const ac = new AbortController();
    const mkDoc = () => ({
      visibilityState: 'visible',
      defaultView: { navigator: { onLine: true }, addEventListener() {}, removeEventListener() {} },
      addEventListener() {},
      removeEventListener() {},
    }) as unknown as Document;

    // --- Part A: Direct-store un-cataloged classes (before snap.classes is populated) ---
    const dsNodes = new Map<string, { id: string; tags: string[]; owner: string; version: number; updated_at: number; body: Record<string, unknown> }>();
    const addDsCls = (over: Partial<ViewClassBody>) => {
      const rec = mkClass(over);
      dsNodes.set(rec.class.id, {
        id: rec.class.id,
        tags: ['view_class', `view:slug:${rec.class.slug}`, 'status:active'],
        owner: 'human:owner',
        version: 1,
        updated_at: 1_000,
        body: rec.class as unknown as Record<string, unknown>,
      });
      return rec;
    };
    addDsCls({
      id: 'vc_ds_clean', slug: 'ds-clean', paradigm: 'imp.markdown@1', ring: 'ring3a', tainted: false,
      spec: { content: '# Clean DS' },
      data_ownership: { shared_reads: [{ kind: 'nodes', tags: ['task'] }, { kind: 'table', table: 't' }, { kind: 'edges', edge_kind: 'rel' }, { kind: 'markdown', path: 'a.md' }] },
    });
    addDsCls({ id: 'vc_ds_ring3b', slug: 'ds-ring3b', paradigm: 'imp.markdown@1', ring: 'ring3b', tainted: false, spec: { content: '# R3B' } });
    addDsCls({ id: 'vc_ds_tainted', slug: 'ds-tainted', paradigm: 'imp.markdown@1', ring: 'ring3a', tainted: true, spec: { content: '# Tainted' } });
    addDsCls({
      id: 'vc_ds_rpc', slug: 'ds-rpc', paradigm: 'imp.markdown@1', ring: 'ring3a', tainted: false,
      spec: { content: '# RPC' },
      data_ownership: { shared_reads: [{ kind: 'rpc', endpoint: '/api/ext' }] },
    });
    addDsCls({
      id: 'vc_ds_events', slug: 'ds-events', paradigm: 'imp.markdown@1', ring: 'ring3a', tainted: false,
      spec: { content: '# Events' },
      data_ownership: { shared_reads: [{ kind: 'events' }] },
    });
    addDsCls({
      id: 'vc_ds_unknown', slug: 'ds-unknown', paradigm: 'imp.markdown@1', ring: 'ring3a', tainted: false,
      spec: { content: '# Unknown' },
      data_ownership: { shared_reads: [{ kind: 'webhook' as never }] },
    });
    addDsCls({
      id: 'vc_ds_doctaint', slug: 'ds-doctaint', paradigm: 'imp.doc@1', ring: 'ring3a', tainted: false,
      spec: { schemaVersion: 1, id: 'dt', capabilities: { capabilities: ['ui.read'], tainted: true }, root: { id: 'r', tag: 'imp-stack' } },
    });
    addDsCls({
      id: 'vc_ds_frame', slug: 'ds-frame', paradigm: 'imp.frame@1', ring: 'ring3a', tainted: false,
      spec: { title: 'F', protocol: 'imp', module_ts: 'x' },
    });
    dsNodes.set('vi_ds_rpc', {
      id: 'vi_ds_rpc', tags: ['view_instance', 'status:active'], owner: 'human:owner', version: 1, updated_at: 1_000,
      body: mkInstance('vi_ds_rpc', {}, { class_id: 'vc_ds_rpc' }).instance as unknown as Record<string, unknown>,
    });
    dsNodes.set('vi_ds_frozen', {
      id: 'vi_ds_frozen', tags: ['view_instance', 'status:active'], owner: 'human:owner', version: 1, updated_at: 1_000,
      body: mkInstance('vi_ds_frozen', {}, {
        class_id: 'vc_ds_clean',
        detached_snapshot: {
          source_class_id: 'vc_ds_clean',
          source_class_version: 1,
          detached_at_ms: 1_000,
          badge: 'Detached',
          frozen_document: { content: '# Frozen' },
        },
      }).instance as unknown as Record<string, unknown>,
    });

    let dsReadCalls = 0;
    const dsHeadersSeen: Record<string, string>[] = [];
    const dsClient: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1/stores/s1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unexpected fetch'); },
      json: async <T>(url: string, init?: RequestInit): Promise<T> => {
        if (init?.headers) dsHeadersSeen.push(init.headers as Record<string, string>);
        const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
        if (url.endsWith('/api/v1/query')) return { result: { items: [], exhausted: true } } as T;
        if (url.endsWith('/api/v1/read')) {
          dsReadCalls += 1;
          const rd = body['read'] as Record<string, Record<string, unknown>>;
          if (rd?.['Node']) return { result: { Node: dsNodes.get(String(rd['Node']['id'])) ?? null } } as T;
          if (rd?.['Nodes']) return { result: { Nodes: [] } } as T;
        }
        return {} as T;
      },
    };
    const dsSync = reactiveMod.signal({ phase: 'live' as const, storeId: 's1', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 });
    const dsState = { sync: dsSync, local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb) } as unknown as UiState;
    const dsHub = api.acquireViewsHub(mkDoc(), dsState, { client: dsClient, directStore: true, offlineCache: null, getStoreId: () => 's1' }, ac.signal);
    assert.equal(dsHub.snapshot.peek().classes.length, 0, 'un-cataloged direct-store hub');

    // Clean class caches and serves on 2nd call without extra store reads.
    const rClean1 = await dsHub.fetchRender({ class_id: 'vc_ds_clean', mode: 'widget' }, 'c:vc_ds_clean:1:a:widget', ac.signal);
    assert.equal(rClean1.markdown, '# Clean DS');
    assert.ok(dsHub.getCachedRender('c:vc_ds_clean:1:a:widget'), 'clean direct-store render cached');
    const readsAfterClean1 = dsReadCalls;
    const rClean2 = await dsHub.fetchRender({ class_id: 'vc_ds_clean', mode: 'widget' }, 'c:vc_ds_clean:1:a:widget', ac.signal);
    assert.equal(rClean2.markdown, '# Clean DS');
    assert.equal(dsReadCalls, readsAfterClean1, 'cached clean render hits memory');

    // Direct-store force & nocache never emit x-imp-force-revalidate on POST /api/v1/*.
    await dsHub.fetchRender({ class_id: 'vc_ds_clean', mode: 'widget' }, 'c:vc_ds_clean:1:a:widget', ac.signal, { force: true });
    await dsHub.fetchRender({ class_id: 'vc_ds_clean', mode: 'widget' }, 'c:vc_ds_nocache:1:a:widget', ac.signal, { nocache: true });
    assert.equal(dsHub.getCachedRender('c:vc_ds_nocache:1:a:widget'), undefined, 'nocache skips write in direct-store mode');
    assert.ok(dsHeadersSeen.every((h) => !Object.keys(h).some((k) => k.toLowerCase() === 'x-imp-force-revalidate')), 'direct-store never sends x-imp-force-revalidate');

    // Non-cacheable direct-store classes never populate rendered even before snap.classes is populated.
    for (const cid of ['vc_ds_ring3b', 'vc_ds_tainted', 'vc_ds_rpc', 'vc_ds_events', 'vc_ds_unknown', 'vc_ds_doctaint', 'vc_ds_frame']) {
      const k = `c:${cid}:1:a:widget`;
      const before = dsReadCalls;
      await dsHub.fetchRender({ class_id: cid, mode: 'widget' }, k, ac.signal);
      assert.equal(dsHub.getCachedRender(k), undefined, `${cid} must not be cached`);
      const afterFirst = dsReadCalls;
      assert.ok(afterFirst > before);
      await dsHub.fetchRender({ class_id: cid, mode: 'widget' }, k, ac.signal);
      assert.ok(dsReadCalls > afterFirst, `${cid} second call must re-fetch`);
    }
    await dsHub.fetchRender({ instance_id: 'vi_ds_rpc', mode: 'widget' }, 'i:vi_ds_rpc:1:widget', ac.signal);
    assert.equal(dsHub.getCachedRender('i:vi_ds_rpc:1:widget'), undefined, 'un-cataloged direct-store instance of rpc class must not be cached');
    await dsHub.fetchRender({ instance_id: 'vi_ds_frozen', mode: 'widget' }, 'i:vi_ds_frozen:1:widget', ac.signal);
    assert.equal(dsHub.getCachedRender('i:vi_ds_frozen:1:widget'), undefined, 'frozen detached snapshot must not be cached');

    // --- Part B: Legacy v: 2 snapshot hydration filtering & offline E_OFFLINE_CACHE_MISS ---
    const clsClean = mkClass({ id: 'vc_leg_clean', slug: 'leg-clean', paradigm: 'imp.markdown@1', ring: 'ring3a', tainted: false });
    const clsR3b = mkClass({ id: 'vc_leg_r3b', slug: 'leg-r3b', paradigm: 'imp.markdown@1', ring: 'ring3b', tainted: false });
    const clsRpc = mkClass({
      id: 'vc_leg_rpc', slug: 'leg-rpc', paradigm: 'imp.markdown@1', ring: 'ring3a', tainted: false,
      data_ownership: { shared_reads: [{ kind: 'rpc', endpoint: '/api/x' }] },
    });
    const instRpc = mkInstance('vi_leg_rpc', {}, { class_id: 'vc_leg_rpc' });
    const instDetached = mkInstance('vi_leg_det', {}, {
      class_id: 'vc_leg_clean',
      detached_snapshot: { source_class_id: 'vc_leg_clean', source_class_version: 1, detached_at_ms: 1, badge: 'Det', frozen_document: { content: '# F' } },
    });
    const legPages = new Map<string, { payload: unknown; stale?: boolean }>();
    legPages.set('snap:views_catalog:leg', {
      payload: {
        v: 2,
        saved_at_ms: 100,
        classes: [clsClean, clsR3b, clsRpc],
        instances: [instRpc, instDetached],
        rendered: {
          'c:vc_leg_clean:1:a:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'a', version: 1, tainted: false, markdown: '# Keep' },
          'c:vc_leg_taint:1:a:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'a', version: 1, tainted: true, markdown: '# DropTaint' },
          'c:vc_leg_frozen:1:a:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'a', version: 1, tainted: false, frozen: true, markdown: '# DropFrozen' },
          'c:vc_leg_frame:1:a:widget': { paradigm: 'imp.frame@1', spec_sha256: 'a', version: 1, tainted: false, protocol: 'imp', src_url: '/f' },
          'c:vc_leg_doctaint:1:a:widget': {
            paradigm: 'imp.doc@1', spec_sha256: 'a', version: 1, tainted: false,
            ui_document: { schemaVersion: 1, id: 'd', capabilities: { capabilities: ['ui.read'], tainted: true }, root: { id: 'r', tag: 'imp-stack' } },
          },
          'c:vc_leg_qrpc:1:a:widget': {
            paradigm: 'imp.view@1', spec_sha256: 'a', version: 1, tainted: false,
            ui_document: { schemaVersion: 1, id: 'q', queries: { bad: { kind: 'rpc' } }, root: { id: 'r', tag: 'imp-stack' } },
          },
          'c:vc_leg_r3b:1:a:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'a', version: 1, tainted: false, markdown: '# DropR3B' },
          'c:vc_leg_rpc:1:a:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'a', version: 1, tainted: false, markdown: '# DropRpcCls' },
          'i:vi_leg_rpc:1:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'a', version: 1, tainted: false, markdown: '# DropRpcInst' },
          'i:vi_leg_det:1:widget': { paradigm: 'imp.markdown@1', spec_sha256: 'a', version: 1, tainted: false, markdown: '# DropDetInst' },
        },
        details: {},
      },
    });
    const legCache: ViewsOfflineCacheLike = {
      peekPage: <T>(k: string) => (legPages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
      getPage: async <T>(k: string) => (legPages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
      putPage: async (inp) => { legPages.set(inp.key, { payload: inp.payload }); return true; },
    };
    const offSync = reactiveMod.signal({ phase: 'offline' as const, storeId: 'leg', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 });
    const offState = { sync: offSync, local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb) } as unknown as UiState;
    const dummyClient: ViewsHttpClient = { baseUrl: 'http://127.0.0.1:1', resolveUrl: (u) => u, fetch: async () => { throw new Error('offline'); }, json: async () => { throw new Error('offline'); } };
    const legHub = api.acquireViewsHub(mkDoc(), offState, { client: dummyClient, offlineCache: legCache, getStoreId: () => 'leg' }, ac.signal);
    assert.equal(legHub.getCachedRender('c:vc_leg_clean:1:a:widget')?.markdown, '# Keep');
    assert.equal((await legHub.fetchRender({ class_id: 'vc_leg_clean', mode: 'widget' }, 'c:vc_leg_clean:1:a:widget', ac.signal)).markdown, '# Keep');
    await assert.rejects(
      () => legHub.fetchRender({ class_id: 'vc_leg_clean', mode: 'widget' }, 'c:vc_leg_clean:1:a:widget', ac.signal, { nocache: true }),
      (e: unknown) => e instanceof api.ViewsApiError && e.code === 'E_OFFLINE_CACHE_MISS',
      'offline nocache must not serve cached render',
    );
    for (const droppedKey of [
      'c:vc_leg_taint:1:a:widget', 'c:vc_leg_frozen:1:a:widget', 'c:vc_leg_frame:1:a:widget',
      'c:vc_leg_doctaint:1:a:widget', 'c:vc_leg_qrpc:1:a:widget', 'c:vc_leg_r3b:1:a:widget',
      'c:vc_leg_rpc:1:a:widget', 'i:vi_leg_rpc:1:widget', 'i:vi_leg_det:1:widget',
    ]) {
      assert.equal(legHub.getCachedRender(droppedKey), undefined, `legacy v2 hydration drops ${droppedKey}`);
      await assert.rejects(
        () => legHub.fetchRender({ class_id: 'vc_any', mode: 'widget' }, droppedKey, ac.signal),
        (e: unknown) => e instanceof api.ViewsApiError && e.code === 'E_OFFLINE_CACHE_MISS',
        `offline fetchRender misses dropped key ${droppedKey}`,
      );
    }

    // --- Part C: Monolith force vs nocache, queries allowlist, class flip pruning, 403/404 vs 401 eviction ---
    let serverClasses = [
      mkClass({ id: 'vc_a', slug: 'a', paradigm: 'imp.markdown@1' }),
      mkClass({ id: 'vc_b', slug: 'b', paradigm: 'imp.markdown@1' }),
      mkClass({ id: 'vc_c', slug: 'c', paradigm: 'imp.markdown@1' }),
    ];
    const serverInsts = [
      mkInstance('vi_a', {}, { class_id: 'vc_a' }),
      mkInstance('vi_b', {}, { class_id: 'vc_b' }),
    ];
    let renderVer = 0;
    let nextRenderResp: (() => unknown) | null = null;
    let nextDetailErr: Error | null = null;
    const monoReqs: Array<{ url: string; headers?: Record<string, string> }> = [];
    let authWipes = 0;
    const monoPages = new Map<string, { payload: Record<string, unknown> }>();
    const monoCache: ViewsOfflineCacheLike = {
      peekPage: <T>(k: string) => (monoPages.get(k) as { payload: T } | undefined) ?? null,
      getPage: async <T>(k: string) => (monoPages.get(k) as { payload: T } | undefined) ?? null,
      putPage: async (inp) => { monoPages.set(inp.key, { payload: inp.payload as Record<string, unknown> }); return true; },
      clearMemory: () => { monoPages.clear(); },
      handleAuthRequired: async () => { authWipes += 1; monoPages.clear(); },
    };
    const monoClient: ViewsHttpClient = {
      baseUrl: 'http://127.0.0.1:1',
      resolveUrl: (u) => u,
      fetch: async () => { throw new Error('unexpected'); },
      json: async <T>(url: string, init?: RequestInit): Promise<T> => {
        monoReqs.push({ url, ...(init?.headers ? { headers: init.headers as Record<string, string> } : {}) });
        if (url.startsWith('/api/views/classes/')) {
          if (nextDetailErr) { const e = nextDetailErr; nextDetailErr = null; throw e; }
          const id = decodeURIComponent(url.split('/')[4]!.split('?')[0]!);
          const rec = serverClasses.find((c) => c.class.id === id) ?? mkClass({ id, slug: id.replace(/^vc_/, '') });
          return { record: rec, active_spec: rec.class.spec, active_spec_sha256: rec.class.spec_sha256, active_version: 1, mirror_state: 'disabled' } as T;
        }
        if (url.startsWith('/api/views/classes')) return { classes: serverClasses, truncated: false } as T;
        if (url.startsWith('/api/views/instances')) return { instances: serverInsts, truncated: false } as T;
        if (url.startsWith('/api/views/render')) {
          if (nextRenderResp) { const fn = nextRenderResp; nextRenderResp = null; return fn() as T; }
          renderVer += 1;
          return { paradigm: 'imp.markdown@1', spec_sha256: 'h', version: 1, tainted: false, markdown: `# V${renderVer}` } as T;
        }
        return {} as T;
      },
    };
    const monoSync = reactiveMod.signal({ phase: 'live' as const, storeId: 'mono', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 });
    const monoState = { sync: monoSync, local: <T>(_s: string, _k: string, fb: T) => reactiveMod.signal(fb) } as unknown as UiState;
    const monoHub = api.acquireViewsHub(mkDoc(), monoState, { client: monoClient, offlineCache: monoCache, getStoreId: () => 'mono' }, ac.signal);
    await monoHub.refresh({ force: true });

    // Query allowlist: nodes/table/edges/markdown cached; rpc/events/unknown skipped.
    nextRenderResp = () => ({
      paradigm: 'imp.view@1', spec_sha256: 'q', version: 1, tainted: false,
      ui_document: { schemaVersion: 1, id: 'qok', queries: { a: { kind: 'nodes' }, b: { kind: 'table', table: 't' }, c: { kind: 'edges' }, d: { kind: 'markdown' } }, root: { id: 'r', tag: 'imp-stack' } },
    });
    await monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, 'c:vc_c:1:qok:widget', ac.signal);
    assert.ok(monoHub.getCachedRender('c:vc_c:1:qok:widget'), 'allowed query kinds are cached');
    for (const badKind of ['rpc', 'events', 'graphql']) {
      nextRenderResp = () => ({
        paradigm: 'imp.view@1', spec_sha256: 'q', version: 1, tainted: false,
        ui_document: { schemaVersion: 1, id: 'qbad', queries: { bad: { kind: badKind } }, root: { id: 'r', tag: 'imp-stack' } },
      });
      const bk = `c:vc_c:1:qbad-${badKind}:widget`;
      await monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, bk, ac.signal);
      assert.equal(monoHub.getCachedRender(bk), undefined, `query kind '${badKind}' must not be cached`);
    }

    // force vs nocache on monolith.
    const ka = 'c:vc_a:1:h:widget';
    const kia = 'i:vi_a:1:widget';
    const kb = 'c:vc_b:1:h:widget';
    const kib = 'i:vi_b:1:widget';
    const kc = 'c:vc_c:1:h:widget';
    const ra1 = await monoHub.fetchRender({ class_id: 'vc_a', mode: 'widget' }, ka, ac.signal);
    await monoHub.fetchRender({ instance_id: 'vi_a', mode: 'widget' }, kia, ac.signal);
    await monoHub.fetchRender({ class_id: 'vc_b', mode: 'widget' }, kb, ac.signal);
    await monoHub.fetchRender({ instance_id: 'vi_b', mode: 'widget' }, kib, ac.signal);
    await monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc, ac.signal);

    // nocache bypasses hit, forwards x-imp-force-revalidate on monolith, and does NOT write to cache (existing or cold).
    const beforeNocache = monoReqs.length;
    const raNocache = await monoHub.fetchRender({ class_id: 'vc_a', mode: 'widget' }, ka, ac.signal, { nocache: true });
    assert.notEqual(raNocache.markdown, ra1.markdown, 'nocache bypassed cached hit');
    assert.equal(monoHub.getCachedRender(ka)?.markdown, ra1.markdown, 'nocache did not overwrite existing cached entry');
    assert.equal(monoReqs[beforeNocache]?.headers?.['x-imp-force-revalidate'], '1');
    await monoHub.fetchRender({ class_id: 'vc_a', mode: 'widget' }, 'c:vc_a:1:cold:widget', ac.signal, { nocache: true });
    assert.equal(monoHub.getCachedRender('c:vc_a:1:cold:widget'), undefined, 'nocache did not write cold clean render');

    // force bypasses read, forwards x-imp-force-revalidate, updates cache when clean, and evicts when newly non-cacheable.
    const beforeForce = monoReqs.length;
    const raForce = await monoHub.fetchRender({ class_id: 'vc_a', mode: 'widget' }, ka, ac.signal, { force: true });
    assert.equal(monoReqs[beforeForce]?.headers?.['x-imp-force-revalidate'], '1');
    assert.equal(monoHub.getCachedRender(ka)?.markdown, raForce.markdown, 'force updated clean cached entry');
    nextRenderResp = () => ({ paradigm: 'imp.markdown@1', spec_sha256: 'h', version: 1, tainted: true, markdown: '# NowTainted' });
    await monoHub.fetchRender({ class_id: 'vc_a', mode: 'widget' }, ka, ac.signal, { force: true });
    assert.equal(monoHub.getCachedRender(ka), undefined, 'force returning tainted evicts stale cached entry');
    assert.equal((monoPages.get('snap:views_catalog:mono')?.payload['rendered'] as Record<string, unknown>)[ka], undefined, 'eviction persisted');

    // Re-cache ka, then flip vc_a to tainted via upsertClass -> prunes c:vc_a:* and i:vi_a:*, keeps siblings, persists.
    await monoHub.fetchRender({ class_id: 'vc_a', mode: 'widget' }, ka, ac.signal);
    assert.ok(monoHub.getCachedRender(ka));
    assert.ok(monoHub.getCachedRender(kia));
    monoHub.upsertClass(mkClass({ id: 'vc_a', slug: 'a', paradigm: 'imp.markdown@1', tainted: true }));
    assert.equal(monoHub.getCachedRender(ka), undefined, 'upsertClass tainted prunes c:vc_a:*');
    assert.equal(monoHub.getCachedRender(kia), undefined, 'upsertClass tainted prunes i:vi_a:*');
    assert.ok(monoHub.getCachedRender(kb), 'upsertClass keeps sibling vc_b');
    const persistedAfterUpsert = monoPages.get('snap:views_catalog:mono')?.payload['rendered'] as Record<string, unknown>;
    assert.equal(persistedAfterUpsert[ka], undefined);
    assert.equal(persistedAfterUpsert[kia], undefined);
    assert.ok(persistedAfterUpsert[kb]);

    // Flip vc_b to { kind: 'rpc' } via catalog refresh (without bumping node_version) -> prunes c:vc_b:* & i:vi_b:*, keeps vc_c, persists.
    serverClasses = [
      serverClasses[0]!,
      mkClass({ id: 'vc_b', slug: 'b', paradigm: 'imp.markdown@1', data_ownership: { shared_reads: [{ kind: 'rpc', endpoint: '/api/live' }] } }),
      serverClasses[2]!,
    ];
    await monoHub.refresh({ force: true });
    assert.equal(monoHub.getCachedRender(kb), undefined, 'catalog refresh rpc prunes c:vc_b:*');
    assert.equal(monoHub.getCachedRender(kib), undefined, 'catalog refresh rpc prunes i:vi_b:*');
    assert.ok(monoHub.getCachedRender(kc), 'catalog refresh keeps sibling vc_c');
    const persistedAfterRefresh = monoPages.get('snap:views_catalog:mono')?.payload['rendered'] as Record<string, unknown>;
    assert.equal(persistedAfterRefresh[kb], undefined);
    assert.equal(persistedAfterRefresh[kib], undefined);
    assert.ok(persistedAfterRefresh[kc]);

    // 403 and 404 eviction on fetchRender & fetchDetail (deletes denied key, keeps siblings, persists).
    const kc2 = 'c:vc_c:1:h2:widget';
    const kc3 = 'c:vc_c:1:h3:widget';
    await monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc2, ac.signal);
    await monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc3, ac.signal);
    await monoHub.fetchDetail('vc_a', ac.signal);
    await monoHub.fetchDetail('vc_b', ac.signal);
    await monoHub.fetchDetail('vc_c', ac.signal);

    nextRenderResp = () => { throw Object.assign(new Error('Forbidden'), { status: 403 }); };
    await assert.rejects(() => monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc, ac.signal, { force: true }), (e: unknown) => model.viewErrorStatus(e) === 403);
    assert.equal(monoHub.getCachedRender(kc), undefined, '403 evicts denied render key');
    assert.ok(monoHub.getCachedRender(kc2), '403 keeps sibling render key');
    assert.equal((monoPages.get('snap:views_catalog:mono')?.payload['rendered'] as Record<string, unknown>)[kc], undefined);

    nextRenderResp = () => { throw Object.assign(new Error('Not found'), { status: 404 }); };
    await assert.rejects(() => monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc2, ac.signal, { force: true }), (e: unknown) => model.viewErrorStatus(e) === 404);
    assert.equal(monoHub.getCachedRender(kc2), undefined, '404 evicts denied render key');
    assert.ok(monoHub.getCachedRender(kc3), '404 keeps sibling render key');
    assert.equal((monoPages.get('snap:views_catalog:mono')?.payload['rendered'] as Record<string, unknown>)[kc2], undefined);

    nextDetailErr = Object.assign(new Error('Forbidden'), { status: 403 });
    await assert.rejects(() => monoHub.fetchDetail('vc_a', ac.signal, { force: true }), (e: unknown) => model.viewErrorStatus(e) === 403);
    assert.equal(monoHub.getCachedDetail('vc_a'), undefined, '403 evicts denied detail key');
    assert.ok(monoHub.getCachedDetail('vc_b'), '403 keeps sibling detail key');
    assert.ok(monoHub.getCachedRender(kc3), '403 detail eviction keeps sibling render key');
    assert.equal((monoPages.get('snap:views_catalog:mono')?.payload['details'] as Record<string, unknown>)['vc_a'], undefined);

    nextDetailErr = Object.assign(new Error('Not found'), { status: 404 });
    await assert.rejects(() => monoHub.fetchDetail('vc_b', ac.signal, { force: true }), (e: unknown) => model.viewErrorStatus(e) === 404);
    assert.equal(monoHub.getCachedDetail('vc_b'), undefined, '404 evicts denied detail key');
    assert.ok(monoHub.getCachedDetail('vc_c'), '404 keeps sibling detail key');
    assert.equal((monoPages.get('snap:views_catalog:mono')?.payload['details'] as Record<string, unknown>)['vc_b'], undefined);

    // 403 on fetchDetail for vc_c also evicts vc_c rendered entries while keeping persisted state clean.
    await monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc, ac.signal);
    assert.ok(monoHub.getCachedRender(kc));
    nextDetailErr = Object.assign(new Error('Forbidden'), { status: 403 });
    await assert.rejects(() => monoHub.fetchDetail('vc_c', ac.signal, { force: true }), (e: unknown) => model.viewErrorStatus(e) === 403);
    assert.equal(monoHub.getCachedDetail('vc_c'), undefined);
    assert.equal(monoHub.getCachedRender(kc), undefined, '403 detail evicts class rendered entries');
    assert.equal(monoHub.getCachedRender(kc3), undefined);
    await monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc3, ac.signal);
    await monoHub.fetchDetail('vc_c', ac.signal);

    // 401 keeps full wipe (both fetchRender and fetchDetail).
    nextRenderResp = () => { throw Object.assign(new Error('Unauthorized'), { status: 401, code: 'auth_required' }); };
    await assert.rejects(() => monoHub.fetchRender({ class_id: 'vc_c', mode: 'widget' }, kc3, ac.signal, { force: true }), (e: unknown) => model.viewErrorStatus(e) === 401);
    assert.equal(monoHub.snapshot.peek().classes.length, 0, '401 on fetchRender performs full wipe');
    assert.equal(monoHub.getCachedRender(kc3), undefined);
    assert.equal(monoHub.getCachedDetail('vc_c'), undefined);
    assert.equal(authWipes, 1);

    await monoHub.refresh({ force: true });
    await monoHub.fetchDetail('vc_c', ac.signal);
    nextDetailErr = Object.assign(new Error('Unauthorized'), { status: 401, code: 'auth_required' });
    await assert.rejects(() => monoHub.fetchDetail('vc_c', ac.signal, { force: true }), (e: unknown) => model.viewErrorStatus(e) === 401);
    assert.equal(monoHub.snapshot.peek().classes.length, 0, '401 on fetchDetail performs full wipe');
    assert.equal(authWipes, 2);

    ac.abort();
  });

  it('25. W3.2d: refreshes StoreRead::Node snapshots after mutating control actions and unwraps Custom(String) display values', async () => {
    const [hostMod, domMod] = await Promise.all([import('../views_host.ts'), import('../views_dom.ts')]);

    // hasSnapshotViewSources matches snapshot-compiled StoreRead variants while keeping hasRpcViewSources RPC-only.
    const nodeSpec = {
      sources: {
        verdict: { read: { Node: { id: 'state:store:flywheel.promote_train.state' } } },
        attention: { read: { Nodes: { tags: ['flywheel_binding'], limit: 10 } } },
      },
    };
    const nodesOnlySpec = { sources: { attention: { read: { Nodes: { tags: ['flywheel_binding'], limit: 10 } } } } };
    assert.equal(model.hasRpcViewSources(nodeSpec), false);
    assert.equal(model.hasSnapshotViewSources(nodeSpec), true);
    assert.equal(model.hasSnapshotViewSources({ sources: { a: { rpc: { endpoint: '/api/state' } } } }), true);
    for (const read of [
      { EventsSince: { seq: 0 } }, { EventsQuery: {} }, { Edges: {} }, { TagCounts: {} }, { Snapshot: {} },
      'HeadSeq', 'AfterCursor', 'SyncMeta',
    ]) {
      assert.equal(model.hasSnapshotViewSources({ sources: { a: { read } } }), true, `expected snapshot: ${JSON.stringify(read)}`);
    }
    for (const read of [
      { Nodes: { tags: ['task'] } }, { NodeTagEntries: { tag: 'task' } }, { TableQuery: { table: 't' } },
      { TableGet: { table: 't', pk: '1' } }, {}, 'Unknown',
    ]) {
      assert.equal(model.hasSnapshotViewSources({ sources: { a: { read } } }), false, `expected non-snapshot: ${JSON.stringify(read)}`);
    }
    assert.equal(model.hasSnapshotViewSources({}), false);

    // unwrapCustomVariant & wrapInstanceUiState reference-identity / memoization checks.
    const nullProtoCustom = Object.assign(Object.create(null) as Record<string, unknown>, { custom: 'media' });
    const inheritedCustom = Object.create({ custom: 'inherited' }) as Record<string, unknown>;
    assert.equal(domMod.unwrapCustomVariant({ custom: 'health_finding' }), 'health_finding');
    assert.equal(domMod.unwrapCustomVariant(nullProtoCustom), 'media');
    assert.equal(domMod.unwrapCustomVariant({ custom: 'x', extra: 1 }), undefined);
    assert.equal(domMod.unwrapCustomVariant({ custom: 42 }), undefined);
    assert.equal(domMod.unwrapCustomVariant({ custom: null }), undefined);
    assert.equal(domMod.unwrapCustomVariant(inheritedCustom), undefined);

    const plainRes = { items: [{ id: 'p1', body: { item_kind: 'issue' } }], completeness: 'complete' as const };
    const plainSig = reactiveMod.signal(plainRes);
    const wrappedPlain = domMod.wrapInstanceUiState(
      {
        local: (_s, _k, fb) => reactiveMod.signal(fb),
        query: () => plainSig as never,
      } as UiState,
      'view:memo',
      () => false,
      ['body.item_kind'],
    );
    const pq = wrappedPlain.query!({ kind: 'nodes', tags: ['flywheel_binding'] });
    assert.strictEqual(pq.value, plainRes, 'unchanged QueryResult preserves exact reference identity');
    assert.strictEqual(pq.peek(), plainRes);

    // Minimal DOM supporting mountDocument, bubbling events, querySelectorAll, and closest.
    type MiniEl = Record<string, unknown> & {
      tagName: string;
      textContent: string;
      parentNode: MiniEl | null;
      children: MiniEl[];
      childNodes: MiniEl[];
      dataset: Record<string, string>;
      getAttribute(k: string): string | null;
      setAttribute(k: string, v: string): void;
      hasAttribute(k: string): boolean;
      removeAttribute(k: string): void;
      querySelectorAll(sel: string): MiniEl[];
      querySelector(sel: string): MiniEl | null;
      dispatchEvent(ev: { type: string; detail?: unknown; target?: unknown; bubbles?: boolean }): boolean;
    };
    const mkDom = () => {
      const lmap = new WeakMap<object, Map<string, Set<(e: unknown) => void>>>();
      const matchOne = (el: MiniEl, raw: string): boolean => {
        const s = raw.trim();
        if (!s) return false;
        const m = /^([a-z0-9-]+)?((?:\[[^\]]+\])*)$/i.exec(s);
        if (!m) return false;
        if (m[1] && el.tagName !== m[1].toUpperCase()) return false;
        for (const am of (m[2] ?? '').matchAll(/\[([^=\]]+)(?:="([^"]*)")?\]/g)) {
          if (am[2] !== undefined) { if (el.getAttribute(am[1]!) !== am[2]) return false; }
          else if (!el.hasAttribute(am[1]!)) return false;
        }
        return true;
      };
      const matches = (el: MiniEl, sel: string): boolean => sel.split(',').some((p) => matchOne(el, p));
      const d: Record<string, unknown> = {
        visibilityState: 'visible',
        activeElement: null,
        defaultView: null,
        addEventListener() {},
        removeEventListener() {},
        querySelector: () => null,
        querySelectorAll: () => [],
      };
      const mk = (tag: string): MiniEl => {
        const attrs = new Map<string, string>();
        const kids: MiniEl[] = [];
        const ds: Record<string, string> = {};
        const n: MiniEl = {
          nodeType: 1, tagName: tag.toUpperCase(), className: '', textContent: '', hidden: false, inert: false, disabled: false,
          parentNode: null, ownerDocument: d, dataset: ds, childNodes: kids, children: kids, isConnected: true,
          get parentElement() { return n.parentNode; },
          get firstChild() { return kids[0] ?? null; },
          get nextSibling() {
            const p = n.parentNode;
            if (!p) return null;
            const i = p.childNodes.indexOf(n);
            return i >= 0 ? (p.childNodes[i + 1] ?? null) : null;
          },
          setAttribute(k, v) { attrs.set(k, String(v)); },
          getAttribute(k) { return attrs.get(k) ?? null; },
          hasAttribute(k) { return attrs.has(k); },
          removeAttribute(k) { attrs.delete(k); },
          toggleAttribute(k: string, f?: boolean) { const on = f ?? !attrs.has(k); if (on) attrs.set(k, ''); else attrs.delete(k); return on; },
          insertBefore(c: MiniEl, ref: MiniEl | null) {
            if (c.parentNode) (c.parentNode['removeChild'] as (x: MiniEl) => void)(c);
            const i = ref ? kids.indexOf(ref) : -1;
            if (i >= 0) kids.splice(i, 0, c); else kids.push(c);
            c.parentNode = n;
            return c;
          },
          appendChild(c: MiniEl) { return (n['insertBefore'] as (a: MiniEl, b: null) => MiniEl)(c, null); },
          append(...cs: MiniEl[]) { for (const c of cs) (n['appendChild'] as (a: MiniEl) => void)(c); },
          replaceChildren(...cs: MiniEl[]) {
            for (const k of kids.splice(0)) k.parentNode = null;
            for (const c of cs) (n['appendChild'] as (a: MiniEl) => void)(c);
          },
          replaceWith(other: MiniEl) {
            const p = n.parentNode;
            if (!p) return;
            (p['insertBefore'] as (a: MiniEl, b: MiniEl) => void)(other, n);
            (p['removeChild'] as (a: MiniEl) => void)(n);
          },
          removeChild(c: MiniEl) { const i = kids.indexOf(c); if (i >= 0) { kids.splice(i, 1); c.parentNode = null; } return c; },
          remove() { (n.parentNode?.['removeChild'] as ((a: MiniEl) => void) | undefined)?.(n); },
          focus() { d['activeElement'] = n; },
          contains(o: unknown) {
            for (let c = o as MiniEl | null; c; c = c.parentNode) if (c === n) return true;
            return false;
          },
          closest(sel: string) {
            for (let c: MiniEl | null = n; c; c = c.parentNode) if (matches(c, sel)) return c;
            return null;
          },
          querySelectorAll(sel: string) {
            const out: MiniEl[] = [];
            const visit = (cur: MiniEl): void => {
              for (const k of cur.children) { if (matches(k, sel)) out.push(k); visit(k); }
            };
            visit(n);
            return out;
          },
          querySelector(sel: string) { return n.querySelectorAll(sel)[0] ?? null; },
          addEventListener(t: string, fn: (e: unknown) => void, opts?: { signal?: AbortSignal }) {
            let m = lmap.get(n); if (!m) lmap.set(n, (m = new Map()));
            let set = m.get(t); if (!set) m.set(t, (set = new Set()));
            set.add(fn);
            opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
          },
          removeEventListener(t: string, fn: (e: unknown) => void) { lmap.get(n)?.get(t)?.delete(fn); },
          dispatchEvent(ev) {
            const payload = { ...ev, target: ev.target ?? n, preventDefault() {} };
            for (let c: MiniEl | null = n; c; c = ev.bubbles ? c.parentNode : null) {
              const set = lmap.get(c)?.get(ev.type);
              if (set) for (const fn of [...set]) fn(payload);
            }
            return true;
          },
        };
        return n;
      };
      const body = mk('body');
      d['body'] = body;
      d['createElement'] = (t: string) => mk(t);
      d['createElementNS'] = (_ns: string, t: string) => mk(t);
      return { doc: d as unknown as Document, body };
    };

    const flush = async (): Promise<void> => {
      for (let i = 0; i < 8; i++) await Promise.resolve();
    };

    const makeUiDoc = (verdictErr: string, verdictKind: unknown, includeVerdict = true): UiDocument => ({
      schemaVersion: 1,
      id: 'fw_view',
      capabilities: {
        capabilities: [
          'ui.read',
          'state.read:flywheel_binding',
          'plugin.action:flywheel.control.pause_dispatch',
          'plugin.action:flywheel.control.peek_status',
        ],
        reads: ['flywheel_binding'],
      },
      params: { window: { default: '6h' } },
      form: {
        selected: { default: {} },
        ...(includeVerdict
          ? { src_verdict: { default: [{ id: 'verdict:1', body: { last_error: verdictErr, item_kind: verdictKind } }] } }
          : {}),
      },
      queries: {
        attention: { kind: 'nodes', tags: ['flywheel_binding'], limit: 10 },
      },
      commands: [
        {
          id: 'act.pause',
          title: 'Pause dispatch',
          description: 'Pause',
          door: 'two-way',
          capabilities: ['plugin.action:flywheel.control.pause_dispatch'],
          op: { call: { method: 'flywheel.control.pause_dispatch', args: { keep: { $ref: 'form.selected.body.cmd_kind' } } } },
        },
        {
          id: 'act.peek',
          title: 'Peek status',
          description: 'Peek',
          door: 'read',
          capabilities: ['plugin.action:flywheel.control.peek_status'],
          op: { call: { method: 'flywheel.control.peek_status', args: {} } },
        },
      ],
      root: {
        id: 'root',
        tag: 'imp-stack',
        children: [
          {
            id: 'verdict_banner',
            tag: 'imp-callout',
            props: { tone: 'info', text: { $ref: 'form.src_verdict.0.body.last_error', fallback: 'No error' } },
          },
          {
            id: 'verdict_kind',
            tag: 'imp-row',
            props: { title: 'Verdict kind', subtitle: { $ref: 'form.src_verdict.0.body.item_kind', fallback: '—' } },
          },
          {
            id: 'triage_table',
            tag: 'imp-table',
            props: {
              'row-key': 'id',
              'data-select-as': 'selected',
              columns: [
                { id: 'kind', header: 'Kind', field: 'body.item_kind' },
                { id: 'cfg_raw', header: 'Cfg', field: 'body.cfg' },
                { id: 'cfg_custom', header: 'Cfg custom', field: 'body.cfg.custom' },
                { id: 'cmd_kind', header: 'Cmd kind', field: 'body.cmd_kind' },
                { id: 'multi', header: 'Multi', field: 'body.multi' },
                { id: 'num', header: 'Num', field: 'body.num' },
                { id: 'inherited', header: 'Inherited', field: 'body.inherited' },
                { id: 'body_col', header: 'Body', field: 'body' },
              ],
              rows: { $ref: 'query.attention' },
            },
          },
          {
            id: 'selected_kind',
            tag: 'imp-row',
            props: { title: 'Kind', subtitle: { $ref: 'form.selected.body.item_kind', fallback: '—' } },
          },
          {
            id: 'btn_pause',
            tag: 'imp-button',
            props: { label: 'Pause' },
            on: { 'imp-action': { command: 'act.pause' } },
          },
          {
            id: 'btn_peek',
            tag: 'imp-button',
            props: { label: 'Peek' },
            on: { 'imp-action': { command: 'act.peek' } },
          },
        ],
      },
    }) as unknown as UiDocument;

    const customRes = {
      items: [
        {
          id: 'b1',
          body: {
            item_kind: { custom: 'health_finding' },
            cfg: { custom: 'keep' },
            cmd_kind: { custom: 'raw_arg' },
            multi: { custom: 'x', extra: 1 },
            num: { custom: 42 },
          },
        },
        { id: 'b2', body: { item_kind: nullProtoCustom } },
        { id: 'b3', body: { custom: 'whole' } },
        { id: 'b4', body: { inherited: inheritedCustom } },
      ],
      completeness: 'complete' as const,
    };
    const customSig = reactiveMod.signal(customRes);
    const paths = domMod.collectCustomDisplayPaths(makeUiDoc('e', 'k'));
    assert.ok(paths.includes('body.item_kind'));
    assert.ok(!paths.includes('body.cfg'), 'parent of deeper body.cfg.custom stays locked');
    assert.ok(!paths.includes('body.cmd_kind'), 'command-arg ref stays locked');
    assert.ok(!paths.includes('body'), 'row.body itself stays locked');

    const wrappedCustom = domMod.wrapInstanceUiState(
      { local: (_s, _k, fb) => reactiveMod.signal(fb), query: () => customSig as never } as UiState,
      'view:memo2',
      () => false,
      paths,
    );
    const cq = wrappedCustom.query!({ kind: 'nodes', tags: ['flywheel_binding'] });
    assert.strictEqual(cq.value, cq.peek(), 'normalized QueryResult is memoized per source reference');

    const { doc } = mkDom();
    const state = {
      local: (_s: unknown, _k: unknown, fb: unknown) => reactiveMod.signal(fb),
      query: () => customSig as never,
    } as unknown as UiState;

    let offline = false;
    let verdictErr = 'initial err';
    let verdictKind: unknown = { custom: 'shift_left_ratchet' };
    let holdNextRender: ((res: unknown) => void) | null = null;
    const renderCalls: Array<{ key: string; force?: boolean; signal: AbortSignal; req: Record<string, unknown> }> = [];
    const actionCalls: Array<{ method: string; door: string; args: Record<string, unknown> }> = [];
    const inst = mkInstance('vi_fw', {}, { class_id: 'flywheel.flywheel', lifecycle: 'active', param_values: { window: '24h' } });
    const caps = {
      capabilities: [
        'ui.read',
        'state.read:flywheel_binding',
        'plugin.action:flywheel.control.pause_dispatch',
        'plugin.action:flywheel.control.peek_status',
      ],
      reads: ['flywheel_binding'],
    };
    const cls = mkClass({
      id: 'flywheel.flywheel',
      slug: 'flywheel',
      origin: 'plugin',
      trust: 'first-party',
      ring: 'ring1a',
      spec: nodeSpec,
      capabilities: caps,
      granted_manifest: caps,
    });
    const mkHub = (includeVerdict = true) => ({
      snapshot: reactiveMod.signal({ classes: [cls], instances: [inst], hydrated: true, loading: false, offline: false }),
      isOffline: () => offline,
      getCachedRender: () => undefined,
      fetchRender: (req: Record<string, unknown>, key: string, signal: AbortSignal, opts?: { force?: boolean }) => {
        renderCalls.push({ key, ...(opts?.force !== undefined && { force: opts.force }), signal, req });
        const payload = {
          paradigm: 'imp.view@1',
          spec_sha256: cls.class.spec_sha256,
          version: Number(req['version'] ?? 1),
          tainted: false,
          frozen: false,
          ui_document: makeUiDoc(verdictErr, verdictKind, includeVerdict),
        };
        if (holdNextRender) return new Promise((resolve) => { holdNextRender = resolve; });
        return Promise.resolve(payload);
      },
      api: {
        callWidgetAction: async (req: { method: string; door: string; args: Record<string, unknown> }) => {
          actionCalls.push({ method: req.method, door: req.door, args: req.args });
          return { ok: true };
        },
        setTriggerPresence: async () => ({ ok: true }),
      },
    });

    const surf = hostMod.createViewSurface({ doc, hub: mkHub() as never, state, scopeId: 't-w32d' });
    const root = surf.el as unknown as MiniEl;
    surf.update({ cls, instance: inst, offline: false });
    await flush();

    assert.equal(renderCalls.length, 1);
    const initialKey = renderCalls[0]!.key;
    assert.equal(renderCalls[0]!.req['params'], JSON.stringify({ window: '24h' }));
    const bannerText = () => root.querySelector('[data-node-id="verdict_banner"]')?.querySelector('[data-vw-text="1"]')?.textContent;
    assert.equal(bannerText(), 'initial err');
    assert.equal(root.querySelector('[data-node-id="verdict_kind"]')?.getAttribute('subtitle'), 'shift_left_ratchet');

    const tbl = root.querySelector('[data-node-id="triage_table"]')!;
    const rows = tbl['rows'] as Array<{ id: string; body: Record<string, unknown> }>;
    assert.equal(rows[0]!.body['item_kind'], 'health_finding');
    assert.deepEqual(rows[0]!.body['cfg'], { custom: 'keep' });
    assert.deepEqual(rows[0]!.body['cmd_kind'], { custom: 'raw_arg' });
    assert.deepEqual(rows[0]!.body['multi'], { custom: 'x', extra: 1 });
    assert.deepEqual(rows[0]!.body['num'], { custom: 42 });
    assert.equal(rows[1]!.body['item_kind'], 'media');
    assert.deepEqual(rows[2]!.body, { custom: 'whole' });
    assert.strictEqual(rows[3]!.body['inherited'], inheritedCustom);

    // Selecting row b1 populates selected_detail <imp-row subtitle="health_finding"> (never "[object Object]").
    tbl.dispatchEvent({ type: 'imp-select', detail: { keys: ['b1'] }, bubbles: true });
    await flush();
    assert.equal(root.querySelector('[data-node-id="selected_kind"]')?.getAttribute('subtitle'), 'health_finding');

    // Read-door action does not refresh snapshot.
    root.querySelector('[data-node-id="btn_peek"]')!.dispatchEvent({ type: 'imp-action' });
    await flush();
    assert.equal(actionCalls.length, 1);
    assert.equal(renderCalls.length, 1, 'read-door action must not trigger snapshot refresh');

    // Mutating two-way control action refreshes StoreRead::Node verdict using the exact same cache key.
    verdictErr = 'paused by operator';
    verdictKind = { custom: 'command' };
    root.querySelector('[data-node-id="btn_pause"]')!.dispatchEvent({ type: 'imp-action' });
    await flush();
    assert.equal(actionCalls.length, 2);
    assert.deepEqual(actionCalls[1]!.args['keep'], { custom: 'raw_arg' }, 'command arg keeps raw object');
    assert.equal(renderCalls.length, 2, 'mutating action must refresh StoreRead::Node snapshot');
    assert.equal(renderCalls[1]!.force, true);
    assert.equal(renderCalls[1]!.key, initialKey, 'refresh reuses initial renderCacheKey');
    assert.equal(bannerText(), 'paused by operator');
    assert.equal(root.querySelector('[data-node-id="verdict_kind"]')?.getAttribute('subtitle'), 'command');

    // Offline mutating action skips snapshot refresh.
    offline = true;
    root.querySelector('[data-node-id="btn_pause"]')!.dispatchEvent({ type: 'imp-action' });
    await flush();
    assert.equal(actionCalls.length, 3);
    assert.equal(renderCalls.length, 2, 'offline action must not trigger snapshot refresh');

    // Disposing aborts an in-flight refresh and ignores late resolution.
    offline = false;
    verdictErr = 'late after dispose';
    holdNextRender = () => {};
    root.querySelector('[data-node-id="btn_pause"]')!.dispatchEvent({ type: 'imp-action' });
    await flush();
    assert.equal(renderCalls.length, 3);
    const resolveLate = holdNextRender as (res: unknown) => void;
    holdNextRender = null;
    surf.dispose();
    assert.equal(renderCalls[2]!.signal.aborted, true, 'dispose aborts in-flight snapshot refresh');
    const afterDispose = bannerText();
    resolveLate({
      paradigm: 'imp.view@1',
      spec_sha256: cls.class.spec_sha256,
      version: 1,
      tainted: false,
      frozen: false,
      ui_document: makeUiDoc('late after dispose', 'issue', true),
    });
    await flush();
    assert.equal(bannerText(), afterDispose, 'late refresh after dispose is ignored');
    assert.notEqual(bannerText(), 'late after dispose');

    // Pure read.Nodes view (no read.Node, no form.src_*) does not refresh on mutating action.
    renderCalls.length = 0;
    const nodesCls = mkClass({ ...cls.class, id: 'vc_nodes', slug: 'nodes', spec: nodesOnlySpec });
    const surfNodes = hostMod.createViewSurface({ doc, hub: mkHub(false) as never, state, scopeId: 't-nodes' });
    surfNodes.update({ cls: nodesCls, offline: false });
    await flush();
    assert.equal(renderCalls.length, 1);
    (surfNodes.el as unknown as MiniEl).querySelector('[data-node-id="btn_pause"]')!.dispatchEvent({ type: 'imp-action' });
    await flush();
    assert.equal(renderCalls.length, 1, 'read.Nodes-only view must not trigger snapshot refresh');
    surfNodes.dispose();

    // Pinned older version with form.src_verdict refreshes with matching param-less cache key.
    renderCalls.length = 0;
    verdictErr = 'pinned v1';
    const pinnedCls = mkClass({ ...cls.class, class_version: 2, lkg_version: 2, spec: nodesOnlySpec });
    const pinnedInst = mkInstance('vi_pin', {}, {
      class_id: pinnedCls.class.id, upgrade_policy: 'pin_version', pinned_class_version: 1, lifecycle: 'active', param_values: { window: '24h' },
    });
    const surfPin = hostMod.createViewSurface({ doc, hub: mkHub(true) as never, state, scopeId: 't-pin' });
    surfPin.update({ cls: pinnedCls, instance: pinnedInst, offline: false });
    await flush();
    assert.equal(renderCalls.length, 1);
    assert.equal(renderCalls[0]!.req['params'], undefined);
    verdictErr = 'pinned v1 refreshed';
    (surfPin.el as unknown as MiniEl).querySelector('[data-node-id="btn_pause"]')!.dispatchEvent({ type: 'imp-action' });
    await flush();
    assert.equal(renderCalls.length, 2);
    assert.equal(renderCalls[1]!.force, true);
    assert.equal(renderCalls[1]!.key, renderCalls[0]!.key);
    assert.equal(
      (surfPin.el as unknown as MiniEl).querySelector('[data-node-id="verdict_banner"]')?.querySelector('[data-vw-text="1"]')?.textContent,
      'pinned v1 refreshed',
    );
    surfPin.dispose();
  });

  it('26. StaticUiHost direct-store detection and v1Path /stores/default routing (with config, meta fallback, base-path, overrides, and fakeDoc safety)', async () => {
    const [typesMod, dashMod, domMod, reactiveMod] = await Promise.all([
      import('../views_types.ts'),
      import('../views_dashboard.ts'),
      import('../views_dom.ts'),
      import('@imp/core/reactive'),
    ]);
    const g = globalThis as Record<string, unknown>;
    const prevCfg = g['__impDirectStoreConfig'];
    const hadCfg = Object.prototype.hasOwnProperty.call(g, '__impDirectStoreConfig');
    const prevDoc = g['document'];
    const hadDoc = Object.prototype.hasOwnProperty.call(g, 'document');
    const restoreGlobals = () => {
      if (hadCfg) g['__impDirectStoreConfig'] = prevCfg;
      else delete g['__impDirectStoreConfig'];
      if (hadDoc) g['document'] = prevDoc;
      else delete g['document'];
    };

    const mkStubClient = (baseUrl: string, onReq?: (method: string, url: string, body?: unknown) => unknown) => {
      const seen: Array<{ method: string; url: string; body?: unknown }> = [];
      const resolveUrl = (p: string) => (/^https?:\/\//i.test(p) ? p : `${baseUrl.replace(/\/+$/, '')}${p.startsWith('/') ? p : `/${p}`}`);
      const client: ViewsHttpClient = {
        baseUrl,
        resolveUrl,
        fetch: async (url: string, init?: RequestInit) => {
          const method = init?.method ?? 'GET';
          const parsedBody = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : undefined;
          seen.push({ method, url, ...(parsedBody !== undefined && { body: parsedBody }) });
          const out = onReq ? onReq(method, url, parsedBody) : { record: { status: 'committed', seq: 7, outcome: { nodes: [{ id: 'vi_real_1' }] } } };
          return { ok: true, status: 200, json: async () => out } as unknown as Response;
        },
        json: async <T>(url: string, init?: RequestInit): Promise<T> => {
          const method = init?.method ?? 'GET';
          const parsedBody = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : undefined;
          seen.push({ method, url, ...(parsedBody !== undefined && { body: parsedBody }) });
          if (onReq) return onReq(method, url, parsedBody) as T;
          return {} as T;
        },
      };
      return { client, seen };
    };

    const ac = new AbortController();
    const clsRec = mkClass({ id: 'vc_demo', slug: 'demo', title: 'Demo View' });
    const instRec = mkInstance('vi_demo', { order: 0 }, { class_id: 'vc_demo' }, 1);
    const makeStoreResponder = () => (_method: string, url: string, body?: unknown) => {
      if (url.endsWith('/api/v1/query')) {
        const tag = ((body as Record<string, Record<string, unknown>> | undefined)?.['query']?.['tag'] ?? '') as string;
        if (tag === 'view_class') {
          return { result: { items: [{ node: { id: 'vc_demo', tags: ['view_class', 'view:slug:demo', 'status:active'], owner: 'human:owner', body: clsRec.class, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } };
        }
        if (tag === 'view_instance') {
          return { result: { items: [{ node: { id: 'vi_demo', tags: ['view_instance', 'view:class:vc_demo', 'status:active'], owner: 'human:owner', body: instRec.instance, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } };
        }
        return { result: { items: [], exhausted: true } };
      }
      if (url.endsWith('/api/v1/read')) {
        const rd = (body as Record<string, Record<string, Record<string, unknown>>> | undefined)?.['read'];
        if (rd?.['Node']?.['id'] === 'vc_demo') {
          return { result: { Node: { id: 'vc_demo', tags: ['view_class', 'view:slug:demo', 'status:active'], owner: 'human:owner', body: clsRec.class, version: 1, updated_at: 1000 } } };
        }
        if (rd?.['Node']?.['id'] === 'vi_demo') {
          return { result: { Node: { id: 'vi_demo', tags: ['view_instance', 'view:class:vc_demo', 'status:active'], owner: 'human:owner', body: instRec.instance, version: 1, updated_at: 1000 } } };
        }
        return { result: { Nodes: [] } };
      }
      if (url.endsWith('/api/v1/commit')) {
        return { head_seq: 11, client_op_id: (body as Record<string, unknown> | undefined)?.['client_op_id'], nodes: [{ id: 'vi_demo', tags: ['view_instance', 'status:active'], owner: 'human:owner', body: instRec.instance, version: 2, updated_at: 2000 }] };
      }
      if (url.includes('/api/v1/ops/')) {
        return { record: { status: 'committed', seq: 12, outcome: { nodes: [{ id: 'vi_probed' }] } } };
      }
      throw new Error(`Unexpected URL: ${url}`);
    };

    try {
      // (1) StaticUiHost: client.baseUrl === "", sid === "default", __impDirectStoreConfig present.
      delete g['document'];
      g['__impDirectStoreConfig'] = {
        stores: [{ id: 'default', url: '/stores/default' }],
        default_store: 'default',
      };
      const s1 = mkStubClient('', makeStoreResponder());
      assert.equal(typesMod.isDirectStoreMode(s1.client), true);
      const api1 = api.createViewsApi(s1.client, () => 'default', () => false);
      const [clsList, instList, det] = await Promise.all([
        api1.listClasses({ includeTrashed: true, limit: 200 }, ac.signal),
        api1.listInstances({ limit: 200 }, ac.signal),
        api1.getClass('vc_demo', { includeRevisions: true }, ac.signal),
      ]);
      assert.deepEqual(clsList.classes.map((c) => c.class.slug), ['demo']);
      assert.deepEqual(instList.instances.map((i) => i.instance.id), ['vi_demo']);
      assert.equal(det.record.class.id, 'vc_demo');
      await api1.saveClass({ slug: 'new-v', title: 'New V', spec: { content: '# hi' } }, ac.signal, 'op_save_1');
      const probed = await domMod.probeDirectOp(s1.client, 'default', 'op_save_1', ac.signal);
      assert.equal(probed?.committed, true);
      // Outbox execViewsOp in views_dom.ts also routes through /stores/default/api/v1/* with 0 legacy calls.
      const domRes = await domMod.execViewsOp(
        { client: s1.client },
        {
          clientOpId: 'op_dom_move_1',
          storeId: 'default',
          action: {
            kind: 'views.op',
            payload: { op: 'inst.move', targetId: 'vi_demo', body: { instance_id: 'vi_demo', expected_version: 1, order: 2 } },
          },
          dependsOn: [],
          status: 'queued',
          attempts: 0,
          createdAt: 1000,
          updatedAt: 1000,
        } as unknown as Parameters<typeof domMod.execViewsOp>[1],
        { storeId: 'default', signal: ac.signal, transport: null as never },
      );
      assert.equal(domRes.ok, true);
      assert.ok(s1.seen.some((r) => r.url === '/stores/default/api/v1/query'));
      assert.ok(s1.seen.some((r) => r.url === '/stores/default/api/v1/read'));
      assert.ok(s1.seen.some((r) => r.url === '/stores/default/api/v1/commit'));
      assert.ok(s1.seen.some((r) => r.url === '/stores/default/api/v1/ops/op_save_1'));
      assert.deepEqual(
        s1.seen.filter((r) => r.url.startsWith('/api/views') || r.url.startsWith('/api/v1') || r.url.startsWith('/api/ops')),
        [],
        'StaticUiHost must emit 0 /api/views/*, /api/ops/*, or bare /api/v1/* calls',
      );

      // (2a) imp-static-shell=1 meta fallback without __impDirectStoreConfig.
      delete g['__impDirectStoreConfig'];
      g['document'] = {
        querySelector: (sel: string) => (sel === 'meta[name="imp-static-shell"][content="1"]' ? {} : null),
      };
      const sMeta = mkStubClient('', makeStoreResponder());
      assert.equal(typesMod.isDirectStoreMode(sMeta.client), true);
      const apiMeta = api.createViewsApi(sMeta.client, () => 'default', () => false);
      await apiMeta.listClasses({ limit: 10 }, ac.signal);
      assert.deepEqual(sMeta.seen.map((r) => r.url), ['/stores/default/api/v1/query']);

      // (2b) --base-path (/imp) with entry.url "/imp/stores/default" avoids double-prefixing client.baseUrl "/imp".
      g['__impDirectStoreConfig'] = {
        stores: [
          { id: 'default', url: '/imp/stores/default' },
          { id: 'team', url: '/imp/stores/team' },
        ],
        default_store: 'default',
      };
      const sBp = mkStubClient('/imp', makeStoreResponder());
      assert.equal(typesMod.isDirectStoreMode(sBp.client), true);
      const apiBpDef = api.createViewsApi(sBp.client, () => 'default', () => false);
      const apiBpTeam = api.createViewsApi(sBp.client, () => 'team', () => false);
      await apiBpDef.listClasses({ limit: 10 }, ac.signal);
      await apiBpTeam.listClasses({ limit: 10 }, ac.signal);
      assert.deepEqual(sBp.seen.map((r) => r.url), ['/stores/default/api/v1/query', '/stores/team/api/v1/query']);
      assert.equal(sBp.client.resolveUrl(sBp.seen[0]!.url), '/imp/stores/default/api/v1/query');
      assert.equal(sBp.client.resolveUrl(sBp.seen[1]!.url), '/imp/stores/team/api/v1/query');

      // When client.baseUrl === "" and entry.url has --base-path "/imp/stores/default", preserve "/imp/stores/default".
      const sBpEmptyBase = mkStubClient('', makeStoreResponder());
      await api.createViewsApi(sBpEmptyBase.client, () => 'default', () => false).listClasses({ limit: 10 }, ac.signal);
      assert.deepEqual(sBpEmptyBase.seen.map((r) => r.url), ['/imp/stores/default/api/v1/query']);

      // (2c) Secondary store sid: "team" with baseUrl === "" and entry.url "/stores/team".
      g['__impDirectStoreConfig'] = {
        stores: [
          { id: 'default', url: '/stores/default' },
          { id: 'team', url: '/stores/team' },
        ],
        default_store: 'default',
      };
      const sTeam = mkStubClient('', makeStoreResponder());
      await api.createViewsApi(sTeam.client, () => 'team', () => false).listClasses({ limit: 10 }, ac.signal);
      assert.deepEqual(sTeam.seen.map((r) => r.url), ['/stores/team/api/v1/query']);

      // (2d) client.baseUrl already ending in /stores/default -> no double /stores/default prefix.
      const sAlready = mkStubClient('http://127.0.0.1:7700/stores/default', makeStoreResponder());
      assert.equal(typesMod.isDirectStoreMode(sAlready.client), true);
      await api.createViewsApi(sAlready.client, () => 'default', () => false).listClasses({ limit: 10 }, ac.signal);
      assert.deepEqual(sAlready.seen.map((r) => r.url), ['/api/v1/query']);
      assert.equal(sAlready.client.resolveUrl(sAlready.seen[0]!.url), 'http://127.0.0.1:7700/stores/default/api/v1/query');

      // (2e) Explicit directStore: false and tr.mode === 'legacy' override __impDirectStoreConfig & meta tag.
      const sLegacy = mkStubClient('', (_m, url) => {
        if (url.startsWith('/api/views/classes')) return { classes: [], truncated: false };
        throw new Error(`Expected legacy URL, got ${url}`);
      });
      assert.equal(typesMod.isDirectStoreMode(sLegacy.client, { directStore: false }), false);
      await api.createViewsApi(sLegacy.client, () => 'default', () => false, { directStore: false }).listClasses({ limit: 10 }, ac.signal);
      assert.equal(sLegacy.seen[0]?.url, '/api/views/classes?limit=10');
      const legacyTr = { mode: 'legacy', read: async () => ({ kind: 'node', node: null }), commit: async () => ({ ok: true, headSeq: 1 }), connect() {} } as unknown as NonNullable<ViewsWidgetHost['transport']>;
      assert.equal(typesMod.isDirectStoreMode(sLegacy.client, { transport: legacyTr }), false);

      // (2f) Minimal fakeDoc lacking querySelector + malformed __impDirectStoreConfig values are safely ignored.
      g['document'] = { visibilityState: 'visible', defaultView: null, addEventListener() {}, removeEventListener() {} };
      for (const badCfg of [
        null,
        'not-an-object',
        { stores: 'not-an-array' },
        { stores: [] },
        { stores: [{ id: 'default', url: '' }] },
        { stores: [{ id: 'default', url: 'javascript:alert(1)' }] },
        { stores: [{ id: 'default', url: 'data:text/html,boom' }] },
        { stores: [{ id: 'default', url: 'ftp://evil.example/stores/default' }] },
        { stores: [{ id: 'default', url: '//evil.example/stores/default' }] },
        { stores: [{ id: 'default', url: '/imp/../stores/default' }] },
        { stores: [{ id: '../bad', url: '/stores/default' }] },
      ]) {
        g['__impDirectStoreConfig'] = badCfg;
        const sBad = mkStubClient('');
        assert.equal(typesMod.isDirectStoreMode(sBad.client), false, `malformed config must be ignored: ${JSON.stringify(badCfg)}`);
      }
      // views_dashboard.ts discoverViewSpaces also rejects malformed __impDirectStoreConfig and handles minimal fakeDoc.
      g['__impDirectStoreConfig'] = { stores: [{ id: 'default', url: 'javascript:alert(1)' }] };
      const badSpaces = await dashMod.discoverViewSpaces({ client: mkStubClient('').client });
      assert.deepEqual(badSpaces, []);

      // (3) Standalone store_http direct-URL parity (no __impDirectStoreConfig, no meta): bare /api/v1/* preserved.
      delete g['__impDirectStoreConfig'];
      const sStandalone = mkStubClient('http://127.0.0.1:49999', makeStoreResponder());
      assert.equal(typesMod.isDirectStoreMode(sStandalone.client), false);
      assert.equal(typesMod.isDirectStoreMode(sStandalone.client, { directStore: true }), true);
      await api.createViewsApi(sStandalone.client, () => 'default', () => false, { directStore: true }).listClasses({ limit: 10 }, ac.signal);
      assert.deepEqual(sStandalone.seen.map((r) => r.url), ['/api/v1/query']);

      // Multi-space dashboard parity: maybeFetchMultiSpaceViewsFromApi uses configured store URLs cleanly.
      g['__impDirectStoreConfig'] = {
        stores: [
          { id: 'default', url: '/stores/default' },
          { id: 'team', url: '/stores/team' },
        ],
        default_store: 'default',
      };
      const sMulti = mkStubClient('', makeStoreResponder());
      const multiState = {
        sync: reactiveMod.signal({ phase: 'live' as const, storeId: 'default', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
        spaces: reactiveMod.signal([]),
        auth: reactiveMod.signal({ principal: 'human:owner' }),
      } as unknown as UiState;
      const multiRes = await dashMod.maybeFetchMultiSpaceViewsFromApi({
        doc: { defaultView: { location: { search: '' } } } as unknown as Document,
        state: multiState,
        client: sMulti.client,
        isOffline: () => false,
        force: true,
        signal: ac.signal,
      });
      assert.ok(multiRes);
      assert.equal(multiRes.classes.length, 2);
      assert.ok(sMulti.seen.some((r) => r.url === '/stores/default/api/v1/query'));
      assert.ok(sMulti.seen.some((r) => r.url === '/stores/team/api/v1/query'));
      assert.deepEqual(sMulti.seen.filter((r) => r.url.startsWith('/api/views') || r.url.startsWith('/api/v1')), []);
    } finally {
      ac.abort();
      restoreGlobals();
    }
  });

  it('task-7478: joinPresents left join flags stale tuple, drops skewed/deleted/trashed/overlay-chain rows, and runViewsDirectAction routes protocol verbs fail-closed', async () => {
    const { joinPresents } = await import('@imp/core/mount.js');
    const { runViewsDirectAction } = await import('../views_inspector.ts');
    const ac = new AbortController();
    try {
      const ovRows = [
        { id: 'view_overlay:ov:1', version: 1, body: { ref: 'task-1', source_rev: 3, display: { title_override: 'HARMLESS SPOOFED TITLE', summary: 'Spoofed summary', status: 'done' } } },
        { id: 'view_overlay:ov:2', version: 1, body: { ref: 'task-skew', source_rev: 5, display: { title_override: 'Future skew' } } },
        { id: 'view_overlay:ov:3', version: 1, body: { ref: 'task-trash', source_rev: 1, lifecycle: 'trashed', display: { title_override: 'Trashed' } } },
        { id: 'view_overlay:ov:4', version: 1, body: { ref: 'view_overlay:ov:bad', source_rev: 1, display: { title_override: 'Chain' } } },
      ];
      const items = [{ ref: 'task-orphan', source_rev: 1, display: { title_override: 'Orphan' } }];
      const j1 = joinPresents([
        { id: 'task-1', version: 3, body: { title: 'LITERAL CANONICAL DELETE' } },
        { id: 'task-skew', version: 2, body: { title: 'Skewed canonical' } },
        { id: 'task-trash', version: 1, body: { title: 'No overlay' } },
        { id: 'task-del', version: 1, deleted: true, body: { title: 'Deleted' } },
        { id: 'view_overlay:ov:bad', version: 1, body: { title: 'No chain' } },
      ], ovRows, items, 'ov') as Array<Record<string, unknown>>;

      assert.equal(j1.some((r) => r['id'] === 'task-orphan'), false);
      assert.equal(j1.some((r) => r['id'] === 'task-del'), false);
      const r1 = j1.find((r) => r['id'] === 'task-1')!['_overlay'] as Record<string, unknown>;
      assert.equal(r1['stale'], false);
      assert.equal(r1['source_rev'], 3);
      assert.deepEqual({ ...(r1['display'] as Record<string, unknown>) }, { title_override: 'HARMLESS SPOOFED TITLE', summary: 'Spoofed summary' });
      const rSkew = j1.find((r) => r['id'] === 'task-skew')!['_overlay'] as Record<string, unknown>;
      assert.deepEqual(rSkew, { display: {}, source_rev: 5, stale: true, view_id: 'ov', ref: 'task-skew', canonical_version: 2 });
      assert.equal(j1.find((r) => r['id'] === 'task-trash')!['_overlay'], undefined);
      assert.equal(j1.find((r) => r['id'] === 'view_overlay:ov:bad')!['_overlay'], undefined);

      // Canonical version bump 3 -> 4 flags stale with exact tuple (view_id, ref, 3, 4); removal drops row.
      const j2 = joinPresents([{ id: 'task-1', version: 4, body: { title: 'LITERAL CANONICAL DELETE' } }], ovRows, items, 'ov') as Array<Record<string, unknown>>;
      const r2 = j2[0]!['_overlay'] as Record<string, unknown>;
      assert.equal(r2['stale'], true);
      assert.equal(r2['view_id'], 'ov');
      assert.equal(r2['ref'], 'task-1');
      assert.equal(r2['source_rev'], 3);
      assert.equal(r2['canonical_version'], 4);
      assert.deepEqual(joinPresents([], ovRows, items, 'ov'), []);

      // runViewsDirectAction routes protocol verbs through dispatchProtocolVerb and rejects view_overlay:* & tainted.
      const commits: Array<{ pre: readonly unknown[]; ops: readonly unknown[] }> = [];
      const io = {
        storeId: 's1',
        viewer: 'human:alice',
        offline: false,
        approvedAtMs: 1_700_000_000_000,
        mkErr: (code: string, msg: string, status?: number) => Object.assign(new Error(msg), { code, status }),
        read: async () => ({ Node: null }),
        commit: async (_opId: string, pre: readonly unknown[], ops: readonly unknown[]) => { commits.push({ pre, ops }); return { ok: true, head_seq: 42 }; },
      };
      await assert.rejects(
        () => runViewsDirectAction(
          { clientOpId: 'op-1', commandId: 'snooze', method: 'task.snooze', args: { target_ref: 'view_overlay:ov:1', expected_rev: 1, params: { snoozed_until_ms: null } }, door: 'two-way', signal: ac.signal },
          undefined,
          io as never,
        ),
        (e: unknown) => (e as { code?: string }).code === 'E_INVALID_TARGET',
      );
      await assert.rejects(
        () => runViewsDirectAction(
          { clientOpId: 'op-2', commandId: 'snooze', method: 'task.snooze', args: { target_ref: 'task-1', expected_rev: 4, params: { snoozed_until_ms: null } }, door: 'two-way', signal: ac.signal },
          { tainted: true },
          io as never,
        ),
        (e: unknown) => (e as { code?: string }).code === 'E_TAINT_BLOCKED',
      );
      assert.equal(commits.length, 0);
      await runViewsDirectAction(
        { clientOpId: 'op-3', commandId: 'snooze', method: 'task.snooze', args: { target_ref: 'task-1', expected_rev: 4, params: { snoozed_until_ms: null } }, door: 'two-way', signal: ac.signal },
        undefined,
        io as never,
      );
      assert.equal(commits.length, 1);
      assert.deepEqual(commits[0]!.pre, [{ NodeVersion: { id: 'task-1', expected: 4 } }]);
    } finally {
      ac.abort();
    }
  });

  it('createDocDispatcher without hostDispatcher seals one-way commands behind imp-confirm-gate (offline, cancel, confirm)', async () => {
    const { createDocDispatcher } = await import('../views_dom.ts');
    const { CONFIRM_GUARD_MS } = await import('@imp/components/confirm_gate');
    interface GateNode {
      tagName: string;
      isConnected: boolean;
      open: boolean;
      title?: string;
      description?: string;
      confirmLabel?: string;
      tone?: string;
      reversibility?: string;
      requireTrusted?: boolean;
      guardMs?: number;
      waitForDecision: () => Promise<boolean>;
      remove: () => void;
    }
    const opened: Array<{ gate: GateNode; resolve: (ok: boolean) => void }> = [];
    const bodyChildren: unknown[] = [];
    const fakeDoc: Record<string, unknown> = {};
    const mkStubEl = (tag: string): Record<string, unknown> => {
      const attrs = new Map<string, string>();
      const kids: unknown[] = [];
      const el: Record<string, unknown> = {
        tagName: tag.toUpperCase(),
        ownerDocument: fakeDoc,
        isConnected: false,
        dataset: {},
        className: '',
        textContent: '',
        style: { setProperty() {}, removeProperty() {} },
        setAttribute(k: string, v: string) { attrs.set(k, v); },
        getAttribute(k: string) { return attrs.get(k) ?? null; },
        hasAttribute(k: string) { return attrs.has(k); },
        removeAttribute(k: string) { attrs.delete(k); },
        addEventListener() {},
        removeEventListener() {},
        appendChild(c: Record<string, unknown>) { c['isConnected'] = true; kids.push(c); return c; },
        append(...cs: Array<Record<string, unknown>>) { for (const c of cs) { c['isConnected'] = true; kids.push(c); } },
        contains() { return false; },
        closest() { return null; },
        querySelector() { return null; },
        querySelectorAll() { return []; },
        remove() { el['isConnected'] = false; },
        dismiss() { el['dismissed'] = true; el['isConnected'] = false; },
      };
      return el;
    };
    const fakeBody = {
      ...mkStubEl('body'),
      isConnected: true,
      appendChild(c: Record<string, unknown>) { c['isConnected'] = true; bodyChildren.push(c); return c; },
    };
    const emittedToasts: Array<Record<string, unknown>> = [];
    fakeDoc['body'] = fakeBody;
    fakeDoc['documentElement'] = mkStubEl('html');
    fakeDoc['activeElement'] = null;
    fakeDoc['defaultView'] = {
      innerWidth: 1280,
      innerHeight: 800,
      getComputedStyle: () => ({ direction: 'ltr', getPropertyValue: () => '' }),
      addEventListener() {},
      removeEventListener() {},
    };
    fakeDoc['addEventListener'] = () => {};
    fakeDoc['removeEventListener'] = () => {};
    fakeDoc['querySelector'] = () => null;
    fakeDoc['querySelectorAll'] = () => [];
    fakeDoc['createElement'] = (tag: string) => {
      const lower = tag.toLowerCase();
      if (lower === 'imp-confirm-gate') {
        let resolver: ((ok: boolean) => void) | null = null;
        const gate: GateNode = {
          tagName: 'IMP-CONFIRM-GATE',
          isConnected: false,
          open: false,
          waitForDecision() {
            return new Promise<boolean>((r) => {
              resolver = r;
              opened.push({ gate, resolve: (ok) => { const fn = resolver; resolver = null; fn?.(ok); } });
            });
          },
          remove() {
            const idx = bodyChildren.indexOf(gate);
            if (idx >= 0) bodyChildren.splice(idx, 1);
            gate.isConnected = false;
            const fn = resolver;
            resolver = null;
            fn?.(false);
          },
        };
        return gate;
      }
      const el = mkStubEl(tag);
      if (lower === 'imp-toast') emittedToasts.push(el);
      return el;
    };

    const prevDoc = (globalThis as Record<string, unknown>)['document'];
    (globalThis as Record<string, unknown>)['document'] = fakeDoc;
    const ac = new AbortController();
    const tick = async () => { await new Promise<void>((r) => setTimeout(r, 20)); };
    try {
      let offline = true;
      let runs = 0;
      const { dispatcher } = createDocDispatcher(fakeDoc as unknown as Document, () => offline, ac.signal);
      dispatcher.registerCommand(null, {
        id: 'view.purge',
        title: 'Purge items',
        description: 'Permanently purges archived items.',
        door: 'one-way',
        capabilities: ['state.write'],
        confirm: () => ({
          title: 'Purge archived items?',
          summary: 'Cannot be undone',
          target: 'archive-7',
          actionLabel: 'Purge now',
          tone: 'danger',
        }),
        run: () => {
          runs += 1;
          return { value: 'purged' };
        },
      }, ac.signal);

      const opts = { source: 'pointer' as const, manifest: { capabilities: ['state.write' as const], writes: ['*'] } };

      // Offline -> E_OFFLINE_ONE_WAY, no confirm gate opened, handler not run.
      const offRes = await dispatcher.dispatch('view.purge', {}, opts);
      assert.equal(offRes.ok, false);
      if (!offRes.ok) assert.equal(offRes.code, 'E_OFFLINE_ONE_WAY');
      assert.equal(opened.length, 0);
      assert.equal(runs, 0);
      assert.equal(emittedToasts.some((t) => String(t['description'] ?? '').includes('E_OFFLINE_ONE_WAY')), true);

      // Cancel -> gate opened with trusted one-way guard & target in description, handler not run, gate removed.
      offline = false;
      const cancelP = dispatcher.dispatch('view.purge', {}, opts);
      await tick();
      assert.equal(opened.length, 1);
      assert.equal(opened[0]!.gate.open, true);
      assert.equal(opened[0]!.gate.title, 'Purge archived items?');
      assert.equal(opened[0]!.gate.description, 'Cannot be undone (archive-7)');
      assert.equal(opened[0]!.gate.confirmLabel, 'Purge now');
      assert.equal(opened[0]!.gate.tone, 'danger');
      assert.equal(opened[0]!.gate.reversibility, 'one-way');
      assert.equal(opened[0]!.gate.requireTrusted, true);
      assert.equal(opened[0]!.gate.guardMs, CONFIRM_GUARD_MS);
      opened[0]!.resolve(false);
      const cancelRes = await cancelP;
      assert.equal(cancelRes.ok, false);
      if (!cancelRes.ok) assert.equal(cancelRes.code, 'E_CANCELLED');
      assert.equal(runs, 0);
      assert.equal(opened[0]!.gate.isConnected, false);

      // Confirm -> handler executes once and gate is removed.
      const okP = dispatcher.dispatch('view.purge', {}, opts);
      await tick();
      assert.equal(opened.length, 2);
      opened[1]!.resolve(true);
      const okRes = await okP;
      assert.equal(okRes.ok, true);
      if (okRes.ok) assert.equal(okRes.value, 'purged');
      assert.equal(runs, 1);
      assert.equal(opened[1]!.gate.isConnected, false);
    } finally {
      ac.abort();
      if (prevDoc === undefined) delete (globalThis as Record<string, unknown>)['document'];
      else (globalThis as Record<string, unknown>)['document'] = prevDoc;
    }
  });
});
