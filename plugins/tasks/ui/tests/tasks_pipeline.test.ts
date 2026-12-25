import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const TASKS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(TASKS_UI, '..', '..', '..');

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

const [tasksMod, pipeMod, offlineMod, iconMod] = await Promise.all([
  import('../index.ts'),
  import('../tasks_pipeline.ts'),
  import('../tasks_offline.ts'),
  import('@imp/components/icon'),
]);

const {
  buildTasksPipelineUrl,
  createTasksGoProvider,
  normalizePipelineStageParam,
  normalizePipelineWindow,
  parseTasksBoardParams,
  parseTasksSlashArgs,
  resolveInitialTasksTab,
  tasksPipelineCacheKey,
  tasksPipelineScopeKey,
  unwindTasksPageDetail,
} = tasksMod;
const {
  PIPELINE_LANE_SPECS,
  buildPipelineLaneActions,
  buildPipelineStages,
  describePipelineLane,
  parsePipelineDrawerTarget,
  parseTasksPipelineResponse,
  resolvePipelineLaneId,
  serializePipelineDrawerTarget,
} = pipeMod;

function samplePayload(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    window: '24h',
    source: 'all',
    executor: 'all',
    now_ms: 1_700_000_000_000,
    warming: false,
    truncated: false,
    control_endpoint: '/api/tasks/pipeline/control',
    capabilities: {
      dispatch_control: true,
      train_control: true,
      swarm_enabled: true,
      flywheel_enabled: true,
      flywheel_running: true,
    },
    summary: {
      active_wip: 6,
      queued: 2,
      ready: 2,
      dag_waiting: 0,
      attention_blocked: 0,
      stopped: 0,
      oldest_ready_age_ms: 60_000,
      working: 2,
      in_review: 1,
      in_flight: 3,
      workers_active: 2,
      workers_max: 4,
      reviewers_active: 1,
      approved: 1,
      approved_in_batch: 1,
      approved_waiting_batch: 0,
      submitted: 0,
      promoting_target_tip: null,
      live_promoted_rev: 512,
      landed_in_window: 5,
      landed_today: 5,
      landed_last_1h: 1,
      closed_no_change_in_window: 0,
      changes_per_hr: 1.5,
      rolling_changes_per_hr: 1.2,
      bottleneck_stage: 'in_review',
      bottleneck_reason: 'In Review median 12m',
      cycle_sample_count: 5,
      median_cycle_ms: 600_000,
      p90_cycle_ms: 1_200_000,
    },
    stages: [
      { id: 'queued', label: 'Queued', count: 2, sample_count: 2, median_dwell_ms: 60_000, p90_dwell_ms: 120_000 },
      { id: 'working', label: 'Working', count: 2, sample_count: 3, median_dwell_ms: 300_000, p90_dwell_ms: 600_000 },
      { id: 'in_review', label: 'In Review', count: 1, sample_count: 2, median_dwell_ms: 720_000, p90_dwell_ms: 900_000 },
      { id: 'approved', label: 'Approved', count: 1, sample_count: 1, median_dwell_ms: 90_000, p90_dwell_ms: 90_000 },
      { id: 'submitted', label: 'Submitted', count: 0, sample_count: 0, median_dwell_ms: null, p90_dwell_ms: null },
      { id: 'landed', label: 'Landed', count: 5, sample_count: 5, median_dwell_ms: null, p90_dwell_ms: null },
    ],
    lane_health: {
      circuit_breaker: {
        configured: true,
        state: 'closed',
        label: 'OK',
        parked_count: 0,
        parked_items: [],
        stopped_count: 0,
        circuit_open: false,
        external_pause_active: false,
      },
      submit_lane: {
        configured: true,
        controls_enabled: true,
        state: 'verifying',
        paused: false,
        queued: 1,
        in_batch: 1,
        waiting_batch: 0,
        active: 1,
        active_prep: { batch_id: '42', phase: 'verifying' },
        baseline_red: null,
        backoff_until_ms: null,
        consecutive_errors: 0,
        last_error: null,
        batches: [{ batch_id: '42', phase: 'verifying', tier: 'ui', task_ids: ['task-3'], count: 1 }],
      },
      promote_lane: {
        configured: true,
        controls_enabled: true,
        state: 'idle',
        paused: false,
        promoting: 0,
        target_tip: null,
        live_promoted_rev: 512,
        blocked_culprit_rev: null,
        last_error: null,
      },
      merge_train: {
        window: '24h',
        batches_assembled: 10,
        batches_submitted: 9,
        batches_promoted: 9,
        pass_pct: 90,
        tasks_peeled: 1,
        last_batch_id: '41',
      },
    },
    items: [
      { id: 'task-1', title: 'Queue item', stage: 'queued', stage_label: 'Queued', status: 'todo', priority: 1, age_ms: 60_000, queued_bucket: 'ready' },
      { id: 'task-2', title: 'Working item', stage: 'working', stage_label: 'Working', status: 'in_progress', priority: 2, age_ms: 120_000 },
      { id: 'task-3', title: 'Approved item', stage: 'approved', stage_label: 'Approved', status: 'approved', priority: 1, age_ms: 30_000, change_ref: 'pr/101' },
    ],
    pressure_series: { bucket_ms: 3_600_000, buckets: [] },
    throughput_series: { bucket_ms: 3_600_000, buckets: [] },
    ...overrides,
  };
}

