// Unit & structural tests for plugins/views/ui (OSS-pure, zero cross-plugin imports,
// <= 12 KiB gz per JS module, <= 4 KiB gz views.css, PerTierLayoutDeltas, OD-6(B), offline gates).
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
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
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href, context);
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
  import('../../../../plugins/workbench/ui/index.ts'),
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

describe('plugins/views/ui — manifest, budgets, purity, domain model, and offline API', () => {
  it('1. registers views.{catalog,host,dashboard} lazily with declarative nav="primary" (nav_order=45) split page', () => {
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
      nav: 'primary',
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
    assert.equal(reg.byId.get('views')?.nav, 'primary');
    assert.equal(reg.byId.get('views')?.navOrder, 45);
    assert.equal(reg.byId.get('views')?.defaultPriority, 910);
    assert.equal(reg.byId.get('views')?.ariaLabel, 'Views');
    assert.equal(reg.byId.get('views')?.detailWidget, 'views.host');
    assert.deepEqual(reg.orderedNavPages.map((p) => p.id), ['chat', 'tasks', 'flywheel', 'agents', 'views', 'quota', 'settings']);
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

  it('2. enforces <= 12 KiB gz JS, <= 4 KiB gz CSS, sorted EMBEDDED_UI_ASSETS parity, and strict hygiene', () => {
    const distFiles = readdirSync(resolve(VIEWS_UI, 'dist')).filter((f) => f.endsWith('.js')).sort();
    assert.equal(distFiles.length, 10);
    const libRs = readFileSync(resolve(VIEWS_DIR, 'src/lib.rs'), 'utf8');
    const buildFile = readFileSync(resolve(VIEWS_DIR, 'BUILD'), 'utf8');
    for (const f of distFiles) {
      const bytes = readFileSync(resolve(VIEWS_UI, 'dist', f));
      const gz = gzipSync(bytes, { level: 9 }).byteLength;
      assert.ok(gz <= 12 * 1024, `dist/${f} is ${gz} B gz (> 12288 B)`);
      assert.ok(libRs.includes(`"ui/dist/${f}"`), `lib.rs missing ui/dist/${f}`);
      assert.ok(buildFile.includes(`"ui/dist/${f}"`), `BUILD missing ui/dist/${f}`);
    }
    const cssBuf = readFileSync(resolve(VIEWS_UI, 'views.css'));
    const cssGz = gzipSync(cssBuf, { level: 9 }).byteLength;
    assert.ok(cssGz <= 4 * 1024, `views.css is ${cssGz} B gz (> 4096 B)`);
    const css = cssBuf.toString('utf8');
    assert.match(css, /@layer widgets\b/);
    assert.doesNotMatch(css, /!important|#[0-9a-fA-F]{3,8}\b|\b100vw\b/);
    assert.doesNotMatch(css, /\b(?:margin|padding|border)-(?:left|right|top|bottom)\s*:/);
    assert.doesNotMatch(css, /\btext-align\s*:\s*(?:left|right)\b/);

    const embedded = [...libRs.matchAll(/\("([^"]+)",\s*include_bytes!\(/g)].map((m) => m[1]!);
    assert.deepEqual(embedded, [...embedded].sort());
    assert.ok(embedded.includes('plugin.toml') && embedded.includes('ui/views.css'));

    const tsFiles = readdirSync(VIEWS_UI).filter((f) => f.endsWith('.ts'));
    const todoRe = new RegExp(`:\\s*any\\b|\\bas\\s+any\\b|@ts-|${'TO' + 'DO'}\\b|§\\d`);
    for (const f of tsFiles) {
      const src = readFileSync(resolve(VIEWS_UI, f), 'utf8');
      assert.doesNotMatch(src, /from\s+['"][^'"]*plugins\//, `${f} has cross-plugin import`);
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
      'nav = "primary"',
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

    // Exhaustive scan: zero user-facing `class`/`classes` string literals across plugins/views/ui/*.ts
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
    assert.deepEqual(leaks, [], `user-facing class copy leaked in plugins/views/ui: ${leaks.join('; ')}`);

    // Exhaustive scan: only `workspace_repo` (repo-checkout origin) may mention `workspace` in plugins/views/ui/*.ts.
    const wsLeaks: string[] = [];
    for (const f of readdirSync(VIEWS_UI).filter((n) => n.endsWith('.ts')).sort()) {
      readFileSync(resolve(VIEWS_UI, f), 'utf8').split('\n').forEach((line, idx) => {
        if (/workspace/i.test(line.replaceAll('workspace_repo', ''))) wsLeaks.push(`${f}:${idx + 1}: ${line.trim()}`);
      });
    }
    assert.deepEqual(wsLeaks, [], `UI workspace reference leaked in plugins/views/ui: ${wsLeaks.join('; ')}`);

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
    // (mirrors backend surface check in plugins/views/src/lifecycle/instances.rs).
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

    // Static scan of every production mkButton(...) call across plugins/views/ui/*.ts.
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
});
