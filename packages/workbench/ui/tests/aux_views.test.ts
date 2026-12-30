// Unit oracles for canonical [[ui.pages.aux_views]] parsing, strict read-only/taint clamping,
// lazy cold-boot exclusion of aux_views.js, declarative ViewSpec/UiDocument projection,
// non-recursive preserveDom mounting, and all 7 first-party aux-view snapshot builders (task-377).
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');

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
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const g = globalThis as Record<string, unknown>;
if (typeof g['HTMLElement'] === 'undefined') g['HTMLElement'] = class HTMLElement {};
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = { get: (n: string) => reg.get(n), define: (n: string, c: unknown) => { reg.set(n, c); } };
}

function collectStaticDistClosure(entryFile: string, distDir = resolve(WB_UI, 'dist')): Set<string> {
  const seen = new Set<string>();
  const queue = [entryFile];
  const staticRe = /(?:^|\n)\s*(?:import|export)\s+(?:[^'"\n]*?\s+from\s+)?['"](\.[^'"]+)['"]/g;
  while (queue.length > 0) {
    const cur = queue.shift()!;
    if (seen.has(cur)) continue;
    seen.add(cur);
    const src = readFileSync(resolve(distDir, cur), 'utf8');
    for (const m of src.matchAll(staticRe)) {
      let rel = m[1]!.replace(/^\.\//, '');
      if (!rel.endsWith('.js')) rel += '.js';
      if (existsSync(resolve(distDir, rel))) queue.push(rel);
    }
  }
  return seen;
}

describe('[[ui.pages.aux_views]] contract, lazy host & 7-view snapshots (task-377)', () => {
  it('1. validates auxViews fail-closed, strips non-Ring-1 imp.module@1, clamps caps strictly read-only & round-trips cache', async () => {
    const pages = await import('../pages.ts');
    assert.equal(pages.isReadOnlyAuxCapability('ui.read', true), true);
    assert.equal(pages.isReadOnlyAuxCapability('state.read:notes', true), true);
    assert.equal(pages.isReadOnlyAuxCapability('state.read:*', false), true);
    assert.equal(pages.isReadOnlyAuxCapability('state.read:*', true), false);
    assert.equal(pages.isReadOnlyAuxCapability('ui.navigate', true), false);
    assert.equal(pages.isReadOnlyAuxCapability('ui.navigate', false), false);
    assert.equal(pages.isReadOnlyAuxCapability('state.write:notes', false), false);
    assert.equal(pages.isReadOnlyAuxCapability('plugin.action:x', false), false);
    assert.deepEqual(pages.SETTINGS_AUX_VIEW_DESCRIPTOR.capabilities, ['state.read:config', 'ui.read']);

    // Non-1P frame page: imp.module@1 stripped, assets/ specUrl mapped without assets/ prefix, caps clamped.
    const ext = pages.parseWorkbenchPageDescriptor({
      id: 'board',
      title: 'Board',
      icon: 'file-text',
      mode: 'frame',
      frameUrl: '/plugin-assets/aux-oop/0123456789abcdef/ui/dist/board.js',
      auxViews: [
        { id: 'leak', contexts: ['inline'], paradigm: 'imp.module@1', block: 'aux_oop.board' },
        {
          id: 'peek',
          title: 'Peek',
          contexts: ['hover', 'glance'],
          paradigm: 'imp.view@1',
          specRef: 'assets/peek.view.json',
          specUrl: '/plugin-assets/aux-oop/0123456789abcdef/peek.view.json',
          maxRows: 4,
          tainted: true,
          capabilities: ['ui.read', 'ui.navigate', 'state.read:notes', 'state.read:*', 'state.write:notes'],
        },
      ],
    }, { plugin: 'aux-oop', builtin: false, hasEntryUrl: false });
    assert.ok(ext, 'valid frame page parsed');
    assert.equal(ext.auxViews.length, 1);
    assert.equal(ext.auxViews[0]!.id, 'peek');
    assert.equal(ext.auxViews[0]!.tainted, true);
    assert.deepEqual(ext.auxViews[0]!.capabilities, ['state.read:notes', 'ui.read']);
    assert.equal(pages.resolvePageAuxView(ext, 'hover')?.id, 'peek');
    assert.equal(pages.resolvePageAuxView(ext, 'inline'), undefined);

    const cached = pages.serializeWorkbenchPageForCache(ext);
    const reparsed = pages.parseWorkbenchPageDescriptor(cached, { plugin: 'aux-oop', builtin: false, hasEntryUrl: false });
    assert.deepEqual(reparsed?.auxViews, ext.auxViews);

    // Rejects widgets/, traversal, dist/, mismatched specUrl, maxRows > 5, duplicate context, foreign block.
    for (const badAux of [
      [{ id: 'a', contexts: ['hover'], specRef: 'widgets/a.json' }],
      [{ id: 'a', contexts: ['hover'], specRef: 'ui/dist/a.json' }],
      [{ id: 'a', contexts: ['hover'], specRef: 'ui/../a.json' }],
      [{ id: 'a', contexts: ['hover'], specRef: 'ui/a.json', specUrl: '/plugin-assets/other/0123456789abcdef/ui/a.json' }],
      [{ id: 'a', contexts: ['hover'], specRef: 'ui/a.json', maxRows: 6 }],
      [{ id: 'a', contexts: ['hover'], specRef: 'ui/a.json' }, { id: 'b', contexts: ['hover'], specRef: 'ui/b.json' }],
      [{ id: 'a', contexts: ['hover'], specRef: 'ui/a.json', block: 'other.panel' }],
      [{ id: 'constructor', contexts: ['hover'], specRef: 'ui/a.json' }],
    ]) {
      const res = pages.parseWorkbenchPageDescriptor({
        id: 'board', title: 'Board', icon: 'file-text', mode: 'frame',
        frameUrl: '/plugin-assets/aux-oop/0123456789abcdef/ui/dist/board.js',
        auxViews: badAux,
      }, { plugin: 'aux-oop', builtin: false, hasEntryUrl: false });
      assert.equal(res, null, `expected null for ${JSON.stringify(badAux)}`);
    }
  });

  it('2. keeps aux_views.js built, embedded, and excluded from boot.js & index.js static closures (0 cold-boot bytes)', () => {
    assert.equal(existsSync(resolve(WB_UI, 'aux_views.ts')), true, 'aux_views.ts exists');
    assert.equal(existsSync(resolve(WB_UI, 'dist/aux_views.js')), true, 'dist/aux_views.js built');
    assert.equal(collectStaticDistClosure('boot.js').has('aux_views.js'), false, 'excluded from boot.js');
    assert.equal(collectStaticDistClosure('index.js').has('aux_views.js'), false, 'excluded from index.js');
    const packRs = readFileSync(resolve(REPO_ROOT, 'clients/web/embedded_assets/src/plugins/workbench.rs'), 'utf8');
    assert.ok(
      packRs.includes('"ui/dist/aux_views.js"') &&
        packRs.includes('include_bytes!("../../../../../packages/workbench/ui/dist/aux_views.js")'),
    );
    const shellDist = readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8');
    assert.match(shellDist, /import\(['"]\.\/aux_views\.js['"]\)/);
    const swarmDist = resolve(REPO_ROOT, 'packages/swarm/ui/dist');
    assert.equal(existsSync(resolve(swarmDist, 'swarm_aux.js')), true, 'swarm dist/swarm_aux.js built');
    assert.equal(collectStaticDistClosure('index.js', swarmDist).has('swarm_aux.js'), false, 'swarm_aux.js excluded from swarm index.js');
    const swarmPackRs = readFileSync(resolve(REPO_ROOT, 'clients/web/embedded_assets/src/plugins/swarm.rs'), 'utf8');
    assert.ok(
      swarmPackRs.includes('"ui/dist/swarm_aux.js"') &&
        swarmPackRs.includes('include_bytes!("../../../../../packages/swarm/ui/dist/swarm_aux.js")'),
    );
  });

  it('3. projects declarative imp.view@1 (glance.view.json) & imp.doc@1 read-only with <= 5 rows and — honesty', async () => {
    const auxMod = await import('../aux_views.ts');
    const glance = JSON.parse(readFileSync(resolve(REPO_ROOT, 'packages/flywheel/ui/glance.view.json'), 'utf8')) as unknown;
    const snap = auxMod.projectDeclarativeAuxSpec(glance, 'imp.view@1', { title: 'Flywheel', maxRows: 5, tainted: false });
    assert.equal(snap.state, 'ready');
    assert.equal(snap.title, 'Flywheel');
    assert.equal(snap.kpi, 'Flywheel · Awaiting snapshot');
    assert.equal(snap.rows?.length, 5);
    assert.deepEqual(snap.rows?.map((r: { key: string; value?: string }) => [r.key, r.value]), [
      ['needs_you_count', '—'],
      ['auto_fixing_count', '—'],
      ['health_suites', '—'],
      ['sources_count', '—'],
      ['live_promoted_rev', '—'],
    ]);

    const viewsSpec = JSON.parse(readFileSync(resolve(REPO_ROOT, 'packages/views/ui/summary.view.json'), 'utf8')) as unknown;
    const vSpecSnap = auxMod.projectDeclarativeAuxSpec(viewsSpec, 'imp.view@1', { title: 'Views', maxRows: 5, tainted: false });
    assert.equal(vSpecSnap.state, 'ready');
    assert.equal(vSpecSnap.rows?.length, 5);
    assert.ok(vSpecSnap.rows?.every((r: { value?: string }) => r.value === '—'));

    // Tainted ViewSpec drops button/confirm_gate atoms and stamps Read-only badge + zero row actions.
    const taintedSnap = auxMod.projectDeclarativeAuxSpec({
      v: 1, id: 't', title: 'Untrusted', tainted: true,
      actions: { nuke: { door: 'one_way', kind: 'rpc' } },
      atoms: [
        { kind: 'button', id: 'b', label: 'Delete all', action: 'nuke' },
        { kind: 'confirm_gate', id: 'g', label: 'Confirm', action: 'nuke' },
        { kind: 'text', id: 'm', title: 'Count', template: 'Count: {secret}' },
      ],
    }, 'imp.view@1', { title: 'Untrusted', maxRows: 5, tainted: true });
    assert.equal(taintedSnap.badge, 'Read-only');
    assert.equal(taintedSnap.rows?.length, 1);
    assert.equal(taintedSnap.rows?.[0]?.value, '—', 'unresolved template binding renders —, never raw/fake 0');
    assert.equal(taintedSnap.rows?.[0]?.params, undefined);
    assert.equal(taintedSnap.rows?.[0]?.onActivate, undefined);

    // UiDocument projects read-only rows, ignoring buttons/commands/on handlers.
    const docSnap = auxMod.projectDeclarativeAuxSpec({
      schemaVersion: 1, id: 'd', title: 'Doc Peek',
      commands: [{ id: 'x', door: 'two-way' }],
      root: {
        id: 'r', tag: 'imp-stack',
        children: [
          { id: 'r1', tag: 'imp-row', props: { title: 'Queue', subtitle: 'Active', value: '4' }, on: { click: { command: 'x' } } },
          { id: 'b1', tag: 'imp-button', props: { label: 'Mutate' } },
          { id: 'k1', tag: 'imp-kpi', props: { label: 'Latency' } },
        ],
      },
    }, 'imp.doc@1', { title: 'Doc Peek', maxRows: 5, tainted: false });
    assert.equal(docSnap.rows?.length, 2);
    assert.deepEqual(docSnap.rows?.map((r: { label: string; value?: string }) => [r.label, r.value]), [
      ['Queue', '4'],
      ['Latency', '—'],
    ]);
  });

  it('4. builds dense <= 5-row, —-honest snapshots across all 7 first-party views and caps quota popoverBuckets at 5', async () => {
    const auxMod = await import('../aux_views.ts');
    const tasksMod = await import('../../../tasks/ui/index.ts');
    const fwMod = await import('../../../flywheel/ui/index.ts');
    const modelsMod = await import('../../../models/ui/index.ts');
    const viewsModel = await import('../../../views/ui/views_model.ts');
    const swarmAux = await import('../../../swarm/ui/swarm_aux.ts');

    // Settings
    const setSnap = auxMod.buildSettingsAuxSnapshot({
      themeId: 'default', scheme: 'dark', contrast: 'normal',
      syncPhase: 'live', enabledPlugins: 7, disabledPlugins: 1, failedPlugins: 0,
      overrideCount: null, pendingRestartCount: 0,
    });
    assert.equal(setSnap.rows?.length, 5);
    assert.equal(setSnap.rows?.find((r: { key: string }) => r.key === 'overrides')?.value, '—');

    // Tasks (null -> loading/offline; partial -> —, never fake 0)
    assert.equal(tasksMod.buildTasksAuxSnapshot(null, { offline: false }).state, 'loading');
    assert.equal(tasksMod.buildTasksAuxSnapshot(null, { offline: true }).state, 'offline');
    const tSnap = tasksMod.buildTasksAuxSnapshot({
      count: 2, hidden: false, preset: null, tone: null, cap: null, ariaLabel: null,
      inProgressCount: 2, blockedCount: 1, needsDecisionCount: null, attentionCount: null,
      proposalCount: null, activeCount: null, openCount: 5, customCount: null, total: 5, truncated: false,
    });
    assert.equal(tSnap.rows?.length, 5);
    assert.equal(tSnap.rows?.find((r: { key: string }) => r.key === 'needs_you')?.value, '—');
    assert.equal(tSnap.rows?.find((r: { key: string }) => r.key === 'in_review')?.value, '—');
    assert.equal(tSnap.rows?.find((r: { key: string }) => r.key === 'blocked')?.badge, '1');

    // Flywheel (null defers to glance.view.json)
    assert.equal(fwMod.buildFlywheelAuxSnapshot(null), null);

    // Views
    assert.equal(viewsModel.buildViewsAuxSnapshot({
      classes: [], instances: [], loading: true, hydrated: false, fromCache: false,
      stale: false, offline: false, error: null, seq: 0, rev: 0,
    }).state, 'loading');
    assert.equal(viewsModel.buildViewsAuxSnapshot({
      classes: [], instances: [], loading: false, hydrated: false, fromCache: false,
      stale: false, offline: true, error: null, seq: 0, rev: 0,
    }).state, 'offline');

    // Chat & Agents (lazy swarm_aux.ts)
    const chatSnap = swarmAux.buildChatAuxSnapshot({
      channels: Array.from({ length: 7 }, (_, i) => ({
        id: i === 0 ? 'main' : `ch-${i}`, label: i === 0 ? 'main' : `ch-${i}`,
        description: '', source: i === 0 ? 'builtin' as const : 'user' as const, order: i,
      })),
      activeChannel: 'main',
      unreadTotal: 0,
      mentionsTotal: 0,
      unreadKnown: false,
      offline: false,
      getUnread: () => 0,
      getMentions: () => 0,
      isMuted: () => false,
    });
    assert.equal(chatSnap.rows?.length, 5);
    assert.equal(chatSnap.totalRows, 7);
    assert.equal(chatSnap.kpi, '—');
    assert.equal(chatSnap.rows?.[0]?.value, '—');
    assert.equal(swarmAux.buildAgentsAuxSnapshot(null, { offline: true }).state, 'offline');

    // Quota: 7 pools capped to 5 in both popoverBuckets and buildQuotaAuxSnapshot.
    const nowMs = 1_700_000_000_000;
    const qRisk = modelsMod.evaluateQuotaRisk({
      profiles: Array.from({ length: 7 }, (_, i) => ({
        bucket_key: `p:b${i}`, bucket_id: `b${i}`, provider: 'p', display_name: `Pool ${i}`,
        is_unmetered: true,
      })),
    }, { nowMs });
    assert.equal(qRisk.pill.popoverBuckets.length, 5, 'quota popoverBuckets capped at 5');
    const qSnap = modelsMod.buildQuotaAuxSnapshot(qRisk);
    assert.equal(qSnap.rows?.length, 5);
    assert.equal(qSnap.totalRows, 7);
    assert.equal(modelsMod.buildQuotaAuxSnapshot(null, { offline: true }).state, 'offline');
  });
});
