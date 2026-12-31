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
  PIPELINE_ITEM_TABS,
  PIPELINE_LANE_SPECS,
  buildPipelineLaneActions,
  buildPipelineStages,
  describePipelineItemBadge,
  describePipelineLane,
  extractSubmitPrepTaskIds,
  formatPipelineItemSearchLabel,
  parsePipelineDrawerTarget,
  parseTasksPipelineResponse,
  projectPipelineItems,
  resolvePipelineItemPhase,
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
    assert.equal(resolveInitialTasksTab('', 'explore', null, 'lane:train'), 'pipeline');
    assert.equal(resolveInitialTasksTab('', 'explore', null, 'batch:42'), 'pipeline');
    assert.equal(resolveInitialTasksTab('', 'explore', null, 'kpi:cycle'), 'pipeline');
    assert.equal(resolveInitialTasksTab('', 'pipeline', null, 'task-1'), 'explore');
    assert.equal(resolveInitialTasksTab('global', 'explore', null), 'pipeline');
    assert.equal(resolveInitialTasksTab('health', 'explore', null, 'suite:arch-oss'), 'pipeline');
    assert.equal(parseTasksBoardParams({ tab: 'global', task: 't1', status: 'in_progress', q: 'alpha' }).needsTabRedirect, true);
    assert.equal(parseTasksBoardParams({ tab: 'global', task: 't1', status: 'in_progress', q: 'alpha' }).tab, 'pipeline');
    assert.equal(parseTasksBoardParams({ tab: 'global', task: 't1', status: 'in_progress', q: 'alpha' }).task, 't1');
    assert.equal(parseTasksBoardParams({ tab: 'global', task: 't1', status: 'in_progress', q: 'alpha' }).status, 'in_progress');
    assert.equal(parseTasksBoardParams({ tab: 'global', task: 't1', status: 'in_progress', q: 'alpha' }).q, 'alpha');
    const staleHealth = parseTasksBoardParams({
      tab: 'health',
      window: '24h',
      focus: 'suite:arch-oss',
      section: 'sources',
      executor: 'local',
      source: 'feedback',
      task: 'task-1',
    });
    assert.equal(staleHealth.tab, 'pipeline');
    assert.equal(staleHealth.needsTabRedirect, true);
    assert.equal(staleHealth.focus, '');
    assert.equal(staleHealth.section, undefined);
    assert.equal(staleHealth.task, 'task-1');
    assert.equal(staleHealth.window, '24h');
    assert.equal('executor' in staleHealth, false);
    assert.equal('source' in staleHealth, false);
    assert.equal(parseTasksBoardParams({ tab: 'pipeline', section: 'sources' }).section, undefined);
    assert.equal(parseTasksBoardParams({ tab: 'pipeline', section: 'health' }).section, undefined);
    const parsed = parseTasksBoardParams({ tab: 'pipeline', window: '4d', stage: 'approved', task: 'task-9' });
    assert.equal(parsed.tab, 'pipeline');
    assert.equal(parsed.window, '4d');
    assert.equal(parsed.stage, 'approved');
    assert.equal(parsed.task, 'task-9');
    assert.equal(parsed.needsTabRedirect, undefined);

    assert.deepEqual(parseTasksSlashArgs('pipeline'), { tab: 'pipeline' });
    assert.deepEqual(parseTasksSlashArgs('pipeline 7d'), { tab: 'pipeline', window: '7d' });
    assert.deepEqual(parseTasksSlashArgs('pipeline lane:train'), { tab: 'pipeline', focus: 'lane:train' });
    assert.deepEqual(parseTasksSlashArgs('health'), { focus: 'health' });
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
    assert.equal(describePipelineLane(healthy, 'workers').fullVal, '2/4 · 1 reviewer');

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
    assert.equal(describePipelineLane(dis, 'workers').fullVal, '1/\u2014 · 0 reviewers');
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
    assert.match(toml, /aliases = \[.*"tasks global"\]/);
    assert.doesNotMatch(toml, /id = "tasks\.global"/);
    assert.doesNotMatch(toml, /command = "tasks\.tab\.global"/);
    assert.doesNotMatch(toml, /command = "tasks\.tab\.health"/);
    assert.doesNotMatch(toml, /plugin\.tasks\.(?:active|health)/);
    assert.match(toml, /target = "\?view=tasks&tab=pipeline&filter=needs_you"/);
    assert.match(toml, /params = \[.*"window", "stage", "section", "lens", "horizon", "store_id"\]/);
    assert.match(toml, /filter_params = \[.*"window", "stage", "section", "lens", "horizon"\]/);
    assert.doesNotMatch(toml, /filter_params = \[.*"store_id"/);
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
    assert.equal(buildPipelineStages(dense)[1]?.sub, '7 work \u00b7 2 in review');
    const wk = describePipelineLane(dense, 'workers');
    assert.equal(wk.shortVal, '7/20\u00b72r');
    assert.equal(wk.fullVal, '7/20 \u00b7 2 reviewers');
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
    assert.equal(src.includes('PipelineItemsSubTab'), false, 'legacy 4-bucket tab type removed');
    assert.equal(src.includes('classifyItemBucket'), false, 'legacy 4-bucket classifier removed');
    const plotCss = readFileSync(resolve(REPO_ROOT, 'clients/web/components/plot.css'), 'utf8');
    assert.match(plotCss, /:scope\[data-embedded\]/);
  });

  it('matches Pipeline Items tabs, counts, truncation, badges, ordering, and Direct-Store rows 1:1 to the 5 phases', () => {
    assert.deepEqual(
      PIPELINE_ITEM_TABS.map(([id, label]) => [id, label]),
      [
        ['all', 'All'],
        ['queued', 'Queued'],
        ['in_flight', 'In Flight'],
        ['approved', 'Approved'],
        ['promoting', 'Promoting'],
        ['landed', 'Landed'],
      ],
    );

    // in_flight shortLabel is Flight (no stray Active label at <= 400px).
    const baseData = parseTasksPipelineResponse(samplePayload())!;
    assert.equal(buildPipelineStages(baseData)[1]?.shortLabel, 'Flight');

    // EC2 & EC3: Realistic 7d truncated payload (18 queued, 10 in_flight, 21 approved, 10 promoting, 772 landed -> 832 total, 250 loaded).
    const queuedItems = [
      ...Array.from({ length: 11 }, (_, i) => ({
        id: `q-park-${i}`,
        title: `Parked task ${i}`,
        stage: 'queued',
        stage_label: 'Queued',
        raw_status: 'blocked',
        priority: 1,
        stage_age_ms: 10_000 + i,
        queued_bucket: 'attention_blocked',
        dispatch_parked: true,
        conflict_peeled: false,
      })),
      ...Array.from({ length: 7 }, (_, i) => ({
        id: `q-dep-${i}`,
        title: `Dep task ${i}`,
        stage: 'queued',
        stage_label: 'Queued',
        raw_status: 'todo',
        priority: 2,
        stage_age_ms: 20_000 + i,
        queued_bucket: 'dag_waiting',
        dispatch_parked: false,
        conflict_peeled: false,
      })),
      {
        id: 'q-ready-0',
        title: 'Ready task 0',
        stage: 'queued',
        stage_label: 'Queued',
        raw_status: 'todo',
        priority: 1,
        stage_age_ms: 5_000,
        queued_bucket: 'ready',
        dispatch_parked: false,
        conflict_peeled: false,
      },
    ];
    const inFlightItems = [
      { id: 'f-peel-0', title: 'Peeled work', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 1, stage_age_ms: 30_000, conflict_peeled: true },
      { id: 'f-work-1', title: 'Normal work', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 2, stage_age_ms: 40_000, conflict_peeled: false },
      { id: 'f-rev-0', title: 'Peeled review', stage: 'in_review', stage_label: 'In Review', raw_status: 'in_review', priority: 1, stage_age_ms: 50_000, conflict_peeled: true },
    ];
    const approvedItems = [
      { id: 'a-wait-0', title: 'Approved waiting 0', stage: 'approved', stage_label: 'Approved', raw_status: 'approved', priority: 1, stage_age_ms: 10_000 },
      { id: 'a-batch-0', title: 'Approved batched 0', stage: 'approved', stage_label: 'Approved', raw_status: 'approved', priority: 2, stage_age_ms: 20_000 },
      { id: 'a-batch-1', title: 'Approved batched 1', stage: 'approved', stage_label: 'Approved', raw_status: 'approved', priority: 2, stage_age_ms: 25_000 },
    ];
    const promotingItems = [
      { id: 'p-0', title: 'Promoting change 0', stage: 'submitted', stage_label: 'Submitted', raw_status: 'approved', priority: 1, stage_age_ms: 15_000, change_ref: 'cl/100' },
    ];
    const landedItems = Array.from({ length: 190 }, (_, i) => ({
      id: `l-${i}`,
      title: `Landed change ${i}`,
      stage: 'landed',
      stage_label: 'Landed',
      raw_status: 'done',
      priority: 2,
      stage_age_ms: 60_000 + i,
    }));
    const truncData = parseTasksPipelineResponse(
      samplePayload({
        window: '7d',
        items_total: 832,
        items_truncated: true,
        summary: {
          ...(samplePayload()['summary'] as Record<string, unknown>),
          queued: 19,
          ready: 1,
          dag_waiting: 7,
          attention_blocked: 11,
          stopped: 0,
          working: 2,
          in_review: 1,
          in_flight: 3,
          approved: 3,
          approved_in_batch: 2,
          approved_waiting_batch: 1,
          submitted: 1,
          landed_in_window: 772,
        },
        lane_health: {
          ...(samplePayload()['lane_health'] as Record<string, unknown>),
          submit_lane: {
            configured: true,
            controls_enabled: true,
            state: 'verifying',
            paused: false,
            queued: 3,
            in_batch: 2,
            waiting_batch: 1,
            active: 2,
            active_prep: { batch_id: '55', phase: 'verifying', candidate_task_ids: ['a-batch-0', 'a-batch-1'] },
            batches: [],
          },
        },
        items: [...queuedItems, ...inFlightItems, ...approvedItems, ...promotingItems, ...landedItems],
      }),
    )!;

    assert.deepEqual([...extractSubmitPrepTaskIds(truncData.lane_health.submit_lane)].sort(), ['a-batch-0', 'a-batch-1']);

    // All tab on truncated payload reconciles counts with chevrons and surfaces loaded cue.
    const allProj = projectPipelineItems(truncData, { stage: '', q: '' });
    assert.equal(allProj.activeTab, 'all');
    assert.equal(allProj.heading, 'Pipeline Items');
    assert.equal(allProj.displayCount, 832);
    assert.equal(allProj.note, 'latest 216 loaded');
    assert.deepEqual(
      allProj.tabs.map((t) => [t.id, t.count]),
      [
        ['all', 832],
        ['queued', 19],
        ['in_flight', 3],
        ['approved', 3],
        ['promoting', 1],
        ['landed', 772],
      ],
    );

    // Selecting Queued keeps sibling tab counts intact, sorts Ready -> Parked/Blocked/Stopped -> Deps, and sums breakdown.
    const qProj = projectPipelineItems(truncData, { stage: 'queued', q: '' });
    assert.equal(qProj.activeTab, 'queued');
    assert.equal(qProj.heading, 'Queued');
    assert.equal(qProj.displayCount, 19);
    assert.equal(qProj.note, '1 ready \u00b7 11 parked \u00b7 7 deps');
    assert.equal(qProj.tabs.find((t) => t.id === 'landed')?.count, 772, 'sibling counts never zeroed');
    assert.equal(qProj.rows[0]?.id, 'q-ready-0', 'Ready sorted before Parked');
    assert.equal(qProj.rows[1]?.id, 'q-park-0', 'Parked sorted before Deps');
    assert.equal(qProj.rows[12]?.id, 'q-dep-0', 'Deps sorted last');
    assert.deepEqual(describePipelineItemBadge(qProj.rows[0]!, { activeTab: 'queued' }), { label: 'Ready', tone: 'neutral' });
    assert.deepEqual(describePipelineItemBadge(qProj.rows[0]!, { activeTab: 'all' }), { label: 'Queued', tone: 'neutral' });
    assert.deepEqual(describePipelineItemBadge(qProj.rows[1]!, { activeTab: 'queued' }), { label: 'Parked', tone: 'warn' });
    assert.deepEqual(describePipelineItemBadge(qProj.rows[12]!, { activeTab: 'queued' }), { label: 'Deps', tone: 'neutral' });

    // In Flight keeps peeled rows inside In Flight with Peeled badge and working/in review breakdown summing to 3.
    const fProj = projectPipelineItems(truncData, { stage: 'in_flight', q: '' });
    assert.equal(fProj.heading, 'In Flight');
    assert.equal(fProj.displayCount, 3);
    assert.equal(fProj.note, '2 working \u00b7 1 in review');
    assert.deepEqual(describePipelineItemBadge(fProj.rows[0]!, { activeTab: 'in_flight' }), { label: 'Peeled', tone: 'warn' });
    assert.deepEqual(describePipelineItemBadge(fProj.rows[1]!, { activeTab: 'in_flight' }), { label: 'Working', tone: 'accent' });

    // Approved sorts In batch -> Waiting and formats badges per tab context.
    const aProj = projectPipelineItems(truncData, { stage: 'approved', q: '' });
    assert.equal(aProj.heading, 'Approved');
    assert.equal(aProj.displayCount, 3);
    assert.equal(aProj.note, '2 in batch \u00b7 1 waiting');
    assert.deepEqual(aProj.rows.map((r) => r.id), ['a-batch-0', 'a-batch-1', 'a-wait-0']);
    assert.deepEqual(describePipelineItemBadge(aProj.rows[0]!, { activeTab: 'approved', inBatch: true }), { label: 'In batch', tone: 'accent' });
    assert.deepEqual(describePipelineItemBadge(aProj.rows[2]!, { activeTab: 'approved', inBatch: false }), { label: 'Waiting', tone: 'neutral' });
    assert.deepEqual(describePipelineItemBadge(aProj.rows[2]!, { activeTab: 'all', inBatch: false }), { label: 'Approved', tone: 'neutral' });

    // Promoting never renders Submitted; search matches both promoting and submitted plus deps/parked/in batch.
    const pProj = projectPipelineItems(truncData, { stage: 'promoting', q: '' });
    assert.equal(pProj.heading, 'Promoting');
    assert.equal(pProj.displayCount, 1);
    assert.deepEqual(describePipelineItemBadge(pProj.rows[0]!, { activeTab: 'promoting' }), { label: 'Promoting', tone: 'accent' });
    assert.equal(formatPipelineItemSearchLabel(pProj.rows[0]!), 'Promoting');

    const qProm = projectPipelineItems(truncData, { stage: '', q: 'promoting' });
    assert.equal(qProm.displayCount, 1);
    assert.equal(qProm.rows[0]?.id, 'p-0');
    assert.equal(qProm.note, 'in latest 216');
    const qSub = projectPipelineItems(truncData, { stage: '', q: 'submitted' });
    assert.equal(qSub.displayCount, 1);
    assert.equal(qSub.rows[0]?.id, 'p-0');
    const qDeps = projectPipelineItems(truncData, { stage: '', q: 'deps' });
    assert.equal(qDeps.displayCount, 7);
    assert.equal(
      qDeps.tabs.filter((t) => t.id !== 'all').reduce((acc, t) => acc + t.count, 0),
      qDeps.tabs.find((t) => t.id === 'all')?.count,
    );
    const qBatch = projectPipelineItems(truncData, { stage: '', q: 'in batch' });
    assert.equal(qBatch.displayCount, 2);

    // Landed truncated shows 772 with latest 190 loaded.
    const lProj = projectPipelineItems(truncData, { stage: 'landed', q: '' });
    assert.equal(lProj.heading, 'Landed');
    assert.equal(lProj.displayCount, 772);
    assert.equal(lProj.rows.length, 190);
    assert.equal(lProj.note, 'latest 190 loaded');

    // Non-truncated payload uses loaded counts with no truncation cue.
    const fullProj = projectPipelineItems(baseData, { stage: '', q: '' });
    assert.equal(fullProj.displayCount, 3);
    assert.equal(fullProj.note, '');
    assert.equal(fullProj.tabs.find((t) => t.id === 'landed')?.count, 0);

    // EC4: Direct-Store payload parity (task_id without id, canonical stage in_flight / promoting without stage_label).
    const dsData = parseTasksPipelineResponse(
      samplePayload({
        lane_health: { circuit_breaker: null, submit_lane: null, promote_lane: null, merge_train: null },
        items: [
          { task_id: 'ds-1', title: 'DS in flight', stage: 'in_flight', status: 'in_progress', priority: 1 },
          { task_id: 'ds-2', title: 'DS promoting', stage: 'promoting', status: 'approved', priority: 1 },
          { task_id: 'ds-3', title: 'DS blocked', stage: 'queued', status: 'blocked', priority: 2, blocker_summary: 'Needs input' },
          { task_id: 'ds-4', title: 'DS approved', stage: 'approved', status: 'approved', priority: 2 },
        ],
      }),
    )!;
    assert.deepEqual(dsData.items.map((i) => i.id), ['ds-1', 'ds-2', 'ds-3', 'ds-4']);
    assert.equal(resolvePipelineItemPhase('in_flight'), 'in_flight');
    assert.equal(resolvePipelineItemPhase('promoting'), 'promoting');
    assert.equal(resolvePipelineItemPhase('submitted'), 'promoting');
    const dsFlight = projectPipelineItems(dsData, { stage: 'in_flight', q: '' });
    assert.equal(dsFlight.rows.length, 1);
    assert.deepEqual(describePipelineItemBadge(dsFlight.rows[0]!, { activeTab: 'in_flight' }), { label: 'Working', tone: 'accent' });
    const dsProm = projectPipelineItems(dsData, { stage: 'promoting', q: '' });
    assert.equal(dsProm.rows.length, 1);
    assert.deepEqual(describePipelineItemBadge(dsProm.rows[0]!, { activeTab: 'promoting' }), { label: 'Promoting', tone: 'accent' });
    const dsQueued = projectPipelineItems(dsData, { stage: 'queued', q: '' });
    assert.deepEqual(describePipelineItemBadge(dsQueued.rows[0]!, { activeTab: 'queued' }), { label: 'Blocked', tone: 'warn' });
    assert.equal(dsQueued.note, '1 blocked');
    // Unconfigured submit_lane emits no fake batch breakdown on Approved.
    const dsAppr = projectPipelineItems(dsData, { stage: 'approved', q: '' });
    assert.equal(dsAppr.note, '');
  });

  it('EC2/EC3/EC4/EC5: parses sanitized tags (excluding channel:*), projects status/filter/area/#tag, merges multi-space & filters truncated counts accurately', async () => {
    // 1. Tag parsing: handles missing tags, strips channel:*/status:*/priority:*/waiting:*/secret:*/wl:* and dedups/sorts.
    const tagged = parseTasksPipelineResponse(
      samplePayload({
        items_total: 400,
        items_truncated: true,
        items: [
          {
            id: 'task-tag-1',
            title: 'UI blocked item',
            stage: 'queued',
            raw_status: 'blocked',
            priority: 1,
            owner: 'agent:worker-a',
            queued_bucket: 'attention_blocked',
            tags: ['area:ui', 'channel:imp::flywheel', 'status:blocked', 'priority:1', 'waiting:human:alice', 'wl:internal', 'secret:tok', 'area:ui', 'ux'],
          },
          {
            id: 'task-tag-2',
            title: 'Working backend task',
            stage: 'working',
            raw_status: 'in_progress',
            priority: 2,
            owner: 'agent:worker-b',
            tags: ['area:store', 'channel:imp::general'],
          },
          {
            id: 'task-tag-3',
            title: 'Landed without tags field',
            stage: 'landed',
            raw_status: 'done',
            priority: 3,
          },
          {
            id: 'task-tag-4',
            title: 'Decision needed item',
            stage: 'queued',
            raw_status: 'needs_decision',
            priority: 0,
            tags: ['area:ui', 'role:lead'],
          },
        ],
      }),
    )!;

    assert.deepEqual(tagged.items[0]?.tags, ['area:ui', 'ux'], 'channel:*, status:*, priority:*, waiting:*, wl:*, secret:* excluded');
    assert.deepEqual(tagged.items[1]?.tags, ['area:store']);
    assert.deepEqual(tagged.items[2]?.tags, [], 'missing tags defaults to []');

    // 2. status, filter, scope=area:*, and #tag queries filter rows AND prevent truncated count inflation.
    const stInProg = projectPipelineItems(tagged, { stage: '', q: '', status: 'in_progress' });
    assert.deepEqual(stInProg.rows.map((r) => r.id), ['task-tag-2']);
    assert.equal(stInProg.displayCount, 1, 'status filter prevents items_truncated count inflation');
    assert.equal(stInProg.note, 'in latest 4');

    const stBlocked = projectPipelineItems(tagged, { stage: '', q: '', status: 'blocked' });
    assert.deepEqual(stBlocked.rows.map((r) => r.id), ['task-tag-1']);

    const stDone = projectPipelineItems(tagged, { stage: '', q: '', status: 'done' });
    assert.deepEqual(stDone.rows.map((r) => r.id), ['task-tag-3']);

    const areaScope = projectPipelineItems(tagged, { stage: '', q: '', scope: 'area:ui' });
    assert.deepEqual(areaScope.rows.map((r) => r.id), ['task-tag-1', 'task-tag-4']);
    assert.equal(areaScope.displayCount, 2);

    const hashTag = projectPipelineItems(tagged, { stage: '', q: '#area:ui #priority:1' });
    assert.deepEqual(hashTag.rows.map((r) => r.id), ['task-tag-1']);

    // Needs You typed wait merge (#waiting:me, filter=needs_you, reason:decision, scope=waiting:me).
    const parsedNy = tasksMod.parseTasksListResponse({
      ok: true,
      tasks: [
        {
          id: 'task-tag-1',
          title: 'UI blocked item',
          status: 'blocked',
          priority: 1,
          updated_at: 1_700_000_000_000,
          tags: ['area:ui'],
          waiting_on: [{ target: 'human:alice', kind: 'human', reason: 'Approve fix', since_ms: 1_700_000_000_000 }],
          attention: { reason: 'decision', since_ms: 1_700_000_000_000 },
        },
        {
          id: 'task-tag-4',
          title: 'Decision needed item',
          status: 'needs_decision',
          priority: 0,
          updated_at: 1_700_000_000_000,
          tags: ['area:ui', 'role:lead'],
          attention: { reason: 'decision', since_ms: 1_700_000_000_000 },
        },
      ],
      total: 2,
      proposals: [],
    })!;
    const nyBuckets = tasksMod.buildNeedsYou(parsedNy.tasks, { viewerHandle: 'alice' });

    const nyFiltered = projectPipelineItems(tagged, {
      stage: '',
      q: '',
      filter: 'needs_you',
      needsYou: nyBuckets,
      viewer: 'alice',
    });
    assert.deepEqual(nyFiltered.rows.map((r) => r.id), ['task-tag-1', 'task-tag-4']);
    assert.equal(nyFiltered.displayCount, 2);

    const waitMeScope = projectPipelineItems(tagged, {
      stage: '',
      q: '',
      scope: 'waiting:me',
      needsYou: nyBuckets,
      viewer: 'alice',
    });
    assert.deepEqual(waitMeScope.rows.map((r) => r.id), ['task-tag-1', 'task-tag-4']);

    const waitMeQ = projectPipelineItems(tagged, {
      stage: '',
      q: '#waiting:me #priority:1',
      needsYou: nyBuckets,
      viewer: 'alice',
    });
    assert.deepEqual(waitMeQ.rows.map((r) => r.id), ['task-tag-1']);

    // Direct typed waiting_on on PipelineItemRow matches #waiting:me without Needs You buckets.
    const directWait = parseTasksPipelineResponse(samplePayload({
      items: [
        { id: 'dw-me', title: 'Mine', status: 'in_progress', stage: 'in_flight', priority: 1, waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: 1 }] },
        { id: 'dw-other', title: 'Other', status: 'in_progress', stage: 'in_flight', priority: 1, waiting_on: [{ kind: 'human', target: 'human:bob', since_ms: 1 }] },
        { id: 'dw-done', title: 'Done', status: 'done', stage: 'landed', priority: 1, waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: 1 }] },
      ],
    }));
    assert.deepEqual(
      projectPipelineItems(directWait, { stage: '', q: '#waiting:me #priority:1', viewer: 'alice' }).rows.map((r) => r.id),
      ['dw-me'],
    );

    const ownerFilt = projectPipelineItems(tagged, { stage: '', q: '', filter: 'owner:worker-b' });
    assert.deepEqual(ownerFilt.rows.map((r) => r.id), ['task-tag-2']);

    const roleFilt = projectPipelineItems(tagged, { stage: '', q: '', filter: 'role:lead' });
    assert.deepEqual(roleFilt.rows.map((r) => r.id), ['task-tag-4']);

    // 3. Multi-space pipeline fan-out: handles degraded/revoked stores, cached fallback, and scopedTaskKey isolation.
    const msMod = await import('../tasks_multi_space.ts');
    const spaces = msMod.classifyTaskSpaces([
      { id: 'personal', displayName: 'Personal', isPrimary: true, isShared: false, health: 'live' },
      { id: 'team-alpha', displayName: 'Team Alpha', isShared: true, health: 'live' },
      { id: 'team-revoked', displayName: 'Revoked Team', isShared: true, health: 'revoked', error: 'access removed' },
    ]);
    const cacheMap = new Map<string, ReturnType<typeof parseTasksPipelineResponse>>();
    let revokedId = '';
    const multiRes = await msMod.fetchMultiSpacePipeline({
      spaces,
      cachedByStore: cacheMap as Map<string, NonNullable<ReturnType<typeof parseTasksPipelineResponse>>>,
      onRevokeStore: (sid) => { revokedId = sid; },
      fetchSpace: async (sp) => {
        if (sp.id === 'personal') {
          return parseTasksPipelineResponse(samplePayload({
            items: [{ id: 'shared-1', title: 'Personal copy', stage: 'queued', raw_status: 'todo', priority: 1 }],
          }));
        }
        return parseTasksPipelineResponse(samplePayload({
          items: [{ id: 'shared-1', title: 'Team copy', stage: 'working', raw_status: 'in_progress', priority: 0 }],
        }));
      },
    });
    assert.equal(revokedId, 'team-revoked');
    assert.equal(multiRes.entries.length, 2);
    assert.equal(multiRes.degraded_stores.length, 1);
    assert.equal(multiRes.degraded_stores[0]?.status, 'revoked');
    assert.notEqual(
      msMod.scopedTaskKey('personal', 'shared-1'),
      msMod.scopedTaskKey('team-alpha', 'shared-1'),
      'same task ID across two spaces produces distinct scopedTaskKey',
    );

    // 4. Static isolation: index.ts keeps zero static imports from tasks_pipeline.ts and tasks_multi_space.ts.
    const indexSrc = readFileSync(resolve(TASKS_UI, 'index.ts'), 'utf8');
    assert.equal(
      /^\s*import\s+(?!type\b)[^;\n]*['"]\.\/tasks_pipeline(?:\.js)?['"]/m.test(indexSrc),
      false,
      'index.ts must never statically import tasks_pipeline.js',
    );
    assert.equal(
      /^\s*import\s+(?!type\b)[^;\n]*['"]\.\/tasks_multi_space(?:\.js)?['"]/m.test(indexSrc),
      false,
      'index.ts must never statically import tasks_multi_space.js',
    );
    assert.equal(typeof tasksMod.prefetchTasksPipelineModule, 'function');
  });

  it('GP S2c (EC1-EC5): projectPipelineOutboxOverlay & resolvePipelineOutboxBadge cover badges, blocked/transitive 409 guards, chaining, task.decide, acked no-op, multi-space isolation, and empty fast path', () => {
    const projectOverlay = (pipeMod as Record<string, unknown>)['projectPipelineOutboxOverlay'] as
      | ((opts: {
          readonly input: Record<string, unknown>;
          readonly baseItems: readonly Record<string, unknown>[];
          readonly nowMs: number;
          readonly activeStoreId: string;
          readonly offline?: boolean;
        }) => {
          readonly overlay: readonly Record<string, unknown>[];
          readonly pendingByKey: ReadonlyMap<string, string>;
          readonly parkedKeys: ReadonlySet<string>;
          readonly offline: boolean;
          readonly activeStoreId: string;
        })
      | undefined;
    const resolveBadge = (pipeMod as Record<string, unknown>)['resolvePipelineOutboxBadge'] as
      | ((
          item: { readonly id: string; readonly storeId?: string },
          proj: {
            readonly pendingByKey: ReadonlyMap<string, string>;
            readonly parkedKeys: ReadonlySet<string>;
            readonly offline: boolean;
            readonly activeStoreId: string;
          },
        ) => { readonly state: string; readonly label: string; readonly tone: string } | null)
      | undefined;
    assert.equal(typeof projectOverlay, 'function', 'projectPipelineOutboxOverlay must be exported');
    assert.equal(typeof resolveBadge, 'function', 'resolvePipelineOutboxBadge must be exported');

    const nowMs = 1_700_000_000_000;
    const mkBaseItem = (id: string, overrides: Record<string, unknown> = {}) => {
      const parsed = parseTasksPipelineResponse(
        samplePayload({
          items: [
            {
              id,
              title: `Server ${id}`,
              stage: 'queued',
              stage_label: 'Queued',
              raw_status: 'todo',
              priority: 2,
              owner: 'alice',
              blocker_summary: 'Waiting on spec',
              stage_age_ms: 30_000,
              tags: ['area:ui'],
              ...overrides,
            },
          ],
        }),
      )!;
      const row = parsed.items[0]!;
      return {
        ...row,
        ...(overrides['storeId'] !== undefined ? { storeId: overrides['storeId'] } : {}),
        ...(overrides['storeLabel'] !== undefined ? { storeLabel: overrides['storeLabel'] } : {}),
        ...(overrides['isShared'] !== undefined ? { isShared: overrides['isShared'] } : {}),
      };
    };

    const mkOutbox = (
      entries: readonly Record<string, unknown>[],
      syncSnap: { readonly storeId?: string; readonly phase?: string; readonly authRequired?: boolean } = {
        storeId: 'default',
        phase: 'live',
      },
    ) => ({
      sync: {
        get value(): never {
          throw new Error('ReactiveCycleError trap: must use sync.peek(), never sync.value');
        },
        peek: () => syncSnap,
        subscribe: () => () => {},
      },
      outbox: {
        get value(): never {
          throw new Error('ReactiveCycleError trap: must use outbox.peek(), never outbox.value');
        },
        peek: () => entries,
        subscribe: () => () => {},
      },
      enqueue: async () => {
        throw new Error('unused');
      },
    });

    const mkInput = (
      entries: readonly Record<string, unknown>[],
      syncSnap?: { readonly storeId?: string; readonly phase?: string; readonly authRequired?: boolean },
      tasks: readonly unknown[] = [],
    ) => ({
      tasks,
      outbox: mkOutbox(entries, syncSnap),
      recentCreatedIds: new Set<string>(),
      pendingById: new Map<string, unknown>(),
      pendingTaskPatches: new Map<string, unknown>(),
      localTaskPatches: new Map<string, unknown>(),
    });

    const mkOp = (
      clientOpId: string,
      status: string,
      kind: string,
      payload: Record<string, unknown>,
      extra: Record<string, unknown> = {},
    ) => ({
      clientOpId,
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: [],
      ops: [],
      baseSnapshot: {},
      status,
      attempts: 0,
      createdAt: nowMs,
      action: { kind, payload },
      ...extra,
    });

    // EC5: empty-outbox fast path returns empty maps and null badge without reactive reads.
    const emptyProj = projectOverlay!({
      input: mkInput([]),
      baseItems: [mkBaseItem('t-1')],
      nowMs,
      activeStoreId: 'default',
    });
    assert.equal(emptyProj.overlay.length, 0);
    assert.equal(emptyProj.pendingByKey.size, 0);
    assert.equal(emptyProj.parkedKeys.size, 0);
    assert.equal(resolveBadge!({ id: 't-1' }, emptyProj), null);

    // EC1: Pending -> Queued (attempts >= 1, needsProbe, offline, reconnecting, paused_auth, authRequired) -> acked null.
    const baseT1 = mkBaseItem('t-1', { title: 'Original t-1' });
    const livePend = projectOverlay!({
      input: mkInput([mkOp('op-1', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-1', body: { title: 'Edited t-1' } })]),
      baseItems: [baseT1],
      nowMs,
      activeStoreId: 'default',
    });
    assert.equal(livePend.overlay.length, 1);
    assert.equal(livePend.overlay[0]?.['title'], 'Edited t-1');
    assert.deepEqual(resolveBadge!({ id: 't-1' }, livePend), { state: 'pending', label: 'Pending', tone: 'neutral' });

    for (const parkedExtra of [{ attempts: 1 }, { needsProbe: true }]) {
      const parkedProj = projectOverlay!({
        input: mkInput([
          mkOp('op-p', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-1', body: { title: 'Edited t-1' } }, parkedExtra),
        ]),
        baseItems: [baseT1],
        nowMs,
        activeStoreId: 'default',
      });
      assert.deepEqual(resolveBadge!({ id: 't-1' }, parkedProj), { state: 'queued', label: 'Queued', tone: 'neutral' });
    }

    for (const syncSnap of [
      { storeId: 'default', phase: 'offline' },
      { storeId: 'default', phase: 'reconnecting' },
      { storeId: 'default', phase: 'paused_auth' },
      { storeId: 'default', phase: 'live', authRequired: true },
    ]) {
      const offProj = projectOverlay!({
        input: mkInput([mkOp('op-o', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-1', body: { title: 'Offline edit' } })], syncSnap),
        baseItems: [baseT1],
        nowMs,
        activeStoreId: 'default',
      });
      assert.deepEqual(resolveBadge!({ id: 't-1' }, offProj), { state: 'queued', label: 'Queued', tone: 'neutral' });
    }

    // EC2: 409 conflict, failed, unknown, and transitive dependsOn preserve server state (empty AND populated inp.tasks).
    const casKeep = mkBaseItem('t-cas-keep', { title: 'Server keep v5', raw_status: 'todo', priority: 2, owner: 'alice', blocker_summary: 'Keep blocker' });
    const casFail = mkBaseItem('t-fail', { title: 'Server fail v3' });
    const casUnk = mkBaseItem('t-unk', { title: 'Server unk v2' });
    const casDep = mkBaseItem('t-dep', { title: 'Server dep v4' });
    const blockedOps = [
      mkOp('op-c', 'conflict', tasksMod.ACTION_TASK_UPDATE, { id: 't-cas-keep', body: { title: 'Local keep', status: 'done', priority: 0 } }),
      mkOp('op-f', 'failed', tasksMod.ACTION_TASK_UPDATE, { id: 't-fail', body: { title: 'Local fail' } }),
      mkOp('op-u', 'unknown', tasksMod.ACTION_TASK_UPDATE, { id: 't-unk', body: { title: 'Local unk' } }),
      mkOp('op-d1', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-dep', body: { title: 'Local dep' } }, { dependsOn: ['op-c'] }),
      mkOp('op-d2', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-cas-keep', body: { title: 'Local transitive' } }, { dependsOn: ['op-d1'] }),
    ];
    const blockedEmptyProj = projectOverlay!({
      input: mkInput(blockedOps),
      baseItems: [casKeep, casFail, casUnk, casDep],
      nowMs,
      activeStoreId: 'default',
    });
    assert.equal(blockedEmptyProj.overlay.length, 0, 'EC2: blocked & transitively dependent ops must not overwrite server rows');
    assert.deepEqual(resolveBadge!({ id: 't-cas-keep' }, blockedEmptyProj), { state: 'review', label: 'Needs review', tone: 'warn' });
    assert.deepEqual(resolveBadge!({ id: 't-fail' }, blockedEmptyProj), { state: 'review', label: 'Needs review', tone: 'danger' });
    assert.deepEqual(resolveBadge!({ id: 't-unk' }, blockedEmptyProj), { state: 'review', label: 'Needs review', tone: 'warn' });
    assert.deepEqual(resolveBadge!({ id: 't-dep' }, blockedEmptyProj), { state: 'queued', label: 'Queued', tone: 'neutral' });

    const populatedKeep = tasksMod.parseTaskRow({
      id: 't-cas-keep',
      title: 'Server keep v5',
      status: 'todo',
      priority: 2,
      version: 5,
      updated_at: nowMs,
    })!;
    const blockedPopProj = projectOverlay!({
      input: mkInput(blockedOps, undefined, [populatedKeep]),
      baseItems: [casKeep, casFail, casUnk, casDep],
      nowMs,
      activeStoreId: 'default',
    });
    assert.equal(
      blockedPopProj.overlay.some((o) => o['id'] === 't-cas-keep' && o['title'] !== 'Server keep v5'),
      false,
      'EC2: populated inp.tasks also preserves Server keep v5 on 409',
    );
    assert.deepEqual(resolveBadge!({ id: 't-cas-keep' }, blockedPopProj), { state: 'review', label: 'Needs review', tone: 'warn' });

    // EC3: sequential queued task.update ops chain, task.decide resolve applies, and acked expected_version:1 is a no-op.
    const chainItem = mkBaseItem('t-chain', { title: 'Server chain', raw_status: 'todo', priority: 2 });
    const decItem = mkBaseItem('t-dec', { title: 'Needs call', raw_status: 'needs_decision', priority: 1 });
    const ackItem = mkBaseItem('t-ack', { title: 'Server newer v9', raw_status: 'in_progress', priority: 1 });
    const ec3Proj = projectOverlay!({
      input: mkInput([
        mkOp('op-ch1', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-chain', body: { title: 'Chained title' } }),
        mkOp('op-ch2', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-chain', body: { priority: 0, status: 'in_progress' } }),
        mkOp('op-dec', 'queued', tasksMod.ACTION_TASK_DECIDE, { id: 't-dec', resume_status: 'in_progress', body: { action: 'resolve', answer: 'Ship' } }),
        mkOp('op-ack', 'acked', tasksMod.ACTION_TASK_UPDATE, { id: 't-ack', body: { expected_version: 1, title: 'Stale acked title' } }),
      ]),
      baseItems: [chainItem, decItem, ackItem],
      nowMs,
      activeStoreId: 'default',
    });
    const chainedOv = ec3Proj.overlay.find((o) => o['id'] === 't-chain');
    assert.equal(chainedOv?.['title'], 'Chained title');
    assert.equal(chainedOv?.['priority'], 0);
    assert.equal(chainedOv?.['status'], 'in_progress');
    assert.deepEqual(resolveBadge!({ id: 't-chain' }, ec3Proj), { state: 'pending', label: 'Pending', tone: 'neutral' });
    const decidedOv = ec3Proj.overlay.find((o) => o['id'] === 't-dec');
    assert.equal(decidedOv?.['status'], 'in_progress');
    assert.deepEqual(resolveBadge!({ id: 't-dec' }, ec3Proj), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.equal(ec3Proj.overlay.some((o) => o['id'] === 't-ack'), false, 'EC3: acked op must not overwrite newer server baseData row');
    assert.equal(resolveBadge!({ id: 't-ack' }, ec3Proj), null, 'EC3: acked op must not leave a badge');

    // EC4: multi-space storeId isolation (primary unset vs shared team, plus empty-storeId normalization & per-store dependsOn).
    const primRow = mkBaseItem('t-1', { title: 'Default t-1', raw_status: 'todo', priority: 1 });
    const teamRow = mkBaseItem('t-1', {
      title: 'Team t-1',
      raw_status: 'in_progress',
      stage: 'working',
      priority: 1,
      storeId: 'team',
      storeLabel: 'Team',
      isShared: true,
    });
    const teamRow2 = mkBaseItem('t-2', {
      title: 'Team t-2',
      raw_status: 'todo',
      priority: 2,
      storeId: 'team',
      storeLabel: 'Team',
      isShared: true,
    });

    // Empty storeId fixture normalizes to activeStoreId ('default') and only touches primary t-1.
    const defOnlyProj = projectOverlay!({
      input: mkInput([
        mkOp('op-def-empty-sid', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-1', body: { title: 'Default patched' } }, { storeId: '' }),
      ]),
      baseItems: [primRow, teamRow],
      nowMs,
      activeStoreId: 'default',
    });
    assert.equal(defOnlyProj.overlay.length, 1);
    assert.equal(defOnlyProj.overlay[0]?.['title'], 'Default patched');
    assert.equal(defOnlyProj.overlay[0]?.['storeId'], undefined);
    assert.deepEqual(resolveBadge!({ id: 't-1' }, defOnlyProj), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.equal(resolveBadge!({ id: 't-1', storeId: 'team' }, defOnlyProj), null);

    // Team-scoped op patches/badges only team's t-1 and preserves storeId/isShared/storeLabel; dependsOn stays scoped to team.
    const multiProj = projectOverlay!({
      input: mkInput([
        mkOp('op-team-c', 'conflict', tasksMod.ACTION_TASK_UPDATE, { id: 't-1', body: { title: 'Team conflict overwrite' } }, { storeId: 'team' }),
        mkOp('op-team-d', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-2', body: { title: 'Team blocked dep' } }, { storeId: 'team', dependsOn: ['op-team-c'] }),
        mkOp('op-def-ok', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-1', body: { title: 'Default unblocked' } }, { storeId: 'default' }),
      ]),
      baseItems: [primRow, teamRow, teamRow2],
      nowMs,
      activeStoreId: 'default',
    });
    assert.equal(multiProj.overlay.length, 1);
    assert.equal(multiProj.overlay[0]?.['title'], 'Default unblocked');
    assert.equal(multiProj.overlay[0]?.['storeId'], undefined);
    assert.deepEqual(resolveBadge!({ id: 't-1' }, multiProj), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.deepEqual(resolveBadge!({ id: 't-1', storeId: 'team' }, multiProj), { state: 'review', label: 'Needs review', tone: 'warn' });
    assert.deepEqual(resolveBadge!({ id: 't-2', storeId: 'team' }, multiProj), { state: 'queued', label: 'Queued', tone: 'neutral' });

    const teamOnlyProj = projectOverlay!({
      input: mkInput([
        mkOp('op-team-ok', 'queued', tasksMod.ACTION_TASK_UPDATE, { id: 't-1', body: { title: 'Team patched' } }, { storeId: 'team' }),
      ]),
      baseItems: [primRow, teamRow],
      nowMs,
      activeStoreId: 'default',
    });
    assert.equal(teamOnlyProj.overlay.length, 1);
    assert.equal(teamOnlyProj.overlay[0]?.['title'], 'Team patched');
    assert.equal(teamOnlyProj.overlay[0]?.['storeId'], 'team');
    assert.equal(teamOnlyProj.overlay[0]?.['isShared'], true);
    assert.equal(teamOnlyProj.overlay[0]?.['storeLabel'], 'Team');
    assert.equal(resolveBadge!({ id: 't-1' }, teamOnlyProj), null);
    assert.deepEqual(resolveBadge!({ id: 't-1', storeId: 'team' }, teamOnlyProj), { state: 'pending', label: 'Pending', tone: 'neutral' });
  });

  it('S4b: parses canonical leaf stage_counts/hold_counts and excludes held_external tasks from circuit breaker parked counts', () => {
    const parsed = parseTasksPipelineResponse(samplePayload({
      stage_counts: { blocked: 3, in_progress: 2, in_review: 1, approved: 4, submitted: 2, todo: 5, done: 9, cancelled: 3 },
      hold_counts: { waiting_on_dep: 1, held_external: 1, awaiting_decision: 0, failed_parked: 1 },
      todo_ready_count: 4,
      superseded_count: 1,
      items: [
        {
          id: 't-ext', title: 'Held on upstream', stage: 'queued', stage_label: 'Queued',
          raw_status: 'blocked', priority: 2, block_category: 'held_external',
          external_hold: { target: 'upstream-pr-42', reason: 'Waiting for v2.1' }, tags: [],
        },
        {
          id: 't-fail', title: 'Real failure', stage: 'queued', stage_label: 'Queued',
          raw_status: 'blocked', priority: 1, block_category: 'failed_parked', tags: [],
        },
        {
          id: 't-can', title: 'Cancelled work', stage: 'cancelled', stage_label: 'Cancelled',
          raw_status: 'cancelled', priority: 3, tags: [],
        },
      ],
      lane_health: {
        circuit_breaker: {
          configured: true, state: 'open', label: 'Open', circuit_open: true,
          parked_count: 2,
          parked_items: [
            { task_id: 't-ext', title: 'Held on upstream', reason: 'Waiting for v2.1' },
            { task_id: 't-fail', title: 'Real failure', reason: '3 consecutive failures' },
          ],
          external_pause_active: false,
        },
      },
    }));
    assert.ok(parsed);
    assert.equal(parsed.stage_counts?.approved, 4);
    assert.equal(parsed.stage_counts?.submitted, 2);
    assert.equal(parsed.stage_counts?.cancelled, 3);
    assert.equal(parsed.hold_counts?.held_external, 1);
    assert.equal(parsed.hold_counts?.failed_parked, 1);
    assert.equal(parsed.todo_ready_count, 4);
    assert.equal(parsed.superseded_count, 1);
    assert.equal(parsed.items.find((i) => i.id === 't-ext')?.external_hold?.target, 'upstream-pr-42');
    assert.equal(parsed.lane_health.circuit_breaker?.parked_count, 1, 'held_external excluded from breaker parked_count');
    assert.deepEqual(parsed.lane_health.circuit_breaker?.parked_items.map((p) => p.task_id), ['t-fail']);
  });

  it('splits Queued dag_waiting into deps and held without double-counting held_external in stage sublabel and drawer rows', () => {
    const mk = (
      summaryOver: Record<string, unknown>,
      extra: Record<string, unknown> = {},
    ) =>
      parseTasksPipelineResponse(
        samplePayload({
          ...extra,
          summary: {
            ...(samplePayload()['summary'] as Record<string, unknown>),
            queued: 16,
            ready: 0,
            dag_waiting: 16,
            attention_blocked: 0,
            stopped: 0,
            ...summaryOver,
          },
        }),
      )!;

    // (a) Live shape: queued=16, dag_waiting=16, waiting_on_dep=6, held_external=10 -> 6 deps · 10 held.
    const live = mk(
      { queued: 16, ready: 0, dag_waiting: 16, attention_blocked: 0, stopped: 0 },
      { hold_counts: { waiting_on_dep: 6, held_external: 10, awaiting_decision: 0, failed_parked: 0 } },
    );
    assert.equal(buildPipelineStages(live)[0]?.sub, '6 deps \u00b7 10 held');
    const buildDrawerRows = pipeMod.buildQueuedStageDrawerRows;
    assert.deepEqual(buildDrawerRows(live), [
      ['Ready to start', '0'],
      ['Waiting on deps', '6'],
      ['Held externally', '10'],
      ['Attention / blocked', '0'],
      ['Stopped', '0'],
      ['Oldest ready wait', '1m'],
    ]);

    // (b) All-held: dag_waiting=10, held_external=10 -> 10 held (no 0 deps); zero-queued still shows 0 ready.
    const allHeld = mk(
      { queued: 10, ready: 0, dag_waiting: 10, attention_blocked: 0, stopped: 0 },
      { hold_counts: { waiting_on_dep: 0, held_external: 10, awaiting_decision: 0, failed_parked: 0 } },
    );
    assert.equal(buildPipelineStages(allHeld)[0]?.sub, '10 held');
    assert.deepEqual(buildDrawerRows(allHeld).slice(0, 3), [
      ['Ready to start', '0'],
      ['Waiting on deps', '0'],
      ['Held externally', '10'],
    ]);
    const emptyQueued = mk(
      { queued: 0, ready: 0, dag_waiting: 0, attention_blocked: 0, stopped: 0 },
      { hold_counts: { waiting_on_dep: 0, held_external: 0, awaiting_decision: 0, failed_parked: 0 } },
    );
    assert.equal(buildPipelineStages(emptyQueued)[0]?.sub, '0 ready');

    // (c) Filtered source/executor, omitted hold_counts, and held_external=0 keep s.dag_waiting unchanged.
    const filtSource = mk(
      { queued: 16, ready: 0, dag_waiting: 16 },
      {
        source: 'feedback',
        hold_counts: { waiting_on_dep: 6, held_external: 10, awaiting_decision: 0, failed_parked: 0 },
      },
    );
    assert.equal(buildPipelineStages(filtSource)[0]?.sub, '16 deps');
    assert.equal(buildDrawerRows(filtSource).some(([k]) => k === 'Held externally'), false);
    assert.deepEqual(buildDrawerRows(filtSource)[1], ['Waiting on deps', '16']);

    const filtExec = mk(
      { queued: 16, ready: 0, dag_waiting: 16 },
      {
        executor: 'worker-1',
        hold_counts: { waiting_on_dep: 6, held_external: 10, awaiting_decision: 0, failed_parked: 0 },
      },
    );
    assert.equal(buildPipelineStages(filtExec)[0]?.sub, '16 deps');
    assert.equal(buildDrawerRows(filtExec).some(([k]) => k === 'Held externally'), false);

    const noHoldCounts = mk({ queued: 16, ready: 0, dag_waiting: 16 });
    assert.equal(buildPipelineStages(noHoldCounts)[0]?.sub, '16 deps');
    assert.equal(buildDrawerRows(noHoldCounts).some(([k]) => k === 'Held externally'), false);

    const zeroHeld = mk(
      { queued: 6, ready: 0, dag_waiting: 6 },
      { hold_counts: { waiting_on_dep: 6, held_external: 0, awaiting_decision: 0, failed_parked: 0 } },
    );
    assert.equal(buildPipelineStages(zeroHeld)[0]?.sub, '6 deps');
    assert.equal(buildDrawerRows(zeroHeld).some(([k]) => k === 'Held externally'), false);

    // (d) Partition edge cases: held_external > dag_waiting clamps without negatives; extra non-dep DagWaiting is preserved.
    const heldExceeds = mk(
      { queued: 8, ready: 0, dag_waiting: 5, attention_blocked: 3, stopped: 0 },
      { hold_counts: { waiting_on_dep: 0, held_external: 7, awaiting_decision: 0, failed_parked: 0 } },
    );
    assert.equal(buildPipelineStages(heldExceeds)[0]?.sub, '5 held \u00b7 3 blocked');
    assert.deepEqual(buildDrawerRows(heldExceeds).slice(1, 3), [
      ['Waiting on deps', '0'],
      ['Held externally', '5'],
    ]);

    const extraNonDepDagWaiting = mk(
      { queued: 12, ready: 0, dag_waiting: 12, attention_blocked: 0, stopped: 0 },
      { hold_counts: { waiting_on_dep: 4, held_external: 5, awaiting_decision: 0, failed_parked: 0 } },
    );
    // 5 held + 7 remaining DagWaiting = 12 (never drops queued count).
    assert.equal(buildPipelineStages(extraNonDepDagWaiting)[0]?.sub, '7 deps \u00b7 5 held');
    assert.deepEqual(buildDrawerRows(extraNonDepDagWaiting).slice(1, 3), [
      ['Waiting on deps', '7'],
      ['Held externally', '5'],
    ]);

    // (e) Multi-space merge: sums hold_counts/stage_counts when all entries provide them; drops when partial; preserves single-space.
    const mergeFn = pipeMod.mergeMultiSpacePipelines;

    const spA = { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true };
    const spB = { id: 'team', displayName: 'Team', isShared: true, isPrimary: false };
    const dataA = mk(
      { queued: 10, ready: 0, dag_waiting: 10 },
      {
        stage_counts: { blocked: 2, in_progress: 1, in_review: 1, approved: 3, submitted: 1, todo: 8, needs_decision: 1, done: 5, cancelled: 2 },
        hold_counts: { waiting_on_dep: 4, held_external: 6, awaiting_decision: 1, failed_parked: 0 },
      },
    );
    const dataB = mk(
      { queued: 6, ready: 0, dag_waiting: 6 },
      {
        stage_counts: { blocked: 1, in_progress: 2, in_review: 0, approved: 1, submitted: 2, todo: 4, needs_decision: 0, done: 3, cancelled: 1 },
        hold_counts: { waiting_on_dep: 2, held_external: 4, awaiting_decision: 0, failed_parked: 1 },
      },
    );
    const dataBNoCounts = mk({ queued: 6, ready: 0, dag_waiting: 6 });

    const singleMerged = mergeFn([{ space: spA, data: dataA, cached: false }], 'personal')!;
    assert.deepEqual(singleMerged.hold_counts, dataA.hold_counts);
    assert.deepEqual(singleMerged.stage_counts, dataA.stage_counts);
    assert.equal(buildPipelineStages(singleMerged)[0]?.sub, '4 deps \u00b7 6 held');

    const allPresentMerged = mergeFn(
      [
        { space: spA, data: dataA, cached: false },
        { space: spB, data: dataB, cached: false },
      ],
      'personal',
    )!;
    assert.deepEqual(allPresentMerged.hold_counts, {
      waiting_on_dep: 6,
      held_external: 10,
      awaiting_decision: 1,
      failed_parked: 1,
    });
    assert.deepEqual(allPresentMerged.stage_counts, {
      blocked: 3,
      in_progress: 3,
      in_review: 1,
      approved: 4,
      submitted: 3,
      todo: 12,
      needs_decision: 1,
      done: 8,
      cancelled: 3,
    });
    assert.equal(buildPipelineStages(allPresentMerged)[0]?.sub, '6 deps \u00b7 10 held');

    const partialMerged = mergeFn(
      [
        { space: spA, data: dataA, cached: false },
        { space: spB, data: dataBNoCounts, cached: false },
      ],
      'personal',
    )!;
    assert.equal(partialMerged.hold_counts ?? null, null, 'partial multi-space drops single-space hold_counts');
    assert.equal(partialMerged.stage_counts ?? null, null, 'partial multi-space drops single-space stage_counts');
    assert.equal(buildPipelineStages(partialMerged)[0]?.sub, '16 deps');
  });

  it('S6: separates in_review tasks from live reviewer actors (0, 1, and null telemetry)', () => {
    const baseSum = samplePayload()['summary'] as Record<string, unknown>;
    const zeroRev = parseTasksPipelineResponse(samplePayload({
      summary: { ...baseSum, working: 1, in_review: 5, in_flight: 6, workers_active: 1, workers_max: 4, reviewers_active: 0 },
    }))!;
    assert.equal(buildPipelineStages(zeroRev)[1]?.sub, '1 work \u00b7 5 in review');
    const wk0 = describePipelineLane(zeroRev, 'workers');
    assert.equal(wk0.fullVal, '1/4 \u00b7 0 reviewers');
    assert.match(wk0.detail, /0 live reviewers active \(5 tasks in review\)/);

    const nullRev = parseTasksPipelineResponse(samplePayload({
      summary: { ...baseSum, working: 0, in_review: 3, in_flight: 3, workers_active: 0, workers_max: null, reviewers_active: null },
    }))!;
    const wkNull = describePipelineLane(nullRev, 'workers');
    assert.equal(wkNull.fullVal, '0/\u2014 \u00b7 \u2014 reviewers');
    assert.match(wkNull.detail, /live reviewer telemetry unavailable \(\u2014\); 3 tasks in review/);
  });

  it('task-7684: syncPipelineTabsFade toggles LTR/RTL edge-fade cues and tasks.css adds flush end-padding + mask-image', () => {
    const attrs = new Set<string>();
    const fake = {
      clientWidth: 360,
      scrollWidth: 420,
      scrollLeft: 0,
      removeAttribute: (k: string) => { attrs.delete(k); },
      toggleAttribute: (k: string, force?: boolean) => {
        const next = force ?? !attrs.has(k);
        if (next) attrs.add(k); else attrs.delete(k);
        return next;
      },
    };
    const state = () => [attrs.has('data-fade-start'), attrs.has('data-fade-end')];

    pipeMod.syncPipelineTabsFade(fake);
    assert.deepEqual(state(), [false, true], 'start of overflowing strip fades end only');

    fake.scrollLeft = 24;
    pipeMod.syncPipelineTabsFade(fake);
    assert.deepEqual(state(), [true, true], 'mid-scroll fades both edges');

    fake.scrollLeft = 60;
    pipeMod.syncPipelineTabsFade(fake);
    assert.deepEqual(state(), [true, false], 'end of strip clears end fade');

    // RTL negative scrollLeft behaves symmetrically.
    fake.scrollLeft = -60;
    pipeMod.syncPipelineTabsFade(fake);
    assert.deepEqual(state(), [true, false], 'RTL end clears end fade');

    // Non-overflowing and hidden (0-width) strips clear both fades.
    fake.scrollWidth = 361;
    fake.scrollLeft = 0;
    pipeMod.syncPipelineTabsFade(fake);
    assert.deepEqual(state(), [false, false], 'within 1px tolerance clears both fades');

    fake.clientWidth = 0;
    fake.scrollWidth = 420;
    attrs.add('data-fade-end');
    pipeMod.syncPipelineTabsFade(fake);
    assert.deepEqual(state(), [false, false], 'zero clientWidth clears both fades');

    const tasksCss = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8');
    assert.match(
      tasksCss,
      /\.tp-items-tabs\s*\{[^}]*box-sizing:\s*border-box;[^}]*padding-inline:\s*var\(--imp-space-1\)\s+var\(--imp-space-3\);[^}]*scroll-padding-inline:\s*var\(--imp-space-5\);/s,
    );
    assert.match(tasksCss, /\.tp-items-tabs:dir\(rtl\)\s*\{\s*--_fade-s:\s*270deg;\s*--_fade-e:\s*90deg;\s*\}/);
    assert.match(tasksCss, /\.tp-items-tabs\[data-fade-end\]:not\(\[data-fade-start\]\)\s*\{[^}]*mask-image:\s*linear-gradient\(/s);
  });
});