describe('tasks pipeline routing, omnibox, and pure projection', () => {
  it('routes tab=pipeline, /tasks pipeline, > omnibox entry, and lane:train compatibility', () => {
    assert.equal(resolveInitialTasksTab('pipeline', 'global', null), 'pipeline');
    assert.equal(resolveInitialTasksTab('', 'global', null, 'lane:train'), 'pipeline');
    assert.equal(resolveInitialTasksTab('', 'global', null, 'kpi:cycle'), 'pipeline');
    const parsed = parseTasksBoardParams({ tab: 'pipeline', window: '4d', stage: 'approved', task: 'task-9' });
    assert.equal(parsed.tab, 'pipeline');
    assert.equal(parsed.window, '4d');
    assert.equal(parsed.stage, 'approved');
    assert.equal(parsed.task, 'task-9');
    assert.equal(parsed.needsTabRedirect, undefined);

    assert.deepEqual(parseTasksSlashArgs('pipeline'), { tab: 'pipeline' });
    assert.deepEqual(parseTasksSlashArgs('pipeline 7d'), { tab: 'pipeline', window: '7d' });
    assert.deepEqual(parseTasksSlashArgs('pipeline lane:train'), { tab: 'pipeline', focus: 'lane:train' });
    assert.deepEqual(unwindTasksPageDetail({ tab: 'pipeline', focus: 'lane:submit', task: 'task-9' }, { state: {} }), { task: '' });
    assert.deepEqual(unwindTasksPageDetail({ tab: 'pipeline', focus: 'lane:train' }, { state: {} }), { focus: '' });

    assert.equal(normalizePipelineWindow('6h'), '6h');
    assert.equal(normalizePipelineWindow('bogus'), '24h');
    assert.equal(normalizePipelineStageParam('in_review'), 'in_flight');
    assert.equal(normalizePipelineStageParam('submitted'), 'promoting');
    assert.equal(tasksPipelineCacheKey('4d', '', 'sec'), 'snap:tasks_pipeline:store=sec:w=4d:s=all');
    assert.equal(buildTasksPipelineUrl({ window: '7d', storeId: 'sec' }), '/api/tasks/pipeline?window=7d&store_id=sec');

    const ac = new AbortController();
    const go = createTasksGoProvider({ signal: ac.signal, omniboxConfig: { enabled: true } });
    const items = go.query({ query: 'pipeline', trigger: '>', signal: ac.signal }) as readonly { id: string }[];
    assert.ok(items.some((i) => i.id === 'tasks.go:pipeline'));
    ac.abort();

    assert.equal(resolvePipelineLaneId('train'), 'submit');
    const trainTarget = parsePipelineDrawerTarget('lane:train');
    assert.deepEqual(trainTarget, { kind: 'lane', id: 'submit', section: 'batches' });
    assert.equal(serializePipelineDrawerTarget(trainTarget), 'lane:train');
    assert.deepEqual(parsePipelineDrawerTarget('batch:42'), { kind: 'lane', id: 'submit', batchId: '42' });
    assert.equal(parsePipelineDrawerTarget('lane:../evil'), null);
  });

  it('keeps healthy stages neutral, flags warn/danger problems, and aligns 1:1 lanes + actions', () => {
    assert.deepEqual(
      PIPELINE_LANE_SPECS.map(([id, , stage]) => `${id}->${stage}`),
      ['breaker->queued', 'workers->in_flight', 'submit->approved', 'promote->promoting'],
    );
    const healthy = parseTasksPipelineResponse(samplePayload())!;
    const stages = buildPipelineStages(healthy);
    assert.equal(stages.length, 5);
    assert.ok(stages.every((s) => s.tone === 'neutral' && s.flagLabel === null));
    assert.match(describePipelineLane(healthy, 'submit').fullVal, /#42 verifying · 90% clean/);
    assert.equal(describePipelineLane(healthy, 'workers').fullVal, '2/4 · 1 rev');

    const unhealthy = parseTasksPipelineResponse(
      samplePayload({
        lane_health: {
          circuit_breaker: {
            configured: true,
            state: 'open',
            label: 'Open',
            parked_count: 1,
            parked_items: [{ task_id: 'task-p1', title: 'Parked', priority: 1 }],
            stopped_count: 0,
            circuit_open: true,
            external_pause_active: false,
          },
          submit_lane: { configured: true, controls_enabled: true, state: 'paused', paused: true, queued: 1 },
          promote_lane: {
            configured: true,
            controls_enabled: true,
            state: 'blocked',
            paused: false,
            promoting: 1,
            blocked_culprit_rev: 777,
          },
          merge_train: null,
        },
      }),
    )!;
    const badStages = buildPipelineStages(unhealthy);
    assert.equal(badStages[0]?.tone, 'danger');
    assert.equal(badStages[0]?.flagLabel, 'Breaker');
    assert.equal(badStages[2]?.tone, 'warn');
    assert.equal(badStages[2]?.flagLabel, 'Paused');
    assert.equal(badStages[3]?.tone, 'danger');
    assert.equal(badStages[3]?.flagLabel, 'Blocked @777');

    const mkActs = (
      data: typeof healthy,
      extra: { busyKey?: string | null; armedKey?: string | null; offline?: boolean } = {},
    ) =>
      buildPipelineLaneActions({
        data,
        offline: extra.offline ?? false,
        busyKey: extra.busyKey ?? null,
        armedKey: extra.armedKey ?? null,
        hasNavigate: true,
        agentsAvailable: true,
      });
    const iconOf = (a: { readonly icon?: string }): string => a.icon ?? '';

    const healthyActs = mkActs(healthy);
    assert.deepEqual(healthyActs.breaker.map((a) => [a.cmd, iconOf(a)]), [['pause_dispatch', 'pause']]);
    assert.deepEqual(healthyActs.workers.map((a) => [a.cmd, iconOf(a)]), [['open_agents', 'bot']]);
    assert.deepEqual(healthyActs.submit.map((a) => [a.cmd, iconOf(a)]), [
      ['kick_submit', 'play'],
      ['pause_submit', 'pause'],
    ]);
    assert.deepEqual(healthyActs.promote.map((a) => [a.cmd, iconOf(a)]), [
      ['kick_promote', 'play'],
      ['pause_promote', 'pause'],
    ]);

    const acts = mkActs(unhealthy);
    // Reset uses shield-alert so tripped+parked Breaker keeps distinct glyphs from Unpark (refresh-cw).
    assert.deepEqual(acts.breaker.map((a) => [a.cmd, iconOf(a)]), [
      ['pause_dispatch', 'pause'],
      ['reset_breaker', 'shield-alert'],
      ['unpark_parked', 'refresh-cw'],
    ]);
    assert.equal(acts.breaker[1]?.opensDialog, true);
    assert.deepEqual(acts.workers.map((a) => [a.cmd, iconOf(a)]), [['open_agents', 'bot']]);
    assert.deepEqual(acts.submit.map((a) => [a.cmd, iconOf(a)]), [
      ['kick_submit', 'play'],
      ['resume_submit', 'play'],
    ]);
    assert.equal(acts.submit[0]?.disabled, true);
    assert.equal(acts.submit[1]?.variant, 'primary');
    assert.deepEqual(acts.promote.map((a) => [a.cmd, iconOf(a)]), [
      ['kick_promote', 'play'],
      ['pause_promote', 'pause'],
      ['override_promote', 'shield-alert'],
    ]);
    assert.equal(acts.promote[2]?.opensDialog, true);

    const twoParkedBackoff = parseTasksPipelineResponse(
      samplePayload({
        lane_health: {
          circuit_breaker: {
            configured: true,
            state: 'paused_breaker_open',
            label: 'Paused (breaker open)',
            parked_count: 2,
            parked_items: [
              { task_id: 'task-p1', title: 'Parked 1', priority: 1 },
              { task_id: 'task-p2', title: 'Parked 2', priority: 2 },
            ],
            stopped_count: 0,
            circuit_open: true,
            external_pause_active: true,
          },
          submit_lane: { configured: true, controls_enabled: true, state: 'backoff', paused: false, queued: 1 },
          promote_lane: { configured: true, controls_enabled: true, state: 'paused', paused: true, promoting: 0, blocked_culprit_rev: 777 },
          merge_train: null,
        },
      }),
    )!;
    const backoffActs = mkActs(twoParkedBackoff);
    assert.equal(iconOf(backoffActs.submit[0]!), 'refresh-cw');
    const armedActs = mkActs(twoParkedBackoff, { armedKey: 'unpark_all' });
    assert.equal(iconOf(armedActs.breaker[2]!), 'check');
    assert.equal(armedActs.breaker[2]?.armed, true);
    const busyDisp = mkActs(healthy, { busyKey: 'pause_dispatch' });
    assert.equal(busyDisp.breaker[0]?.ariaLabel, 'Pausing dispatch\u2026');
    assert.equal(busyDisp.breaker[0]?.title, 'Pausing dispatch\u2026');
    const busySub = mkActs(twoParkedBackoff, { busyKey: 'kick_submit' });
    assert.equal(iconOf(busySub.submit[0]!), 'refresh-cw');
    assert.equal(busySub.submit[0]?.ariaLabel, 'Starting Submit\u2026');
    const busyUnpark = mkActs(twoParkedBackoff, { busyKey: 'unpark_all' });
    assert.equal(busyUnpark.breaker[2]?.ariaLabel, 'Unparking tasks\u2026');
    assert.equal(busyUnpark.breaker[2]?.title, 'Unparking tasks\u2026');

    for (const [name, set] of [['healthy', healthyActs], ['unhealthy', acts], ['backoff', backoffActs], ['armed', armedActs]] as const) {
      for (const lane of ['breaker', 'workers', 'submit', 'promote'] as const) {
        const list = set[lane];
        for (const a of list) {
          assert.equal(iconMod.hasIcon(iconOf(a)), true, `${name}.${lane}.${a.cmd} icon '${iconOf(a)}' registered`);
        }
        const enabledIcons = list.filter((a) => !a.disabled).map(iconOf);
        assert.equal(new Set(enabledIcons).size, enabledIcons.length, `${name}.${lane} enabled icons distinct`);
        const pairs = list.map((a) => `${iconOf(a)}:${a.variant}`);
        assert.equal(new Set(pairs).size, pairs.length, `${name}.${lane} (icon,variant) distinct`);
      }
    }

    const css = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(css, /\.tp-lane-bar\s*\{[^}]*grid-template-columns:\s*(?:minmax\(|repeat\([1234],)/s);
  });

  it('degrades calmly without fake 0s when flywheel is disabled', () => {
    const dis = parseTasksPipelineResponse(
      samplePayload({
        capabilities: {
          dispatch_control: true,
          train_control: false,
          swarm_enabled: true,
          flywheel_enabled: false,
          flywheel_running: false,
        },
        summary: {
          active_wip: 2,
          queued: 1,
          ready: 1,
          working: 1,
          in_review: 0,
          in_flight: 1,
          workers_active: 1,
          workers_max: null,
          reviewers_active: 0,
          approved: 0,
          submitted: 0,
          landed_in_window: 0,
          cycle_sample_count: 0,
          median_cycle_ms: null,
          p90_cycle_ms: null,
        },
        lane_health: {
          circuit_breaker: { configured: true, state: 'closed', label: 'OK', parked_count: 0, parked_items: [], circuit_open: false, external_pause_active: false },
          submit_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, queued: 0 },
          promote_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, promoting: 0 },
          merge_train: null,
        },
      }),
    )!;
    assert.equal(describePipelineLane(dis, 'workers').fullVal, '1/\u2014 · 0 rev');
    assert.equal(describePipelineLane(dis, 'submit').fullVal, 'Not configured');
    assert.equal(describePipelineLane(dis, 'promote').fullVal, 'Not configured');
    const acts = buildPipelineLaneActions({
      data: dis,
      offline: false,
      busyKey: null,
      armedKey: null,
      hasNavigate: true,
      agentsAvailable: true,
    });
    assert.equal(acts.breaker[0]?.disabled, false);
    assert.ok(acts.submit.every((a) => a.disabled && a.title === 'Submit train not configured'));
    assert.ok(acts.promote.every((a) => a.disabled && a.title === 'Promote train not configured'));
  });

  it('parses backend wire fields, paused_breaker_open, isolation, and partitioned SWR + sign-out wipe', async () => {
    const src = readFileSync(resolve(TASKS_UI, 'tasks_pipeline.ts'), 'utf8');
    assert.equal(/\.\.\/\.\.\/(flywheel|swarm|models|workbench)\b/.test(src), false);
    assert.equal(/from\s+['"]@plugin\//.test(src), false);
    const cargo = readFileSync(resolve(TASKS_UI, '..', 'Cargo.toml'), 'utf8');
    assert.equal(cargo.includes('impromptu_flywheel'), false);

    // Backend stages omit sample_count; items carry executor_id/source_id/raw_status/stage_age_ms.
    const wire = parseTasksPipelineResponse(
      samplePayload({
        stages: [
          { id: 'working', label: 'Working', count: 2, median_dwell_ms: 240_000, p90_dwell_ms: 480_000 },
          { id: 'submitted', label: 'Submitted', count: 0, median_dwell_ms: null, p90_dwell_ms: null },
        ],
        items: [
          {
            id: 'task-w1',
            title: 'Wire item',
            executor_id: 'local',
            source_id: 'tasks',
            stage: 'working',
            stage_label: 'Working',
            raw_status: 'in_progress',
            priority: 1,
            stage_age_ms: 95_000,
            dispatch_parked: false,
            conflict_peeled: true,
          },
        ],
        lane_health: {
          circuit_breaker: {
            configured: true,
            state: 'paused_breaker_open',
            label: 'Paused (breaker open)',
            parked_count: 0,
            parked_items: [],
            circuit_open: true,
            external_pause_active: true,
          },
          submit_lane: { configured: true, controls_enabled: true, state: 'idle', paused: false, queued: 0 },
          promote_lane: { configured: true, controls_enabled: true, state: 'idle', paused: false, promoting: 0 },
          merge_train: null,
        },
      }),
    )!;
    assert.equal(wire.stages[0]?.sample_count, 2);
    assert.equal(wire.stages[1]?.sample_count, 0);
    assert.equal(wire.items[0]?.executor, 'local');
    assert.equal(wire.items[0]?.status, 'in_progress');
    assert.equal(wire.items[0]?.age_ms, 95_000);
    assert.equal(wire.items[0]?.conflict_peeled, true);
    const wireStages = buildPipelineStages(wire);
    assert.equal(wireStages[0]?.tone, 'danger');
    assert.equal(wireStages[0]?.flagLabel, 'Breaker');
    const wireActs = buildPipelineLaneActions({
      data: wire,
      offline: false,
      busyKey: null,
      armedKey: null,
      hasNavigate: true,
      agentsAvailable: true,
    });
    assert.deepEqual(wireActs.breaker.map((a) => a.cmd), ['resume_dispatch', 'reset_breaker']);

    // (instanceId, principalHash, storeId) cache partitioning and <= 100 ms sign-out wipe.
    const fakeClient = { fetch: async () => new Response('{}', { status: 200 }) };
    const scopeA = offlineMod.resolveTasksCacheScope({
      client: fakeClient,
      scope: { instanceId: 'inst-1', principalHash: 'ph-alice', storeId: 'default' },
    });
    const scopeOtherInst = offlineMod.resolveTasksCacheScope({
      client: fakeClient,
      scope: { instanceId: 'inst-2', principalHash: 'ph-alice', storeId: 'default' },
    });
    const scopeOtherPrincipal = offlineMod.resolveTasksCacheScope({
      client: fakeClient,
      scope: { instanceId: 'inst-1', principalHash: 'ph-bob', storeId: 'default' },
    });
    const scopeOtherStore = offlineMod.resolveTasksCacheScope({
      client: fakeClient,
      scope: { instanceId: 'inst-1', principalHash: 'ph-alice', storeId: 'store-b' },
    });
    const release = offlineMod.acquireTasksCacheLease(fakeClient, 'board', { scope: scopeA });
    const key = tasksPipelineCacheKey('24h', '', 'default');
    await offlineMod.putTasksPage(fakeClient, null, scopeA, {
      key,
      scopeKey: tasksPipelineScopeKey('default'),
      kind: 'snap',
      raw: samplePayload() as import('@imp/core/state').JsonValue,
      etag: 'W/"tasks-a"',
    });
    assert.equal(offlineMod.peekTasksPage(fakeClient, null, key, scopeA)?.etag, 'W/"tasks-a"');
    assert.equal(offlineMod.peekTasksPage(fakeClient, null, key, scopeOtherInst), null);
    assert.equal(offlineMod.peekTasksPage(fakeClient, null, key, scopeOtherPrincipal), null);
    assert.equal(offlineMod.peekTasksPage(fakeClient, null, key, scopeOtherStore), null);
    const t0 = performance.now();
    offlineMod.clearTasksMemoryCache(fakeClient, 'auth', null);
    const elapsed = performance.now() - t0;
    assert.ok(elapsed <= 100, `sign-out wipe took ${elapsed}ms`);
    assert.equal(offlineMod.peekTasksPage(fakeClient, null, key, scopeA), null);
    release();

    // Manifest & plugin command registration.
    const toml = readFileSync(resolve(TASKS_UI, '..', 'plugin.toml'), 'utf8');
    assert.match(toml, /id = "tasks\.pipeline"/);
    assert.match(toml, /target = "\?view=tasks&tab=pipeline"/);
    assert.match(toml, /params = \[.*"window", "stage", "section"\]/);
    const cmds: Array<{ id: string; run: (args: Record<string, unknown>) => unknown }> = [];
    const navs: Array<Record<string, unknown>> = [];
    const ac = new AbortController();
    tasksMod.registerWidgets(
      { register: () => {}, has: () => false, get: () => undefined, list: () => [] } as unknown as import('@imp/core/widgets').WidgetRegistry,
      {
        signal: ac.signal,
        registerCommand: (sp: { id: string; run: (args: Record<string, unknown>) => unknown }) => { cmds.push(sp); },
        navigate: (next: Record<string, unknown>) => { navs.push(next); },
      },
    );
    const pipeCmd = cmds.find((c) => c.id === 'tasks.pipeline');
    assert.ok(pipeCmd, 'tasks.pipeline command registered');
    pipeCmd.run({ window: '4d', stage: 'approved' });
    assert.deepEqual(navs[0], { view: 'tasks', tab: 'pipeline', window: '4d', stage: 'approved' });
    ac.abort();
  });

  it('projects compact mobile lane shortVals, concise stage sub, and clean bottleneck plurals', () => {
    const dense = parseTasksPipelineResponse(
      samplePayload({
        summary: {
          ...(samplePayload()['summary'] as Record<string, unknown>),
          working: 7,
          in_review: 2,
          in_flight: 9,
          workers_active: 7,
          workers_max: 20,
          reviewers_active: 2,
          approved: 0,
          submitted: 0,
          live_promoted_rev: 1_234_567_890,
          bottleneck_reason: '7 item(s) in Working (oldest 56m)',
        },
        lane_health: {
          ...(samplePayload()['lane_health'] as Record<string, unknown>),
          submit_lane: { configured: true, controls_enabled: true, state: 'idle', paused: false, queued: 0, active_prep: null, batches: [] },
          promote_lane: { configured: true, controls_enabled: true, state: 'idle', paused: false, promoting: 0, live_promoted_rev: 1_234_567_890 },
          merge_train: { window: '24h', batches_assembled: 15, batches_submitted: 7, batches_promoted: 7, pass_pct: 47, tasks_peeled: 2 },
        },
      }),
    )!;
    assert.equal(dense.summary.bottleneck_reason, '7 items in Working (oldest 56m)');
    assert.equal(buildPipelineStages(dense)[1]?.sub, '7 work \u00b7 2 rev');
    const wk = describePipelineLane(dense, 'workers');
    assert.equal(wk.shortVal, '7/20\u00b72r');
    assert.equal(wk.fullVal, '7/20 \u00b7 2 rev');
    const sb = describePipelineLane(dense, 'submit');
    assert.equal(sb.shortVal, 'Idle\u00b747%');
    assert.equal(sb.fullVal, 'Idle \u00b7 47% clean');
    const pr = describePipelineLane(dense, 'promote');
    assert.equal(pr.shortVal, 'Live');
    assert.equal(pr.fullVal, 'Live @1234567890');

    const singular = parseTasksPipelineResponse(
      samplePayload({
        summary: {
          ...(samplePayload()['summary'] as Record<string, unknown>),
          workers_active: 1,
          workers_max: null,
          reviewers_active: 0,
          bottleneck_reason: '1 ready item(s) in Queued (oldest 5m)',
        },
        lane_health: {
          ...(samplePayload()['lane_health'] as Record<string, unknown>),
          promote_lane: { configured: true, controls_enabled: true, state: 'promoting', paused: false, promoting: 2, target_tip: 1_234_567_891 },
        },
      }),
    )!;
    assert.equal(singular.summary.bottleneck_reason, '1 ready item in Queued (oldest 5m)');
    assert.equal(describePipelineLane(singular, 'workers').shortVal, '1/\u2014\u00b70r');
    assert.equal(describePipelineLane(singular, 'submit').shortVal, '#42\u00b790%');
    assert.equal(describePipelineLane(singular, 'promote').shortVal, '2 active');
    assert.equal(describePipelineLane(singular, 'promote').fullVal, 'Promoting 2 active');
    assert.match(describePipelineLane(singular, 'promote').detail, /toward @1234567891/);

    const shortRev = parseTasksPipelineResponse(samplePayload())!;
    assert.equal(shortRev.summary.bottleneck_reason, 'In Review median 12m');
    assert.equal(describePipelineLane(shortRev, 'promote').shortVal, '@512');
    assert.equal(describePipelineLane(shortRev, 'promote').fullVal, 'Live @512');
    const shortProm = parseTasksPipelineResponse(
      samplePayload({
        lane_health: {
          ...(samplePayload()['lane_health'] as Record<string, unknown>),
          promote_lane: { configured: true, controls_enabled: true, state: 'promoting', paused: false, promoting: 1, target_tip: 513 },
        },
      }),
    )!;
    assert.equal(describePipelineLane(shortProm, 'promote').shortVal, '@513');
    assert.equal(describePipelineLane(shortProm, 'promote').fullVal, 'Promoting @513');

    const blocked = parseTasksPipelineResponse(
      samplePayload({
        lane_health: {
          ...(samplePayload()['lane_health'] as Record<string, unknown>),
          promote_lane: { configured: true, controls_enabled: true, state: 'blocked', paused: false, promoting: 1, blocked_culprit_rev: 777 },
        },
      }),
    )!;
    assert.equal(describePipelineLane(blocked, 'promote').shortVal, 'Blocked');
    assert.equal(describePipelineLane(blocked, 'promote').fullVal, 'Blocked @777');

    const src = readFileSync(resolve(TASKS_UI, 'tasks_pipeline.ts'), 'utf8');
    assert.match(src, /setTaskInlineMarkdown/);
    assert.match(src, /@imp\/components\/section/);
    const plotCss = readFileSync(resolve(REPO_ROOT, 'ui/components/plot.css'), 'utf8');
    assert.match(plotCss, /:scope\[data-embedded\]/);
  });
});
