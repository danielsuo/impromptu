// Unit & structural tests for plugins/views/ui (OSS-pure, zero cross-plugin imports,
// <= 12 KiB gz per JS module, <= 4 KiB gz views.css, PerTierLayoutDeltas, OD-6(A), offline gates).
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
        workspace_id: 'default',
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

    let captured: { plugin: string; chrome?: readonly unknown[] } | null = null;
    viewsIdx.registerWorkbenchPlugin({
      registerPlugin(c) { captured = c; return () => {}; },
    });
    assert.deepEqual(captured, { plugin: 'views', chrome: [] });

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
      params: ['view_id', 'tab', 'section', 'origin', 'status', 'workspace', 'q'],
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
    assert.equal(distFiles.length, 9);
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

  it('4. enforces MAX_VIEW_SOURCES = 1 (OD-6(A)), capability/taint clamping, slug & deletability rules', () => {
    assert.equal(model.checkViewSourcesLimit('imp.view@1', { sources: {} }).ok, true);
    assert.equal(model.checkViewSourcesLimit('imp.view@1', { sources: { a: {} } }).ok, true);
    const over = model.checkViewSourcesLimit('imp.view@1', { sources: { a: {}, b: {} } });
    assert.equal(over.ok, false);
    if (!over.ok) assert.match(over.message, /E_MAX_VIEW_SOURCES/);
    assert.equal(model.checkViewSourcesLimit('imp.doc@1', { sources: { a: {}, b: {} } }).ok, true);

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
    assert.equal(calls.length, 0, 'zero network calls on offline one-way actions');

    // Offline hub hydrates from partitioned cache without issuing network calls.
    const stored = new Map<string, { payload: unknown; stale?: boolean }>();
    const cachedClass = mkClass({ slug: 'cached-view', title: 'Cached View' });
    stored.set('snap:views_catalog:proj-b', {
      payload: {
        v: 1,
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
    assert.equal(isRel({ kind: 'delta', txSeq: 4, lastSeq: 4, ops: [{ kind: 'table_put', row: { table: 'plugins', pk: 'tasks', cols: {} } }] }, known), false);
    assert.equal(isRel({ kind: 'delta', txSeq: 5, lastSeq: 5, ops: [{ kind: 'emit_event', eventKind: 'quota.updated', target: 'q' }] }, known), false);

    // Relevant deltas always match.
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

    // Already cached in IDB -> 0 network GETs, primes L1 for synchronous frame-0 mount.
    const cached = mkEnv();
    cached.pages.set('snap:views_catalog', {
      payload: { v: 1, saved_at_ms: 1, classes: [mkClass({ slug: 'from-idb' })], instances: [], rendered: {}, details: {} },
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
});
