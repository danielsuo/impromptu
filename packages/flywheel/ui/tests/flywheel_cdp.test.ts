// Headless Chrome CDP E2E suite for `specs/flywheel.md` M2.2 4-band Desktop Control Plane:
// - Band 0 Verdict & global controls, Band 1 `Needs You` (<=5 + `+N more`, 0px collapse when 0),
//   strict `needs_you` bottom-nav badge inside full Workbench shell (`null` at 0), Band 2 5-box
//   pipeline + KPI explain popovers + interactive lane pills, Band 3a `Swarm Auto-Fixing` strip +
//   Band 3b 1-row-per-suite `Project Health` (non-blocking never red, zero 80%-proximity false warn),
//   and Band 4 lazy collapsed `Pipeline Items` & `Trends & Dwell` (zero `<imp-plot>` mounted until opened).
// - All M2.1 inline actions (`POST /api/flywheel/control`, `POST /api/flywheel/triage/{id}`,
//   `POST /api/flywheel/health/findings`, `Reopen`, `sync_dag_edges` dry-run->apply, `unpark_all > 5`
//   2-click confirm, `ProofReceipt` undo toast) with `client_op_id`, `< 100 ms` RAIL transitions,
//   0px overflow, WCAG AA contrast, and 0 console/page/CSP errors at 1440×900, 1024×768, and 375×812
//   in both Light and Dark themes.
import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const FW_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(FW_UI, '..', '..', '..');
const FLYWHEEL_SHORTCUTS = JSON.parse(
  execFileSync(
    'python3',
    ['-c', 'import json,sys,tomllib; print(json.dumps(tomllib.loads(open(sys.argv[1]).read()).get("ui",{}).get("shortcuts",[])))', resolve(REPO_ROOT, 'packages/flywheel/plugin.toml')],
    { encoding: 'utf8' },
  ),
) as Array<Record<string, unknown>>;
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_FLYWHEEL_SCREENSHOT_DIR'] ?? '';

const MIME: Readonly<Record<string, string>> = Object.freeze({
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
});

const CHROME = [
  process.env['IMP_CHROME_BIN'],
  process.env['CHROME_BIN'],
  '/usr/bin/google-chrome',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
].find((p): p is string => Boolean(p && existsSync(p))) ?? null;

function resolveAsset(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'clients/web/dist/theme.css');
  if (clean === '/theme/boot.css') return resolve(REPO_ROOT, 'clients/web/dist/boot.css');
  if (clean.startsWith('/core/host/')) {
    return resolve(REPO_ROOT, 'clients/web/core/host/dist', `${clean.slice('/core/host/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/transports/')) {
    return resolve(REPO_ROOT, 'clients/web/core/transports/dist', clean.slice('/core/transports/'.length));
  }
  if (clean.startsWith('/core/webmcp/')) {
    return resolve(REPO_ROOT, 'clients/web/core/webmcp/dist', clean.slice('/core/webmcp/'.length));
  }
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'clients/web/core/dist', clean.slice('/core/'.length));
  if (clean.startsWith('/components/')) {
    const rest = clean.slice('/components/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'clients/web/components' : 'clients/web/components/dist', rest);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice('/theme/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'clients/web/theme' : 'clients/web/theme/dist', rest);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice('/workbench/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'packages/workbench/ui' : 'packages/workbench/ui/dist', rest);
  }
  if (clean.startsWith('/tasks/')) return resolve(REPO_ROOT, 'packages/tasks/ui/dist', clean.slice('/tasks/'.length));
  if (clean.startsWith('/flywheel/')) {
    const rest = clean.slice('/flywheel/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'packages/flywheel/ui' : 'packages/flywheel/ui/dist', rest);
  }
  if (clean.startsWith('/plugin-assets/flywheel/0123456789abcdef/')) {
    return resolve(REPO_ROOT, 'packages/flywheel', clean.slice('/plugin-assets/flywheel/0123456789abcdef/'.length));
  }
  if (clean.startsWith('/plugin-assets/tasks/0123456789abcdef/')) {
    return resolve(REPO_ROOT, 'packages/tasks', clean.slice('/plugin-assets/tasks/0123456789abcdef/'.length));
  }
  return null;
}

interface SimState {
  scenario: 'needs_you' | 'clear' | 'many_parked';
  dispatchPaused: boolean;
  submitPaused: boolean;
  promotePaused: boolean;
  promoteBroken: boolean;
  breakerOpen: boolean;
  parked: Array<{ task_id: string; title: string; version: number; consecutive_failures: number; reason: string }>;
  healthAlerts: Array<{ suite_id: string; label: string; reason: string; age_ms?: number }>;
  healthSuiteOverrides: Record<string, Record<string, unknown>>;
  bindings: Array<{ binding_id: string; title: string; status: 'pending' | 'accepted' | 'deferred' | 'rejected'; rev: string; suite_id: string }>;
  unboundResolved: Record<string, { status: 'deferred' | 'rejected'; reason: string }>;
  retiredArchived: boolean;
  dagSynced: boolean;
  posts: Array<{ url: string; body: Record<string, unknown> }>;
  gets: Array<{ url: string; ifNoneMatch: string | null; status: number }>;
  autoEtag: boolean;
  seenTriageOps: Map<string, Record<string, unknown>>;
}

function createSim(scenario: SimState['scenario'] = 'needs_you'): SimState {
  const parked =
    scenario === 'many_parked'
      ? Array.from({ length: 6 }, (_, i) => ({
          task_id: `task-p${i + 1}`,
          title: `Recover worker shard ${i + 1}`,
          node_version: 10 + i,
          version: 10 + i,
          consecutive_failures: 3,
          reason: 'verify failed 3x (exit 1)',
        }))
      : scenario === 'clear'
        ? []
        : [
            {
              task_id: 'task-6612',
              title: 'Harden SSE reconnect backoff on mobile sleep',
              node_version: 7,
              version: 7,
              consecutive_failures: 3,
              reason: '3 consecutive verify failures',
            },
            {
              task_id: 'task-6619',
              title: 'Normalize plugin config schema defaults',
              version: 4,
              consecutive_failures: 3,
              reason: 'clippy -D warnings failed 3x',
            },
          ];
  return {
    scenario,
    dispatchPaused: false,
    submitPaused: false,
    promotePaused: false,
    promoteBroken: false,
    breakerOpen: false,
    parked,
    healthAlerts: [],
    healthSuiteOverrides: {},
    bindings:
      scenario === 'clear'
        ? [{ binding_id: 'bind-snoozed', title: 'Audit vendor LOC trend', status: 'deferred', rev: 'rv-2', suite_id: 'arch-vendor' }]
        : [
            { binding_id: 'bind-g10', title: 'clients/web/src/api_*.rs exceeded G10 ceiling (+42 LOC)', status: 'pending', rev: 'rv-1', suite_id: 'arch-oss' },
            { binding_id: 'bind-snoozed', title: 'Audit vendor LOC trend', status: 'deferred', rev: 'rv-2', suite_id: 'arch-vendor' },
          ],
    unboundResolved: {},
    retiredArchived: false,
    dagSynced: false,
    posts: [],
    gets: [],
    autoEtag: false,
    seenTriageOps: new Map(),
  };
}

function buildDashboard(sim: SimState, windowId: string, executor: string, source: string) {
  const now = 1_700_000_000_000;
  const pendingBindings = sim.bindings.filter((b) => b.status === 'pending');
  const snoozed = sim.bindings.filter((b) => b.status === 'deferred').length;
  const dismissed = sim.bindings.filter((b) => b.status === 'rejected').length;
  const attention: Array<Record<string, unknown>> = [];
  if (sim.promoteBroken) {
    attention.push({
      subject: 'lane:promote',
      kind: 'train',
      severity: 'blocking',
      priority: 0,
      title: 'Promote lane halted on culprit @512',
      detail: 'Canary health probe timed out at @512',
      blocks_count: 1,
      age_ms: 180_000,
      primary_action: 'kick_train',
    });
  }
  if (sim.breakerOpen) {
    attention.push({
      subject: 'breaker:dispatch',
      kind: 'breaker',
      severity: 'blocking',
      priority: 0,
      title: 'Dispatch circuit breaker open',
      detail: '3 consecutive task failures',
      blocks_count: 3,
      age_ms: 120_000,
      primary_action: 'reset_breaker',
    });
  }
  for (const ha of sim.healthAlerts) {
    attention.push({
      subject: `suite:${ha.suite_id}`,
      kind: 'gate',
      severity: 'blocking',
      priority: 0,
      title: `Health suite '${ha.label}' needs attention`,
      detail: ha.reason,
      blocks_count: 0,
      age_ms: ha.age_ms ?? 16_500_000,
      primary_action: 'run_health_suite',
      suite_id: ha.suite_id,
      source_id: `health:${ha.suite_id}`,
    });
  }
  for (const p of sim.parked) {
    attention.push({
      subject: `task:${p.task_id}`,
      kind: 'parked',
      severity: 'action_needed',
      priority: 1,
      title: p.title,
      detail: p.reason,
      blocks_count: 0,
      task_id: p.task_id,
      expected_version: p.version,
      age_ms: 420_000,
      primary_action: 'unpark_task',
      url: `/?view=tasks&task=${p.task_id}`,
    });
  }
  for (const b of pendingBindings) {
    attention.push({
      subject: `binding:${b.binding_id}`,
      kind: 'triage',
      severity: 'action_needed',
      priority: 1,
      title: b.title,
      detail: `Suite ${b.suite_id} · ratchet breach`,
      blocks_count: 0,
      binding_id: b.binding_id,
      suite_id: b.suite_id,
      age_ms: 600_000,
      primary_action: 'accept_triage',
    });
  }
  const blockingCount = attention.filter((a) => a['severity'] === 'blocking').length;
  const needsYou = attention.length;
  const autoFixing =
    sim.scenario === 'clear'
      ? []
      : [
          {
            subject: 'af:task-6698',
            task_id: 'task-6698',
            title: 'Split api_flywheel_hot helpers below G10 target',
            stage: 'working',
            stage_label: 'Working',
            suite_id: 'arch-oss',
            age_ms: 540_000,
            url: '/?view=tasks&task=task-6698',
          },
          {
            subject: 'af:task-6701',
            task_id: 'task-6701',
            title: 'Tighten idle RSS sampling budget',
            stage: 'in_review',
            stage_label: 'In Review',
            suite_id: 'runtime-efficiency',
            age_ms: 300_000,
            url: '/?view=tasks&task=task-6701',
          },
        ];

  const ready = 3;
  const dagWaiting = 4;
  const attBlocked = sim.parked.length;
  const queued = ready + dagWaiting + attBlocked;
  const verdict =
    sim.dispatchPaused && blockingCount === 0
      ? {
          state: needsYou > 0 ? 'needs_you' : 'healthy_idle',
          severity: needsYou > 0 ? 'action_needed' : 'none',
          needs_you_count: needsYou,
          blocking_count: 0,
          auto_fixing_count: autoFixing.length,
          live_promoted_rev: 512,
          last_promoted_binary_rev: 510,
          headline: 'Dispatch paused',
        }
      : needsYou > 0
        ? {
            state: 'needs_you',
            severity: blockingCount > 0 ? 'blocking' : 'action_needed',
            needs_you_count: needsYou,
            blocking_count: blockingCount,
            auto_fixing_count: autoFixing.length,
            live_promoted_rev: 512,
            last_promoted_binary_rev: 510,
            headline: blockingCount > 0
              ? `${needsYou} need you · ${blockingCount} blocking`
              : `${needsYou} ${needsYou === 1 ? 'item needs' : 'items need'} you · 4 in flight`,
          }
        : {
            state: 'healthy_idle',
            severity: 'none',
            needs_you_count: 0,
            blocking_count: 0,
            auto_fixing_count: 0,
            active_suites_count: 5,
            clean_suites_count: 5,
            live_promoted_rev: 512,
            last_promoted_binary_rev: 510,
            headline: 'All clear',
          };

  const buckets = Array.from({ length: 12 }, (_, i) => ({
    ts_ms: now - (12 - i) * 7_200_000,
    total: 4 + (i % 4),
    by_stage: { queued: 2, working: 1 + (i % 2), in_review: 1, approved: i % 2, submitted: 0 },
  }));
  const tBuckets = Array.from({ length: 12 }, (_, i) => ({
    ts_ms: now - (12 - i) * 7_200_000,
    count: 1 + (i % 2),
    rate_per_day: 12 + (i % 4),
  }));

  return {
    window: windowId,
    window_ms: 86_400_000,
    now_ms: now,
    snapshot_gen: sim.posts.length + 1,
    warming: false,
    executor,
    source,
    filters: { executor, source },
    summary: {
      active_wip: queued + 4 + 1 + 1,
      queued,
      ready,
      dag_waiting: dagWaiting,
      attention_blocked: attBlocked,
      stopped: 0,
      working: 3,
      in_review: 1,
      in_flight: 4,
      workers_active: 3,
      workers_max: 6,
      reviewers_active: 1,
      approved: 1,
      approved_waiting: 1,
      submitted: 1,
      submitted_promoting: 1,
      blocked: attBlocked,
      landed_in_window: 14,
      landed_today: 11,
      changes_per_hr: 0.58,
      rolling_1h_rate: 1.0,
      closed_no_change_in_window: 2,
      pending_triage_count: pendingBindings.length,
      live_promoted_rev: 512,
      last_promoted_binary_rev: 510,
      promoting_target_tip: 513,
      median_cycle_ms: 1_080_000,
      p90_cycle_ms: 2_340_000,
      bottleneck_stage: 'in_review',
      bottleneck_label: 'In Review',
    },
    stages: [
      { id: 'queued', label: 'Queued', is_active: true, count: queued, blocked_count: attBlocked, median_dwell_ms: 240_000, p90_dwell_ms: 540_000, oldest_dwell_ms: 720_000 },
      { id: 'working', label: 'Working', is_active: true, count: 3, blocked_count: 0, median_dwell_ms: 480_000, p90_dwell_ms: 900_000, oldest_dwell_ms: 960_000 },
      { id: 'in_review', label: 'In Review', is_active: true, count: 1, blocked_count: 0, median_dwell_ms: 300_000, p90_dwell_ms: 600_000, oldest_dwell_ms: 600_000 },
      { id: 'approved', label: 'Approved', is_active: true, count: 1, blocked_count: 0, median_dwell_ms: 60_000, p90_dwell_ms: 120_000, oldest_dwell_ms: 120_000 },
      { id: 'submitted', label: 'Promoting', is_active: true, count: 1, blocked_count: 0, median_dwell_ms: 120_000, p90_dwell_ms: 180_000, oldest_dwell_ms: 180_000 },
      { id: 'landed', label: 'Landed', is_active: false, count: 14, blocked_count: 0, median_dwell_ms: 1_080_000, p90_dwell_ms: 2_340_000, oldest_dwell_ms: 3_000_000 },
    ],
    pressure_series: { bucket_ms: 7_200_000, buckets },
    throughput_series: { bucket_ms: 7_200_000, buckets: tBuckets },
    executors: [
      { id: 'impromptu', label: 'Impromptu', active: 7, blocked: attBlocked, landed_in_window: 11, median_cycle_ms: 960_000 },
      { id: 'swarm', label: 'Swarm', active: 3, blocked: 0, landed_in_window: 3, median_cycle_ms: 1_320_000 },
    ],
    sources: [
      { id: 'store', label: 'Store', active: 8, blocked: attBlocked, landed_in_window: 12 },
      { id: 'health', label: 'Health', active: 2, blocked: 0, landed_in_window: 2 },
    ],
    merge_train: {
      merges_in_window: 14,
      success_rate: 1,
      rollback_count: 0,
      conflict_count: 0,
      queue_depth: 1,
      pending_promotions: 1,
      promoted_rev: 512,
      submit_status: sim.submitPaused ? 'paused' : 'ok',
      promote_status: sim.promoteBroken ? 'error' : sim.promotePaused ? 'paused' : 'ok',
      canary_phase: 'soaking',
    },
    verdict,
    attention_items: attention,
    attention_items_total: attention.length,
    auto_fixing: autoFixing,
    auto_fixing_total: autoFixing.length,
    triage_counts: {
      pending: pendingBindings.length,
      fixing: autoFixing.length,
      snoozed,
      dismissed,
    },
    health_triage_counts: {
      pending: pendingBindings.length,
      fixing: autoFixing.length,
      snoozed,
      dismissed,
    },
    lane_health: {
      dispatch: {
        state: sim.dispatchPaused ? 'paused' : 'running',
        paused: sim.dispatchPaused,
        active_count: 4,
        ready_count: ready,
        parked_count: attBlocked,
      },
      circuit_breaker: {
        state: sim.breakerOpen ? 'open' : sim.dispatchPaused ? 'paused' : 'closed',
        label: sim.breakerOpen ? 'Open' : sim.dispatchPaused ? 'Paused' : 'Closed',
        circuit_open: sim.breakerOpen,
        external_pause_active: sim.dispatchPaused,
        paused: sim.dispatchPaused,
        consecutive_failures: sim.breakerOpen ? 3 : 0,
        threshold: 3,
        parked_count: attBlocked,
        parked_items: sim.parked,
      },
      submit_lane: { state: sim.submitPaused ? 'paused' : 'ok', paused: sim.submitPaused, queued: 1, last_error: null },
      promote_lane: {
        state: sim.promoteBroken ? 'blocked' : sim.promotePaused ? 'paused' : 'ok',
        paused: sim.promotePaused,
        promoting: 1,
        live_promoted_rev: 512,
        target_tip: 513,
        blocked_culprit_rev: sim.promoteBroken ? 512 : null,
        last_error: sim.promoteBroken ? 'Canary probe timed out' : null,
      },
    },
    items: [
      {
        id: 'task-6710',
        title: 'Wire M2.2 4-band control plane',
        executor_id: 'impromptu',
        executor_label: 'Impromptu',
        source_id: 'store',
        source_label: 'Store',
        stage: 'working',
        stage_label: 'Working',
        is_active: true,
        raw_status: 'in_progress',
        priority: 0,
        stage_age_ms: 420_000,
        total_age_ms: 600_000,
        batch_tier: 'ui',
        change_ref: null,
        url: '/?view=tasks&task=task-6710',
      },
      {
        id: 'task-6714',
        title: 'Add docked M2.3 right drawer',
        executor_id: 'impromptu',
        executor_label: 'Impromptu',
        source_id: 'store',
        source_label: 'Store',
        stage: 'queued',
        stage_label: 'Queued',
        queued_bucket: 'dag_waiting',
        is_active: true,
        raw_status: 'todo',
        priority: 1,
        stage_age_ms: 900_000,
        total_age_ms: 900_000,
        batch_tier: 'ui',
        change_ref: null,
        blocks_count: 2,
        blocker: { category: 'dependency', label: 'Dependency', summary: 'Waiting on task-6710' },
        url: '/?view=tasks&task=task-6714',
      },
      ...sim.parked.map((p) => ({
        id: p.task_id,
        title: p.title,
        executor_id: 'impromptu',
        executor_label: 'Impromptu',
        source_id: 'store',
        source_label: 'Store',
        stage: 'queued',
        stage_label: 'Queued',
        queued_bucket: 'attention_blocked' as const,
        is_active: true,
        raw_status: 'blocked',
        priority: 1,
        stage_age_ms: 420_000,
        total_age_ms: 840_000,
        batch_tier: 'core',
        change_ref: null,
        blocker: { category: 'parked' as const, label: 'Parked', summary: p.reason },
        url: `/?view=tasks&task=${p.task_id}`,
      })),
      {
        id: 'task-6670',
        title: 'Land M2.1 inline control & triage APIs',
        executor_id: 'impromptu',
        executor_label: 'Impromptu',
        source_id: 'store',
        source_label: 'Store',
        stage: 'landed',
        stage_label: 'Landed',
        is_active: false,
        raw_status: 'done',
        priority: 0,
        stage_age_ms: 60_000,
        total_age_ms: 1_080_000,
        batch_tier: 'core',
        change_ref: '#512',
        url: '/?view=tasks&task=task-6670',
      },
    ],
  };
}

function buildHealth(sim: SimState) {
  const now = 1_700_000_000_000;
  const g10 = sim.bindings.find((b) => b.binding_id === 'bind-g10');
  const g10Unhandled = g10?.status === 'pending';
  const unbRes = sim.unboundResolved['fp-unbound-1'] ?? null;
  const suites: Array<Record<string, unknown>> = [
    {
      suite_id: 'verify-fast',
      label: 'Fast Verifier',
      kind: 'static',
      gate: 'blocking',
      enabled: true,
      configured: true,
      last_run_at_ms: now - 180_000,
      last_promoted_rev: 512,
      last_status: 'pass',
      ratchet_ok: true,
      display_status: 'passing',
      freshness: { state: 'current', label: '@512 · 3m ago', detail: 'Current at @512', fix_promoted_since_run: false },
      counts: { at_goal: 4 },
      metrics: [{ id: 'core_deps', label: 'Core forbidden deps', value: 0, unit: 'edges', direction: 'down', baseline: 0, target: 0 }],
      open_violations: [],
      history: [],
    },
    {
      suite_id: 'arch-oss',
      label: 'OSS Architecture',
      kind: 'static',
      gate: 'triage',
      enabled: true,
      configured: true,
      snapshot_version: 19,
      last_run_at_ms: now - 300_000,
      last_promoted_rev: 512,
      last_status: g10Unhandled || !unbRes ? 'fail' : 'pass',
      ratchet_ok: !g10Unhandled,
      display_status: sim.scenario === 'clear' ? 'passing' : g10Unhandled || !unbRes ? 'needs_triage' : 'fixing',
      freshness: { state: 'current', label: '@512 · 5m ago', detail: 'Current at @512', fix_promoted_since_run: false },
      counts: {
        unhandled_errors: sim.scenario === 'clear' ? 0 : (g10Unhandled ? 1 : 0) + (unbRes ? 0 : 1),
        fixing: sim.scenario === 'clear' ? 0 : 1,
        snoozed: unbRes?.status === 'deferred' ? 1 : 0,
        dismissed: unbRes?.status === 'rejected' ? 1 : 0,
        over_limit: sim.scenario === 'clear' ? 0 : g10Unhandled ? 1 : 0,
        within_limit: 2,
        at_goal: 6,
      },
      linked_tasks: sim.scenario === 'clear' ? [] : ['task-6698'],
      metrics: [
        { id: 'ui_domain_api_loc', label: 'UI domain API LOC (G10)', value: g10Unhandled ? 24_819 : 24_700, unit: 'loc', direction: 'down', baseline: 24_777, target: 1_500 },
        { id: 'l2_sibling_dep_edges', label: 'L2 sibling edges (G1)', value: 6, unit: 'edges', direction: 'down', baseline: 6, target: 0 },
      ],
      open_violations:
        sim.scenario === 'clear'
          ? []
          : [
              ...(g10
                ? [{
                    fingerprint: 'fp-g10',
                    gate_id: 'G10',
                    severity: 'error',
                    summary: g10.title,
                    binding_id: g10.binding_id,
                    binding_revision: g10.rev,
                    ...(g10.status === 'deferred' || g10.status === 'rejected'
                      ? { resolution: { status: g10.status, reason: g10.status } }
                      : {}),
                  }]
                : []),
              {
                fingerprint: 'fp-unbound-1',
                gate_id: 'G11',
                severity: 'error',
                summary: 'Unbound helper complexity exceedance in clients/web/src/flywheel_routes.rs',
                path: 'clients/web/src/flywheel_routes.rs',
                line: 88,
                ...(unbRes ? { resolution: { status: unbRes.status, reason: unbRes.reason } } : {}),
              },
            ],
      history: [],
    },
    {
      suite_id: 'arch-vendor',
      label: 'Vendor Architecture',
      kind: 'static',
      gate: 'advisory',
      enabled: true,
      configured: true,
      trigger_paths: ['vendor/**'],
      last_run_at_ms: now - 900_000,
      last_promoted_rev: 510,
      last_relevant_rev: 510,
      last_status: 'warn',
      ratchet_ok: true,
      display_status: 'passing',
      freshness: { state: 'current', label: '@510 · 15m ago', detail: 'No vendor changes since @510', fix_promoted_since_run: false },
      counts: { baseline_capped: 2, within_limit: 2, at_goal: 3, snoozed: 1 },
      metrics: [
        { id: 'vendor_deploy_loc', label: 'Vendor deploy LOC (G12)', value: 29_097, unit: 'loc', direction: 'down', baseline: 29_110, target: 4_000 },
      ],
      open_violations: [
        { fingerprint: 'fp-vcap', gate_id: 'G12', severity: 'warning', summary: 'Vendor deploy LOC baseline-capped', baseline_capped: true },
      ],
      history: [],
    },
    {
      suite_id: 'runtime-efficiency',
      label: 'Runtime Efficiency',
      kind: 'perf',
      gate: 'triage',
      enabled: true,
      configured: true,
      schedule_cron: '0 */6 * * *',
      last_run_at_ms: now - 3_600_000,
      last_status: 'pass',
      ratchet_ok: true,
      display_status: sim.scenario === 'clear' ? 'passing' : 'fixing',
      freshness: { state: 'scheduled_ok', label: '1h ago · next 5h', detail: 'On 6h schedule', fix_promoted_since_run: false },
      counts: { fixing: sim.scenario === 'clear' ? 0 : 1, at_goal: 3 },
      linked_tasks: sim.scenario === 'clear' ? [] : ['task-6701'],
      metrics: [],
      open_violations: [],
      history: [],
    },
    {
      suite_id: 'dag_integrity',
      label: 'DAG Integrity',
      kind: 'static',
      gate: 'advisory',
      enabled: true,
      configured: true,
      last_run_at_ms: now - 420_000,
      last_promoted_rev: 512,
      last_status: sim.dagSynced || sim.scenario === 'clear' ? 'pass' : 'warn',
      ratchet_ok: true,
      display_status: sim.dagSynced || sim.scenario === 'clear' ? 'passing' : 'advisory',
      freshness: { state: 'current', label: '@512 · 7m ago', detail: 'Current at @512', fix_promoted_since_run: false },
      counts: { unhandled_warnings: sim.dagSynced || sim.scenario === 'clear' ? 0 : 1 },
      metrics: [],
      open_violations:
        sim.dagSynced || sim.scenario === 'clear'
          ? []
          : [{
              fingerprint: 'fp-dag-1',
              gate_id: 'DAG-01',
              severity: 'warning',
              summary: 'task-6714 mentions depends on task-6710 without edge',
            }],
      history: [],
    },
  ];
  if (!sim.retiredArchived) {
    suites.push({
      suite_id: 'arch-static',
      label: 'Legacy Static Arch',
      kind: 'static',
      gate: 'advisory',
      enabled: false,
      configured: false,
      last_run_at_ms: now - 86_400_000,
      last_status: 'fail',
      ratchet_ok: false,
      metrics: [],
      open_violations: [],
      history: [],
    });
  }
  for (const [sid, patch] of Object.entries(sim.healthSuiteOverrides)) {
    const idx = suites.findIndex((s) => s['suite_id'] === sid);
    if (idx >= 0) suites[idx] = { ...suites[idx]!, ...patch };
    else suites.unshift({ suite_id: sid, ...patch });
  }
  return {
    now_ms: now,
    current_promoted_rev: 512,
    triage_counts: {
      pending: sim.bindings.filter((b) => b.status === 'pending').length,
      fixing: sim.scenario === 'clear' ? 0 : 2,
      snoozed: sim.bindings.filter((b) => b.status === 'deferred').length,
      dismissed: sim.bindings.filter((b) => b.status === 'rejected').length,
    },
    suites,
  };
}

const HARNESS_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <meta http-equiv="Content-Security-Policy" content="default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self';" />
  <title>Flywheel M2.2 Control Plane CDP</title>
  <script type="importmap">
  {
    "imports": {
      "@imp/core/": "/core/",
      "@imp/components/": "/components/",
      "@imp/theme": "/theme/index.js",
      "@imp/theme/": "/theme/"
    }
  }
  </script>
  <link rel="stylesheet" href="/theme/theme.css" />
  <link rel="stylesheet" href="/theme/themes/terminal-one-dark.css" />
  <link rel="stylesheet" href="/theme/boot.css" />
  <link rel="stylesheet" href="/workbench/shell.css" />
  <link rel="stylesheet" href="/workbench/topbar.css" />
  <link rel="stylesheet" href="/workbench/bottombar.css" />
  <link rel="stylesheet" href="/workbench/omnibox.css" />
  <link rel="stylesheet" href="/workbench/settings.css" />
  <link rel="stylesheet" href="/workbench/feedback.css" />
  <link rel="stylesheet" href="/flywheel/flywheel.css" />
  <link rel="stylesheet" href="/components/shell.css" />
  <link rel="stylesheet" href="/components/pane.css" />
  <link rel="stylesheet" href="/components/split.css" />
  <link rel="stylesheet" href="/components/tabs.css" />
  <link rel="stylesheet" href="/components/button.css" />
  <link rel="stylesheet" href="/components/badge.css" />
  <link rel="stylesheet" href="/components/icon.css" />
  <link rel="stylesheet" href="/components/plot.css" />
  <link rel="stylesheet" href="/components/popover.css" />
  <link rel="stylesheet" href="/components/drawer.css" />
  <link rel="stylesheet" href="/components/sheet.css" />
  <link rel="stylesheet" href="/components/dialog.css" />
  <link rel="stylesheet" href="/components/confirm_gate.css" />
  <link rel="stylesheet" href="/components/select.css" />
  <link rel="stylesheet" href="/components/skeleton.css" />
  <link rel="stylesheet" href="/components/state_card.css" />
  <link rel="stylesheet" href="/components/toast.css" />
  <link rel="stylesheet" href="/components/section.css" />
  <link rel="stylesheet" href="/components/decision_card.css" />
  <style>
    html, body { margin: 0; padding: 0; height: 100%; overflow: hidden; }
    #app { height: 100%; }
  </style>
</head>
<body>
  <div id="app"></div>
  <script>
    window.__fwShifts = [];
    if (typeof PerformanceObserver === 'function') {
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          window.__fwShifts.push({
            value: e.value,
            hadRecentInput: Boolean(e.hadRecentInput),
            sources: (e.sources || []).map((s) => {
              const n = s.node;
              const inFw = Boolean(n && n.nodeType === 1 && n.closest && n.closest('imp-flywheel-view'));
              const label = n && n.nodeType === 1
                ? n.tagName + (n.className ? '.' + String(n.className).trim().replace(/\\s+/g, '.') : '')
                : 'null';
              return { inFw, label };
            }),
          });
        }
      }).observe({ type: 'layout-shift', buffered: true });
    }
  </script>
  <script type="module">
    window.__fwErrs = [];
    window.addEventListener('error', (e) => window.__fwErrs.push('error:' + e.message));
    window.addEventListener('unhandledrejection', (e) => window.__fwErrs.push('rejection:' + String(e.reason)));
    document.addEventListener('securitypolicyviolation', (e) => window.__fwErrs.push('csp:' + e.violatedDirective));
    import * as clientMod from '/core/host/client.js';
    import * as themeMod from '/theme/theme.js';
    import * as wb from '/workbench/shell.js';
    import * as tasksPlugin from '/tasks/index.js';
    themeMod.bootstrapTheme();
    const client = clientMod.createImpClient({ baseUrl: location.origin, mode: 'cookie' });
    const withTasks = location.pathname !== '/no-tasks';
    const withDiff = location.pathname === '/with-diff';
    const fullNav = location.pathname === '/s5b' || location.pathname === '/no-flywheel';
    const mounted = wb.mountWorkbench(document.getElementById('app'), {
      client,
      connectEvents: false,
      loadPlugins: true,
      initialPages: [
        { id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', nav: 'primary', navOrder: 10, defaultPriority: 10, layout: 'pane', widget: 'swarm.feed', params: ['channel', 'thread'] },
        ...(fullNav ? [{ id: 'brief', plugin: 'swarm', title: 'Brief', icon: 'inbox', nav: 'primary', navOrder: 15, defaultPriority: 15, layout: 'pane', widget: 'swarm.brief', params: ['item'] }] : []),
        ...(withTasks ? [{ id: 'tasks', plugin: 'tasks', title: 'Tasks', icon: 'check-square', nav: 'primary', navOrder: 30, defaultPriority: 20, layout: 'split', widget: 'tasks.board', detailWidget: 'tasks.detail', detailParam: 'task', params: ['task', 'tab', 'scope', 'focus', 'status', 'filter', 'q', 'window', 'stage', 'section', 'lens', 'horizon', 'store_id'] }] : []),
        { id: 'agents', plugin: 'swarm', title: 'Agents', icon: 'bot', nav: 'primary', navOrder: 40, defaultPriority: 40, layout: 'pane', widget: 'swarm.agents', params: ['agent', 'human', 'focus', 'status', 'q'] },
        ...(fullNav ? [{ id: 'quota', plugin: 'models', title: 'Quota', icon: 'gauge', nav: 'primary', navOrder: 50, defaultPriority: 50, layout: 'pane', widget: 'models.quota', params: ['focus'] }] : []),
        ...(withDiff ? [{ id: 'diff', plugin: 'diff', title: 'Diff', icon: 'git-compare', nav: 'none', navOrder: 90, defaultPriority: 90, layout: 'pane', widget: 'diff.view', params: ['change', 'task'] }] : []),
      ],
    });
    if (withTasks) tasksPlugin.createTasksNavPlugin(mounted, { pollOnSeq: false });
    window.__fwCdp = { mounted, themeMod };
  </script>
</body>
</html>`;

const OFFLINE_HARNESS_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <meta http-equiv="Content-Security-Policy" content="default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self';" />
  <title>Flywheel M3.2/M3.3 Offline & Glance CDP</title>
  <script type="importmap">
  {
    "imports": {
      "@imp/core/": "/core/",
      "@imp/components/": "/components/",
      "@imp/theme": "/theme/index.js",
      "@imp/theme/": "/theme/"
    }
  }
  </script>
  <link rel="stylesheet" href="/theme/theme.css" />
  <link rel="stylesheet" href="/flywheel/flywheel.css" />
  <link rel="stylesheet" href="/components/button.css" />
  <link rel="stylesheet" href="/components/badge.css" />
  <link rel="stylesheet" href="/components/icon.css" />
  <link rel="stylesheet" href="/components/popover.css" />
  <link rel="stylesheet" href="/components/drawer.css" />
  <link rel="stylesheet" href="/components/sheet.css" />
  <link rel="stylesheet" href="/components/dialog.css" />
  <link rel="stylesheet" href="/components/confirm_gate.css" />
  <link rel="stylesheet" href="/components/select.css" />
  <link rel="stylesheet" href="/components/state_card.css" />
  <link rel="stylesheet" href="/components/toast.css" />
  <link rel="stylesheet" href="/components/section.css" />
  <link rel="stylesheet" href="/components/decision_card.css" />
  <style>
    html, body { margin: 0; padding: 0; height: 100%; background: var(--imp-bg); color: var(--imp-fg); }
    #app { height: 100%; }
    #glance-stage { padding: 12px; display: grid; gap: 12px; }
  </style>
</head>
<body>
  <div id="app"></div>
  <div id="glance-stage" hidden></div>
  <script type="module">
    window.__fwErrs = [];
    window.addEventListener('error', (e) => window.__fwErrs.push('error:' + e.message));
    window.addEventListener('unhandledrejection', (e) => window.__fwErrs.push('rejection:' + String(e.reason)));
    document.addEventListener('securitypolicyviolation', (e) => window.__fwErrs.push('csp:' + e.violatedDirective));

    // Minimal Zone B ImpHost bridge stub for foreground resume & network change verification.
    const resumeCbs = new Set();
    const pauseCbs = new Set();
    const netCbs = new Set();
    window.ImpHost = {
      kind: 'ios',
      bridgeVersion: 1,
      protocol: 'imp-host-v1',
      version: 1,
      capabilities: ['lifecycle.v1'],
      lifecycle: {
        onResume(fn) { resumeCbs.add(fn); return () => resumeCbs.delete(fn); },
        onPause(fn) { pauseCbs.add(fn); return () => pauseCbs.delete(fn); },
        onNetworkChange(fn) { netCbs.add(fn); return () => netCbs.delete(fn); },
        onDeepLink() { return () => {}; },
        onMemoryWarning() { return () => {}; },
      },
    };

    import * as themeMod from '/theme/theme.js';
    import * as idbMod from '/core/idb.js';
    import * as stateMod from '/core/state.js';
    import * as reactiveMod from '/core/reactive.js';
    import * as fwMod from '/flywheel/index.js';

    themeMod.bootstrapTheme();
    const qs = new URLSearchParams(location.search);
    const mode = qs.get('mode') || 'live';
    const inst = qs.get('inst') || 'cdp-m32';
    const initParams = { view: qs.get('view') || 'flywheel' };
    for (const k of ['window', 'executor', 'source', 'scope', 'section', 'tab', 'focus']) {
      const v = qs.get(k);
      if (v) initParams[k] = v;
    }

    const storage = idbMod.createIdbStorage({
      instanceId: inst,
      principalHash: 'ph-cdp',
      storeId: 'default',
    });
    let emitSync = () => {};
    const state = stateMod.createState({
      storeId: 'default',
      instanceId: inst,
      principalHash: 'ph-cdp',
      storage,
      locks: idbMod.createLeaderLock({ locks: null, storage: null }),
      channelFactory: () => null,
      url: null,
      reconnectMaskMs: 0,
      retryBaseMs: 25,
      transport: {
        connect(_cursor, onEvent) { emitSync = onEvent; },
        async read() { return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 1 }; },
        async commit() { throw new Error('unexpected store commit'); },
      },
    });
    await state.ready;
    if (mode === 'live') {
      emitSync({ kind: 'hello', storeId: 'default', headSeq: 1 });
      emitSync({ kind: 'status', state: 'live' });
    } else {
      emitSync({ kind: 'status', state: 'offline' });
    }

    const calls = [];
    const navs = [];
    const deltaCbs = new Set();
    const ctxState = {
      netBlocked: mode !== 'live',
      calls,
      navs,
      hydrateMs: null,
      dbName: storage.dbName,
      storage,
      state,
      fwMod,
      idbMod,
      themeMod,
      ctrl: null,
      emitSync: (ev) => emitSync(ev),
      emitDelta: (ev) => { for (const fn of [...deltaCbs]) fn(ev); },
      emitResume: (hiddenMs = 4000) => { for (const fn of resumeCbs) fn({ hiddenMs }); },
      emitNetwork: (online) => { for (const fn of netCbs) fn(online); },
      setParams: null,
      readPageKeys: async () => {
        const db = await storage.open();
        if (!db) return [];
        return await new Promise((ok, fail) => {
          const r = db.transaction(['pages'], 'readonly').objectStore('pages').getAllKeys();
          r.onsuccess = () => ok(r.result.map(String).sort());
          r.onerror = () => fail(r.error);
        });
      },
    };
    window.__fwOff = ctxState;

    let curParams = { ...initParams };
    const paramSubs = new Set();
    const setParams = (next) => {
      curParams = next;
      for (const fn of [...paramSubs]) fn(curParams);
    };
    ctxState.setParams = setParams;
    const ac = new AbortController();
    const client = {
      async fetch(url, init) {
        const method = (init?.method || 'GET').toUpperCase();
        const inm = new Headers(init?.headers).get('If-None-Match');
        calls.push({ url, method, inm });
        if (ctxState.netBlocked) {
          throw new TypeError('Failed to fetch (simulated offline)');
        }
        return fetch(url, init);
      },
    };

    let factory = null;
    fwMod.registerWidgets(
      { register: (_m, opts) => { factory = opts.factory; } },
      {
        client,
        state,
        storage,
        signal: ac.signal,
        navigate(next) {
          navs.push(next);
          setParams({ ...curParams, ...next });
        },
        onController(c) { ctxState.ctrl = c; },
      },
    );

    const app = document.getElementById('app');
    const t0 = performance.now();
    const checkHydrated = () => {
      const v = app.querySelector('imp-flywheel-view');
      if (v && v.dataset.fromCache === 'true' && v.querySelector('.fw-status-strip[data-state="offline"]:not([hidden])') && v.querySelector('.fw-suite-row')) {
        if (ctxState.hydrateMs === null) ctxState.hydrateMs = performance.now() - t0;
        return true;
      }
      return false;
    };
    const mo = new MutationObserver(() => {
      if (checkHydrated()) mo.disconnect();
    });
    mo.observe(app, { subtree: true, childList: true, attributes: true });
    factory(app, {
      params: {
        peek: () => curParams,
        subscribe: (fn) => { paramSubs.add(fn); return () => paramSubs.delete(fn); },
      },
      state,
      subscribeScopedDelta: (_filter, fn) => { deltaCbs.add(fn); return () => deltaCbs.delete(fn); },
      signal: ac.signal,
    });
    if (checkHydrated()) mo.disconnect();
    state.setActionsSettled(true);
    ctxState.ready = true;
  </script>
</body>
</html>`;

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  consoleErrors: string[];
  close(): Promise<void>;
}

async function openCdp(wsUrl: string): Promise<Cdp> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((ok, fail) => {
    ws.addEventListener('open', () => ok(), { once: true });
    ws.addEventListener('error', (e) => fail(e), { once: true });
  });
  let seq = 1;
  const consoleErrors: string[] = [];
  const pending = new Map<number, { ok: (v: Record<string, unknown>) => void; fail: (e: Error) => void }>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message: string };
    };
    if (
      msg.method === 'Runtime.consoleAPICalled' &&
      (msg.params?.['type'] === 'error' || msg.params?.['type'] === 'warning')
    ) {
      consoleErrors.push(JSON.stringify(msg.params['args'] ?? []));
    }
    if (msg.method === 'Log.entryAdded') {
      const entry = msg.params?.['entry'] as { level?: string } | undefined;
      if (entry?.level !== 'verbose') {
        consoleErrors.push(JSON.stringify(entry ?? {}));
      }
    }
    if (msg.method === 'Runtime.exceptionThrown') {
      consoleErrors.push(JSON.stringify(msg.params['exceptionDetails'] ?? {}));
    }
    if (typeof msg.id === 'number') {
      const h = pending.get(msg.id);
      if (h) {
        pending.delete(msg.id);
        if (msg.error) h.fail(new Error(msg.error.message));
        else h.ok(msg.result ?? {});
      }
    }
  });
  const cdp: Cdp = {
    consoleErrors,
    send(method, params) {
      const id = seq++;
      return new Promise((ok, fail) => {
        pending.set(id, { ok, fail });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    async close() {
      ws.close();
    },
  };
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Log.enable');
  return cdp;
}

async function evalJs<T>(cdp: Cdp, body: string): Promise<T> {
  const res = await cdp.send('Runtime.evaluate', {
    expression: `(async () => { ${body} })()`,
    awaitPromise: true,
    returnByValue: true,
  });
  if (res['exceptionDetails']) {
    throw new Error(`CDP eval error: ${JSON.stringify(res['exceptionDetails'])}`);
  }
  return (res['result'] as { value: T }).value;
}

async function waitFor(cdp: Cdp, predExpr: string, timeoutMs = 8_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await evalJs<boolean>(cdp, `return Boolean(${predExpr});`)) return;
    await new Promise((r) => setTimeout(r, 30));
  }
  const diag = await evalJs<string>(cdp, `return JSON.stringify({ href: location.href, gate: Boolean(document.querySelector('imp-confirm-gate[open]')), notice: document.querySelector('.fw-notice-banner:not([hidden])')?.textContent ?? null, errs: window.__fwErrs, inspect: window.__fwCdp?.mounted?.inspect?.(), html: document.querySelector('imp-flywheel-view')?.outerHTML?.slice(0, 400) ?? null });`).catch((e) => String(e));
  throw new Error(`Timed out waiting for: ${predExpr} | diag=${diag} | console=${cdp.consoleErrors.join('; ')}`);
}

async function readBody(req: IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.from(c));
  const raw = Buffer.concat(chunks).toString('utf8').trim();
  return raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
}

async function trustedClick(cdp: Cdp, findBtnBody: string): Promise<void> {
  const pt = await evalJs<{ x: number; y: number }>(cdp, `
    let el = (() => { ${findBtnBody} })();
    if (!el) throw new Error('trustedClick target missing');
    const host = el.closest('[data-state="entering"], [data-slide-state="entering"]');
    if (host) await Promise.allSettled(host.getAnimations().map((a) => a.finished));
    el = (() => { ${findBtnBody} })();
    if (!el) throw new Error('trustedClick target missing after enter');
    el.scrollIntoView({ block: 'center' });
    const r = el.getBoundingClientRect();
    return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
  `);
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
}

async function acceptConfirmGate(cdp: Cdp, shotName?: string): Promise<void> {
  await waitFor(cdp, `Boolean(document.querySelector('imp-confirm-gate[open] button[data-part="confirm"]'))`);
  if (shotName) await saveShot(cdp, shotName);
  // Wait for the 350ms anti-clickjack guard to clear and confirm button to enable.
  await waitFor(cdp, `document.querySelector('imp-confirm-gate[open] button[data-part="confirm"]')?.disabled === false`);
  // Verify synthetic untrusted .click() is rejected by requireTrusted.
  const stillOpen = await evalJs<boolean>(cdp, `
    document.querySelector('imp-confirm-gate[open] button[data-part="confirm"]').click();
    return Boolean(document.querySelector('imp-confirm-gate[open]'));
  `);
  assert.equal(stillOpen, true, 'synthetic untrusted click must be rejected by <imp-confirm-gate>');
  await trustedClick(cdp, `return document.querySelector('imp-confirm-gate[open] button[data-part="confirm"]');`);
  await waitFor(cdp, `!document.querySelector('imp-confirm-gate[open]')`);
}

const KEY_META: Readonly<Record<string, { readonly code: string; readonly keyCode: number; readonly text?: string }>> =
  Object.freeze({
    j: { code: 'KeyJ', keyCode: 74, text: 'j' },
    k: { code: 'KeyK', keyCode: 75, text: 'k' },
    r: { code: 'KeyR', keyCode: 82, text: 'r' },
    '/': { code: 'Slash', keyCode: 191, text: '/' },
    Enter: { code: 'Enter', keyCode: 13 },
    Escape: { code: 'Escape', keyCode: 27 },
  });

async function pressKey(cdp: Cdp, key: string, modifiers = 0): Promise<void> {
  const m = KEY_META[key] ?? { code: key, keyCode: 0 };
  const sendText = m.text && modifiers === 0 ? { text: m.text } : {};
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'keyDown',
    key,
    code: m.code,
    windowsVirtualKeyCode: m.keyCode,
    nativeVirtualKeyCode: m.keyCode,
    modifiers,
    ...sendText,
  });
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'keyUp',
    key,
    code: m.code,
    windowsVirtualKeyCode: m.keyCode,
    nativeVirtualKeyCode: m.keyCode,
    modifiers,
  });
  await evalJs(cdp, `await new Promise((r) => requestAnimationFrame(r));`);
}

async function saveShot(cdp: Cdp, name: string): Promise<void> {
  if (!SHOT_DIR) return;
  mkdirSync(SHOT_DIR, { recursive: true });
  const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(String(shot['data']), 'base64'));
}

describe('packages/flywheel/ui — M2.2–M2.3 4-band Desktop Control Plane & Docked Detail Drawer CDP', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let sim = createSim('needs_you');
  let dashDelayMs = 0;
  let healthDelayMs = 0;
  let dashEtag: string | null = null;
  let healthEtag: string | null = null;
  let healthTransform: ((payload: Record<string, unknown>, u: URL) => void) | null = null;
  let forceDisableFlywheel = false;
  let dashRevOverride: number | null = null;
  let fwGets: Array<{ url: string; inm: string | null; status: number }> = [];
  let holdDashGet = false;
  let heldDashGets: Array<() => void> = [];
  const releaseDashGets = () => {
    const q = heldDashGets;
    heldDashGets = [];
    for (const fn of q) fn();
  };
  let holdTriagePost = false;
  let releaseTriagePost: (() => void) | null = null;
  let holdControlPost = false;
  let releaseControlPost: (() => void) | null = null;
  let failControlStatus = 0;
  let holdHealthRunPost = false;
  let releaseHealthRunPost: (() => void) | null = null;
  let healthRunStatus = 200;
  let healthRunBody: Record<string, unknown> | null = null;
  let dashTransform: ((payload: Record<string, unknown>, q: URLSearchParams) => void) | null = null;
  let triageItemsOverride: Array<Record<string, unknown>> | null = null;
  let taskApiOverride: ((method: string, path: string, body: Record<string, unknown> | null) => { status: number; body: unknown } | null) | null = null;
  const resetNet = () => {
    dashDelayMs = 0;
    healthDelayMs = 0;
    dashEtag = null;
    healthEtag = null;
    dashRevOverride = null;
    fwGets = [];
    holdDashGet = false;
    releaseDashGets();
    holdTriagePost = false;
    releaseTriagePost?.();
    releaseTriagePost = null;
    holdControlPost = false;
    releaseControlPost?.();
    releaseControlPost = null;
    failControlStatus = 0;
    holdHealthRunPost = false;
    releaseHealthRunPost?.();
    releaseHealthRunPost = null;
    healthRunStatus = 200;
    healthRunBody = null;
    dashTransform = null;
    triageItemsOverride = null;
    taskApiOverride = null;
  };
  let baseUrl = '';
  let srv: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let profileDir = '';
  let cdp: Cdp | null = null;

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required for flywheel_cdp.test.ts');
    srv = createServer(async (req: IncomingMessage, res: ServerResponse) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const sendJson = (obj: unknown, code = 200, etag?: string | null) => {
        res.writeHead(code, {
          'content-type': 'application/json; charset=utf-8',
          'cache-control': etag ? 'private, no-cache' : 'no-store',
          ...(etag ? { etag } : {}),
        });
        res.end(JSON.stringify(obj));
      };
      if (u.pathname === '/' || u.pathname === '/index.html' || u.pathname === '/no-tasks' || u.pathname === '/with-diff' || u.pathname === '/s5b' || u.pathname === '/no-flywheel') {
        res.writeHead(200, { 'content-type': MIME['.html']! });
        res.end(HARNESS_HTML);
        return;
      }
      if (u.pathname === '/offline-harness') {
        res.writeHead(200, { 'content-type': MIME['.html']! });
        res.end(OFFLINE_HARNESS_HTML);
        return;
      }
      if (u.pathname === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      if (u.pathname === '/api/mvp/plugins') {
        const refPath = (() => { try { return new URL(String(req.headers.referer ?? '')).pathname; } catch { return ''; } })();
        const includeTasks = refPath !== '/no-tasks';
        const includeFlywheel = refPath !== '/no-flywheel' && !forceDisableFlywheel;
        sendJson({
          enabled: [
            ...(includeTasks ? [{
              name: 'tasks',
              sha16: '0123456789abcdef',
              trust: 'first-party',
              ring: 'ring1a',
              entryUrl: '/plugin-assets/tasks/0123456789abcdef/ui/dist/index.js',
              styleUrls: ['/plugin-assets/tasks/0123456789abcdef/ui/tasks.css'],
              omnibox: { enabled: true },
              pages: [{
                id: 'tasks',
                title: 'Tasks',
                icon: 'check-square',
                nav: 'primary',
                navOrder: 30,
                defaultPriority: 20,
                mode: 'module',
                layout: 'split',
                widget: 'tasks.board',
                detailWidget: 'tasks.detail',
                detailTitle: 'Task',
                detailParam: 'task',
                params: ['task', 'tab', 'scope', 'focus', 'status', 'filter', 'q', 'window', 'stage', 'section', 'lens', 'horizon', 'store_id'],
                paramDefaults: { status: 'all' },
                filterParams: ['tab', 'scope', 'status', 'filter', 'q', 'window', 'stage', 'section', 'lens', 'horizon'],
                keepInactiveFilters: true,
                unwindParams: ['task', 'focus'],
              }],
            }] : []),
            ...(includeFlywheel ? [{
            name: 'flywheel',
            sha16: '0123456789abcdef',
            trust: 'first-party',
            ring: 'ring1a',
            entryUrl: '/plugin-assets/flywheel/0123456789abcdef/ui/dist/index.js',
            styleUrls: ['/plugin-assets/flywheel/0123456789abcdef/ui/flywheel.css'],
            omnibox: { enabled: true },
            pages: [{
              id: 'flywheel',
              title: 'Flywheel',
              description: 'Open Flywheel project health suites, intake sources, and executors.',
              icon: 'pinwheel',
              ariaLabel: 'Flywheel',
              nav: 'none',
              navOrder: 35,
              defaultPriority: 30,
              mode: 'module',
              layout: 'pane',
              widget: 'flywheel.dashboard',
              params: ['tab', 'window', 'scope', 'executor', 'source', 'section', 'focus', 'drawer'],
              filterParams: ['window', 'executor', 'source'],
              keepInactiveFilters: true,
              unwindParams: ['focus', 'section', 'scope', 'executor', 'source'],
              slash: 'flywheel',
              slashArgParam: 'scope',
              omnibox: true,
              focus: true,
              search: { enabled: true, label: 'Flywheel', placeholder: 'Search Flywheel\u2026', icon: 'pinwheel' },
            }],
            shortcuts: FLYWHEEL_SHORTCUTS,
          }] : []),
          ],
          disabled: includeFlywheel ? [] : ['flywheel'],
        });
        return;
      }
      if (u.pathname === '/api/settings') {
        sendJson({ sections: [], effective: {}, disabled_plugins: [], pendingRestartKeys: [] });
        return;
      }
      if (u.pathname === '/api/auth/session') {
        sendJson({ authenticated: true, mode: 'single_user', principal: 'owner' });
        return;
      }
      if (u.pathname === '/api/flywheel/dashboard') {
        const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
        const fullUrl = `${u.pathname}${u.search}`;
        if (holdDashGet) await new Promise<void>((r) => { heldDashGets.push(r); });
        if (dashDelayMs > 0) await new Promise((r) => setTimeout(r, dashDelayMs));
        if (dashEtag && inm === dashEtag) {
          fwGets.push({ url: fullUrl, inm, status: 304 });
          sim.gets.push({ url: u.pathname, ifNoneMatch: inm, status: 304 });
          res.writeHead(304, { etag: dashEtag, 'cache-control': 'private, no-cache' });
          res.end();
          return;
        }
        const payload = buildDashboard(
          sim,
          u.searchParams.get('window') ?? '24h',
          u.searchParams.get('executor') ?? 'all',
          u.searchParams.get('source') ?? 'all',
        );
        if (dashRevOverride !== null) {
          (payload.verdict as Record<string, unknown>)['live_promoted_rev'] = dashRevOverride;
          (payload.summary as Record<string, unknown>)['live_promoted_rev'] = dashRevOverride;
          (payload.summary as Record<string, unknown>)['landed_in_window'] = 19;
        }
        dashTransform?.(payload as Record<string, unknown>, u.searchParams);
        const raw = JSON.stringify(payload);
        const etag =
          dashEtag ??
          (sim.autoEtag
            ? `"d-${sim.scenario}-${sim.posts.length}-${sim.breakerOpen ? 1 : 0}-${sim.promoteBroken ? 1 : 0}-${sim.bindings.map((b) => `${b.status}:${b.rev}`).join(',')}-${raw.length}"`
            : null);
        if (etag && inm === etag) {
          fwGets.push({ url: fullUrl, inm, status: 304 });
          sim.gets.push({ url: u.pathname, ifNoneMatch: inm, status: 304 });
          res.writeHead(304, { etag, 'cache-control': 'no-store' });
          res.end();
          return;
        }
        fwGets.push({ url: fullUrl, inm, status: 200 });
        sim.gets.push({ url: u.pathname, ifNoneMatch: inm, status: 200 });
        sendJson(payload, 200, etag);
        return;
      }
      if (u.pathname === '/api/flywheel/health' && req.method === 'GET') {
        const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
        const fullUrl = `${u.pathname}${u.search}`;
        if (healthDelayMs > 0) await new Promise((r) => setTimeout(r, healthDelayMs));
        if (healthEtag && inm === healthEtag) {
          fwGets.push({ url: fullUrl, inm, status: 304 });
          sim.gets.push({ url: u.pathname, ifNoneMatch: inm, status: 304 });
          res.writeHead(304, { etag: healthEtag, 'cache-control': 'private, no-cache' });
          res.end();
          return;
        }
        const payload = buildHealth(sim) as Record<string, unknown>;
        healthTransform?.(payload, u);
        const raw = JSON.stringify(payload);
        const etag =
          healthEtag ??
          (sim.autoEtag
            ? `"h-${sim.scenario}-${sim.posts.length}-${sim.bindings.map((b) => `${b.status}:${b.rev}`).join(',')}-${raw.length}"`
            : null);
        if (etag && inm === etag) {
          fwGets.push({ url: fullUrl, inm, status: 304 });
          sim.gets.push({ url: u.pathname, ifNoneMatch: inm, status: 304 });
          res.writeHead(304, { etag, 'cache-control': 'no-store' });
          res.end();
          return;
        }
        fwGets.push({ url: fullUrl, inm, status: 200 });
        sim.gets.push({ url: u.pathname, ifNoneMatch: inm, status: 200 });
        sendJson(payload, 200, etag);
        return;
      }
      if (u.pathname === '/api/flywheel/health/run' && req.method === 'POST') {
        const body = await readBody(req);
        sim.posts.push({ url: u.pathname, body });
        if (holdHealthRunPost) {
          holdHealthRunPost = false;
          await new Promise<void>((res) => { releaseHealthRunPost = res; });
          releaseHealthRunPost = null;
        }
        const code = healthRunStatus;
        const respBody = healthRunBody ?? (code >= 400 ? { ok: false, error: `simulated ${code}` } : { ok: true });
        healthRunStatus = 200;
        healthRunBody = null;
        sendJson(respBody, code);
        return;
      }
      if (u.pathname === '/api/flywheel/control' && req.method === 'POST') {
        const body = await readBody(req);
        sim.posts.push({ url: u.pathname, body });
        if (holdControlPost) {
          holdControlPost = false;
          await new Promise<void>((res) => { releaseControlPost = res; });
          releaseControlPost = null;
        }
        if (failControlStatus > 0) {
          const code = failControlStatus;
          failControlStatus = 0;
          sendJson({ ok: false, error: `simulated ${code}` }, code);
          return;
        }
        const act = String(body['action'] ?? '');
        let undo: Record<string, unknown> | null = null;
        if (act === 'unpark_task') {
          const tid = String(body['task_id'] ?? '');
          const hit = sim.parked.find((p) => p.task_id === tid);
          sim.parked = sim.parked.filter((p) => p.task_id !== tid);
          undo = {
            action: 'repark_task',
            label: 'Undo',
            endpoint: '/api/flywheel/control',
            payload: { action: 'repark_task', task_id: tid, reason: hit?.reason ?? 'parked' },
          };
        } else if (act === 'repark_task') {
          const tid = String(body['task_id'] ?? '');
          sim.parked.unshift({ task_id: tid, title: `Reparked ${tid}`, version: 8, consecutive_failures: 3, reason: String(body['reason'] ?? 'reparked') });
        } else if (act === 'unpark_all') {
          const ids = new Set(Array.isArray(body['task_ids']) ? (body['task_ids'] as string[]) : []);
          sim.parked = sim.parked.filter((p) => !ids.has(p.task_id));
        } else if (act === 'pause_dispatch') {
          sim.dispatchPaused = true;
          undo = { action: 'resume_dispatch', label: 'Undo', endpoint: '/api/flywheel/control', payload: { action: 'resume_dispatch' } };
        } else if (act === 'resume_dispatch') {
          sim.dispatchPaused = false;
        } else if (act === 'reset_breaker') {
          sim.breakerOpen = false;
        } else if (act === 'pause_train') {
          if (body['lane'] === 'submit') sim.submitPaused = true;
          if (body['lane'] === 'promote') sim.promotePaused = true;
        } else if (act === 'resume_train') {
          if (body['lane'] === 'submit') sim.submitPaused = false;
          if (body['lane'] === 'promote') sim.promotePaused = false;
        } else if (act === 'kick_train') {
          if (
            body['override_culprit_rev'] !== undefined &&
            (typeof body['reason'] !== 'string' || body['reason'].trim().length === 0)
          ) {
            sendJson({ ok: false, error: "kick_train with override_culprit_rev requires a non-empty 'reason'" }, 400);
            return;
          }
          if (body['lane'] === 'promote') sim.promoteBroken = false;
        } else if (act === 'archive_retired_suite') {
          sim.retiredArchived = true;
        } else if (act === 'sync_dag_edges') {
          const reqIds = Array.isArray(body['task_ids']) ? (body['task_ids'] as string[]) : [];
          if (reqIds.length !== 1 || reqIds[0] !== 'task-6714') {
            sendJson({ ok: false, error: `unexpected non-subject task_ids: ${reqIds.join(',')}` }, 404);
            return;
          }
          if (body['dry_run'] === true) {
            sendJson({
              ok: true,
              detail: {
                cycle_ok: true,
                proposed_edges: [{ src: 'task-6714', dst: 'task-6710', kind: 'depends_on', dst_terminal: false }],
                existing_edges: [],
                cycle_edges: [],
                unresolved_refs: [],
                auto_unblock_task_ids: [],
              },
            });
            return;
          }
          sim.dagSynced = true;
        }
        sendJson({
          ok: true,
          receipt: { op_id: String(body['client_op_id'] ?? ''), store_seq: sim.posts.length, door: 'reversible', actor: 'owner', undo },
        });
        return;
      }
      if (u.pathname === '/api/flywheel/triage' && req.method === 'GET') {
        const st = u.searchParams.get('status');
        if (triageItemsOverride) {
          sendJson({
            items: triageItemsOverride.filter((b) => st === 'all' || b['triage_status'] === st),
          });
          return;
        }
        sendJson({
          items: sim.bindings
            .filter((b) => st === 'all' || b.status === st)
            .map((b) => ({ binding_id: b.binding_id, title: b.title, triage_status: b.status, revision_fingerprint: b.rev })),
        });
        return;
      }
      if (u.pathname.startsWith('/api/flywheel/triage/') && req.method === 'POST') {
        const body = await readBody(req);
        sim.posts.push({ url: u.pathname, body });
        if (holdTriagePost) {
          holdTriagePost = false;
          await new Promise<void>((res) => { releaseTriagePost = res; });
          releaseTriagePost = null;
        }
        const expRev = typeof body['expected_revision'] === 'string' ? body['expected_revision'].trim() : '';
        if (!expRev) {
          sendJson({ ok: false, error: 'expected_revision is required so stale reviews cannot dispatch modified items' }, 400);
          return;
        }
        const id = decodeURIComponent(u.pathname.slice('/api/flywheel/triage/'.length));
        const opId = typeof body['client_op_id'] === 'string' ? body['client_op_id'] : '';
        if (opId && sim.seenTriageOps.has(opId)) {
          sendJson(sim.seenTriageOps.get(opId));
          return;
        }
        const b = sim.bindings.find((x) => x.binding_id === id);
        if (b && expRev !== b.rev) {
          sendJson({ ok: false, code: 'revision_conflict', error: 'revision conflict', current_revision: b.rev }, 409);
          return;
        }
        let undo: Record<string, unknown> | null = null;
        if (b) {
          const act = String(body['action'] ?? '');
          b.status = act === 'accept' ? 'accepted' : act === 'defer' ? 'deferred' : act === 'reject' ? 'rejected' : 'pending';
          b.rev = `rv-${sim.posts.length + 2}`;
          if (act === 'accept' || act === 'defer' || act === 'reject') {
            undo = {
              action: 'reopen',
              label: 'Undo triage',
              endpoint: `/api/flywheel/triage/${b.binding_id}`,
              payload: { action: 'reopen', expected_revision: b.rev },
            };
          }
        }
        const respBody = { ok: true, receipt: { op_id: opId, store_seq: sim.posts.length, door: 'reversible', actor: 'owner', undo } };
        if (opId) sim.seenTriageOps.set(opId, respBody);
        sendJson(respBody);
        return;
      }
      if (u.pathname === '/api/flywheel/health/findings' && req.method === 'POST') {
        const body = await readBody(req);
        sim.posts.push({ url: u.pathname, body });
        const act = String(body['action'] ?? '');
        for (const fp of (body['fingerprints'] as string[] | undefined) ?? []) {
          if (act === 'reopen') delete sim.unboundResolved[fp];
          else if (act === 'defer' || act === 'reject') {
            sim.unboundResolved[fp] = { status: act === 'defer' ? 'deferred' : 'rejected', reason: act };
          }
        }
        sendJson({ ok: true, receipt: { op_id: String(body['client_op_id'] ?? ''), store_seq: sim.posts.length, door: 'reversible', actor: 'owner', undo: null } });
        return;
      }
      if (u.pathname === '/api/tasks' && req.method === 'GET') {
        sendJson({ ok: true, tasks: [], total: 0, has_more: false });
        return;
      }
      if (u.pathname === '/api/tasks/summary' && req.method === 'GET') {
        sendJson({ ok: true, store_id: 'default', count: 0, display: '0', hidden: false, preset: 'in_progress', default_tab: 'pipeline', total: 0 });
        return;
      }
      if (u.pathname === '/api/tasks/pipeline' && req.method === 'GET') {
        sendJson({ ok: true, store_id: 'default', window: '24h', stages: [], items: [], lanes: [], needs_you: [], total: 0 });
        return;
      }
      if (u.pathname.startsWith('/api/tasks/') && taskApiOverride) {
        const body = req.method === 'POST' || req.method === 'PATCH' ? await readBody(req) : null;
        const hit = taskApiOverride(req.method ?? 'GET', u.pathname, body);
        if (hit) {
          sendJson(hit.body, hit.status);
          return;
        }
      }
      if (u.pathname.startsWith('/api/tasks/') && req.method === 'GET') {
        const tid = decodeURIComponent(u.pathname.slice('/api/tasks/'.length));
        const parkedHit = sim.parked.find((p) => p.task_id === tid);
        sendJson({
          task: {
            id: tid,
            title:
              parkedHit?.title ??
              (tid === 'task-6714'
                ? 'Wire docked detail drawer & sync DAG edges'
                : `Task ${tid}`),
            description:
              tid === 'task-6714' && !sim.dagSynced
                ? 'Follow-up after task-6700; also depends on task-6710 before landing.'
                : 'Verified task payload for docked right-drawer inspection.',
            status: parkedHit ? 'blocked' : tid === 'task-6714' ? 'blocked' : 'in_progress',
            priority: 1,
            owner: 'worker4',
            version: parkedHit?.version ?? 11,
            change_ref: tid === 'task-6714' ? 'pr/418' : null,
            parked_reason:
              parkedHit?.reason ??
              (tid === 'task-6714' && !sim.dagSynced ? 'waiting on task-6710' : null),
          },
          prerequisites: [
            { id: 'task-6700', title: 'Land M2.2 4-band layout', status: 'done' },
          ],
          unblocks: [
            { id: 'task-6735', title: 'M3.1 mobile sheet UX', status: 'todo' },
          ],
          readiness: {
            ready: sim.dagSynced && !parkedHit,
            summary: parkedHit ? parkedHit.reason : sim.dagSynced ? 'All prerequisites done' : '1 missing typed edge',
          },
          timeline: [
            { ts_ms: 1_700_000_000_000 - 3_600_000, summary: 'Claimed by worker4' },
            { ts_ms: 1_700_000_000_000 - 600_000, summary: 'Verification run recorded' },
          ],
        });
        return;
      }
      if (u.pathname.startsWith('/api/')) {
        sendJson({ items: [], nodes: [], channels: [], tasks: [] });
        return;
      }
      const file = resolveAsset(u.pathname);
      if (file && existsSync(file)) {
        res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
        res.end(readFileSync(file));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((ok) => srv!.listen(0, '127.0.0.1', () => ok()));
    const port = (srv.address() as { port: number }).port;
    baseUrl = `http://127.0.0.1:${port}`;

    profileDir = mkdtempSync(join(tmpdir(), 'imp-fw-m22-cdp-'));
    chrome = spawn(CHROME!, [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--remote-debugging-port=0',
      `--user-data-dir=${profileDir}`,
      'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });
    const browserWs = await new Promise<string>((ok, fail) => {
      let buf = '';
      const t = setTimeout(() => fail(new Error('Chrome DevTools WS timeout')), 15_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
        if (m) { clearTimeout(t); ok(m[1]!); }
      });
    });
    const debugOrigin = browserWs.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${debugOrigin}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'Chrome page target required');
    cdp = await openCdp(page.webSocketDebuggerUrl);
  });

  after(async () => {
    await cdp?.close();
    try {
      await stopChromeAndCleanProfile(chrome, profileDir);
    } finally {
      await new Promise<void>((ok) => (srv ? srv.close(() => ok()) : ok()));
    }
  });

  it('renders refocused Flywheel layout with 0px overflow, >=44px mobile touch targets, WCAG AA contrast & zero pipeline bands across 1680/1440/1024/443/430/390/375/320 in Light & Dark', async () => {
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-suite-row'))`);

    for (const [w, h, mobile] of [
      [1680, 1822, false],
      [1440, 900, false],
      [1024, 768, false],
      [443, 862, true],
      [430, 932, true],
      [390, 844, true],
      [375, 812, true],
      [320, 568, true],
    ] as const) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 2, mobile });
      for (const theme of ['light', 'dark'] as const) {
        await evalJs(cdp!, `
          window.__fwCdp.themeMod.setUserPrefs({ colorScheme: '${theme}' });
          window.dispatchEvent(new Event('resize'));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        const audit = await evalJs<{
          overflow: number;
          scrollOverflow: number;
          dupTopbar: number;
          mobileAttr: boolean;
          band0Top: number;
          band0Height: number;
          band0SingleLine: boolean;
          band1Visible: boolean;
          band1Rows: number;
          removedBands: number;
          stageCount: number;
          laneCount: number;
          autoFixRows: number;
          autoFixExpanded: boolean;
          suiteCount: number;
          passingToggleText: string;
          undersizedControls: string[];
          dangerNonBlocking: number;
          vendorTone: string;
          sourcesCollapsed: boolean;
          plotsMounted: number;
          healthTop: number;
          minContrast: number;
          navBadgeText: string;
          pageErrs: string[];
        }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const sc = v.querySelector('.fw-scroll');
          sc.scrollTop = 0;
          const b0El = v.querySelector('.fw-band0');
          const b0 = b0El.getBoundingClientRect();
          const b0Start = b0El.querySelector('.fw-band0-start').getBoundingClientRect();
          const b0End = b0El.querySelector('.fw-band0-end').getBoundingClientRect();
          const b1 = v.querySelector('[data-band="needs-you"]');
          const hCard = v.querySelector('[data-band="health"]').getBoundingClientRect();
          const cvs = document.createElement('canvas');
          cvs.width = 1;
          cvs.height = 1;
          const ctx = cvs.getContext('2d', { willReadFrequently: true });
          const parseRgb = (s) => {
            if (!s || s === 'transparent') return null;
            ctx.clearRect(0, 0, 1, 1);
            ctx.fillStyle = s;
            ctx.fillRect(0, 0, 1, 1);
            const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
            return a === 0 ? null : { r, g, b, a: a / 255 };
          };
          const lum = ({ r, g, b }) => {
            const f = (c) => { const x = c / 255; return x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4); };
            return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
          };
          const effBg = (el) => {
            let cur = el;
            while (cur) {
              const c = parseRgb(getComputedStyle(cur).backgroundColor);
              if (c && c.a >= 0.95) return c;
              cur = cur.parentElement;
            }
            return { r: 255, g: 255, b: 255, a: 1 };
          };
          const ratio = (el) => {
            const fg = parseRgb(getComputedStyle(el).color);
            const bg = effBg(el);
            const [l1, l2] = [lum(fg), lum(bg)].sort((a, b) => b - a);
            return (l1 + 0.05) / (l2 + 0.05);
          };
          const samples = [
            v.querySelector('.fw-verdict-headline'),
            v.querySelector('[data-band="sources"] .fw-fold-title'),
            ...v.querySelectorAll('.fw-suite-badge'),
          ].filter(Boolean);
          const nonBlkDanger = [...v.querySelectorAll('.fw-suite-row')].filter((r) => {
            const sid = r.dataset.suiteId;
            const tone = r.querySelector('.fw-suite-badge')?.dataset.tone;
            return sid !== 'verify-fast' && tone === 'danger';
          }).length;
          const vendorTone = v.querySelector('.fw-suite-row[data-suite-id="arch-vendor"] .fw-suite-badge')?.dataset.tone ?? '';
          const navBtn = document.querySelector('[data-chrome-id="flywheel"], [aria-label^="Flywheel"]');
          const passBtn = v.querySelector('[data-health-action="toggle-passing"]');
          const undersizedControls = [];
          for (const ctrl of v.querySelectorAll('button, a[href], input, select')) {
            const r = ctrl.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (getComputedStyle(ctrl).visibility === 'hidden') continue;
            if (r.width < 43.5 || r.height < 43.5) {
              undersizedControls.push(
                (ctrl.dataset.action || ctrl.dataset.attentionAction || ctrl.dataset.suiteAction || ctrl.className) +
                  ':' + Math.round(r.width) + 'x' + Math.round(r.height),
              );
            }
          }
          return {
            overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
            scrollOverflow: Math.max(0, sc.scrollWidth - sc.clientWidth),
            dupTopbar: v.querySelectorAll('imp-topbar').length,
            mobileAttr: v.dataset.mobile === 'true',
            band0Top: Math.round(b0.top),
            band0Height: Math.round(b0.height),
            band0SingleLine:
              Math.abs((b0Start.top + b0Start.height / 2) - (b0End.top + b0End.height / 2)) <= 6 &&
              b0Start.right <= b0End.left + 1,
            band1Visible: Boolean(b1),
            band1Rows: v.querySelectorAll('.fw-attention-row').length,
            removedBands: v.querySelectorAll('[data-band="pipeline"], [data-band="items"], [data-band="trends"], .fw-lane-bar').length,
            stageCount: v.querySelectorAll('.fw-stage-tile').length,
            laneCount: v.querySelectorAll('.fw-lane-pill').length,
            autoFixRows: v.querySelectorAll('[data-band="auto-fixing"] .fw-autofix-row').length,
            autoFixExpanded:
              v.querySelector('[data-band="auto-fixing"] .fw-autofix-head')?.getAttribute('aria-expanded') === 'true',
            suiteCount: v.querySelectorAll('.fw-suite-row').length,
            passingToggleText:
              passBtn && !passBtn.hidden && !passBtn.parentElement?.hidden ? (passBtn.textContent?.trim() ?? '') : '',
            undersizedControls,
            dangerNonBlocking: nonBlkDanger,
            vendorTone,
            sourcesCollapsed: v.querySelector('[data-band="sources"] .fw-fold-toggle')?.getAttribute('aria-expanded') === 'false',
            plotsMounted: v.querySelectorAll('imp-plot').length,
            healthTop: Math.round(hCard.top),
            minContrast: Math.min(...samples.map(ratio)),
            navBadgeText: (() => {
              const b = navBtn?.querySelector('imp-badge[data-part="count"]');
              return b && !b.hidden ? (b.textContent?.trim() ?? '') : '';
            })(),
            pageErrs: window.__fwErrs.slice(),
          };
        `);
        assert.equal(audit.overflow, 0, `0px document overflow at ${w}x${h} ${theme}`);
        assert.equal(audit.scrollOverflow, 0, `0px scroll overflow at ${w}x${h} ${theme}`);
        assert.equal(audit.dupTopbar, 0, 'zero duplicate page topbar');
        assert.equal(audit.mobileAttr, mobile, `mobile mode matches <768px breakpoint at ${w}x${h}`);
        assert.equal(audit.band1Visible, false, 'S5b: Needs You band removed');
        assert.equal(audit.band1Rows, 0, 'S5b: zero Needs You rows');
        assert.equal(audit.removedBands, 0, 'zero migrated pipeline/items/trends bands on /?view=flywheel');
        assert.equal(audit.stageCount, 0, 'zero pipeline stage tiles');
        assert.equal(audit.laneCount, 0, 'zero pipeline lane pills');
        assert.equal(audit.dangerNonBlocking, 0, 'non-blocking suites NEVER render red');
        assert.equal(audit.sourcesCollapsed, true, 'Sources & Executors disclosure starts collapsed');
        assert.equal(audit.plotsMounted, 0, 'zero <imp-plot> charts mounted on Flywheel');
        assert.ok(audit.minContrast >= 4.5, `WCAG AA contrast >= 4.5 at ${w}x${h} ${theme}, got ${audit.minContrast.toFixed(2)}`);
        if (!mobile) {
          assert.equal(audit.autoFixExpanded, false);
          assert.equal(audit.autoFixRows, 0, 'S5b: Auto-Fixing band removed');
          assert.equal(audit.suiteCount, 5, '5 active suites; retired suite isolated in disclosure');
          assert.equal(audit.vendorTone, 'ok', '99.9% baseline-capped Vendor Arch suite is green Passing (zero false warn)');
          assert.equal(audit.passingToggleText, '');
          assert.ok(audit.healthTop < h - 80, `Band 3b Project Health starts above fold at ${w}x${h} (top=${audit.healthTop})`);
          assert.equal(audit.navBadgeText, '', 'S5b: Flywheel primary-nav badge removed');
        } else {
          assert.equal(audit.band0SingleLine, true, `single-line sticky 48px mobile header at ${w}x${h}`);
          assert.ok(audit.band0Height >= 48 && audit.band0Height <= 60, `48px mobile status strip at ${w}x${h}, got ${audit.band0Height}`);
          assert.equal(audit.autoFixExpanded, false, 'mobile compacts Swarm Auto-Fixing into 1-line summary disclosure');
          assert.equal(audit.suiteCount, 3, 'mobile shows 3 failed/needs-triage/overdue suites inline');
          assert.equal(audit.passingToggleText, 'Passing suites (2)', 'mobile summarizes 2 passing suites in disclosure');
          assert.deepEqual(audit.undersizedControls, [], `every visible mobile control >= 44x44px at ${w}x${h}`);
        }
        assert.deepEqual(audit.pageErrs, []);
        if (
          (w === 1440 && h === 900) ||
          (w === 1024 && h === 768) ||
          (w === 390 && h === 844) ||
          (w === 320 && h === 568)
        ) {
          await saveShot(cdp!, `flywheel_m3_1_${w}x${h}_${theme}`);
        }
      }
    }
    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('keeps start-aligned compact density, readable titles/summaries/sources & 0px row overflow under boot.css across mobile, tablet & desktop', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length === 5`);

    // Inject realistic long suite titles, long freshness text, and a monospace theme (terminal-one-dark)
    // alongside a single-CTA buttonless Needs You snapshot check (keeping 1/2/3-button suite rows).
    const longHealth = buildHealth(sim) as { suites: Array<Record<string, unknown>> } & Record<string, unknown>;
    longHealth.suites = longHealth.suites.map((s) => {
      if (s['suite_id'] === 'arch-oss') {
        return {
          ...s,
          label: 'Runtime Efficiency (KV-Cache, Landing Time, Quota)',
          freshness: { state: 'scheduled_ok', label: '1h 31m ago · next 4h 27m', detail: 'Scheduled' },
        };
      }
      if (s['suite_id'] === 'verify-fast') {
        return {
          ...s,
          label: 'Semantic Architecture Rubric (Core)',
          freshness: { state: 'current', label: 'Current · no matching changes since @1000000512', detail: 'Current' },
        };
      }
      if (s['suite_id'] === 'arch-vendor') {
        return {
          ...s,
          label: 'Coordination Axioms, Typed DAG & Skill Hygiene',
          freshness: { state: 'current', label: 'Current · no matching changes since @1000000512', detail: 'Current' },
        };
      }
      return s;
    });
    const baseDash = buildDashboard(sim, '24h', 'all', 'all') as Record<string, unknown>;
    const singleDash = {
      ...baseDash,
      triage_counts: { pending: 0, fixing: 0, snoozed: 0, dismissed: 0 },
      health_triage_counts: { pending: 0, fixing: 0, snoozed: 0, dismissed: 0 },
      summary: {
        ...(baseDash['summary'] as Record<string, unknown>),
        needs_you_count: 1,
        triage_counts: { pending: 0, fixing: 0, snoozed: 0, dismissed: 0 },
      },
      lane_health: {
        ...(baseDash['lane_health'] as Record<string, unknown>),
        circuit_breaker: { state: 'closed', circuit_open: false, parked_items: [] },
      },
      attention_items: [{
        subject: 'task:task-6799',
        kind: 'stranded',
        severity: 'action_needed',
        priority: 2,
        title: 'Canonical tasks CRUD/DAG cutover, retire legacy shims, and ratchet LOC down',
        detail: 'Blocked by prerequisite task',
        blocks_count: 0,
        age_ms: 159_310_200,
        primary_action: 'open_task',
        task_id: 'task-6799',
      }],
    };

    const startVals = new Set(['flex-start', 'start', 'flow-start']);
    const cases: ReadonlyArray<{
      readonly name: string;
      readonly w: number;
      readonly h: number;
      readonly mobile: boolean;
      readonly coarse: boolean;
      readonly drawer?: boolean;
    }> = [
      { name: 'm443', w: 443, h: 862, mobile: true, coarse: true },
      { name: 'm375', w: 375, h: 812, mobile: true, coarse: true },
      { name: 'm320', w: 320, h: 568, mobile: true, coarse: true },
      { name: 't768', w: 768, h: 1024, mobile: false, coarse: true },
      { name: 't1024', w: 1024, h: 768, mobile: false, coarse: false },
      { name: 'd1121', w: 1121, h: 800, mobile: false, coarse: false },
      { name: 'd1440', w: 1440, h: 900, mobile: false, coarse: false },
      { name: 'd1440_drawer', w: 1440, h: 900, mobile: false, coarse: false, drawer: true },
    ];

    const summary: Record<string, unknown> = {};
    for (const c of cases) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: c.w, height: c.h, deviceScaleFactor: 1, mobile: c.coarse });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: c.coarse });
      await evalJs(cdp!, `
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        document.documentElement.setAttribute('data-theme', 'terminal-one-dark');
        const v = document.querySelector('imp-flywheel-view');
        v.closeDrawer?.({ emit: false, restoreFocus: false });
        v.setState({ data: ${JSON.stringify(baseDash)}, health: ${JSON.stringify(longHealth)}, healthIncludeRetired: true });
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const setExp = (sel, want) => {
          const b = v.querySelector(sel);
          if (b && !b.hidden && !b.parentElement?.hidden && (b.getAttribute('aria-expanded') === 'true') !== want) b.click();
        };
        setExp('[data-health-action="toggle-passing"]', true);
        setExp('[data-health-action="toggle-inactive"]', true);
        setExp('.fw-autofix-head', true);
        setExp('[data-band="sources"] .fw-fold-toggle', true);
        if (${Boolean(c.drawer)}) {
          v.querySelector('.fw-suite-row[data-suite-id="arch-oss"] .fw-suite-title')?.click();
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);

      if (c.name === 'm320') {
        await trustedClick(cdp!, `return document.querySelector('[data-health-action="run-all"]');`);
        await waitFor(cdp!, `document.querySelector('[data-health-action="run-all"]')?.dataset.armed === 'true'`);
        const armedBorder = await evalJs<string>(cdp!, `return getComputedStyle(document.querySelector('[data-health-action="run-all"]')).borderTopColor;`);
        assert.equal(armedBorder, 'rgba(0, 0, 0, 0)', 'm320 armed Run All keeps transparent hit-slop border');
      }

      const m = await evalJs<{
        docOv: number;
        scOv: number;
        rowOv: string[];
        titleDisplay: string;
        titleAlign: string;
        titleOverflow: string;
        inactDisplay: string;
        discJC: string;
        foldJC: string;
        btnDeco: string;
        freshPadStart: string;
        freshRadius: string;
        iconBtn: { w: number; h: number };
        badgeTitleOverlaps: string[];
        titleSummaryOverlaps: string[];
        titleActionOverlaps: string[];
        minSummaryW: number;
        minClippedSummaryW: number | null;
        minTitleW: number;
        healthHeadH: number;
        suiteHByBtns: Record<string, number[]>;
        maxInactiveH: number;
        maxAutofixH: number;
        maxStackH: number;
        undersized: string[];
      }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const sc = v.querySelector('.fw-scroll');
        const rowOv = [];
        for (const el of v.querySelectorAll('.fw-card, .fw-band0, .fw-suite-row, .fw-stack-row, .fw-autofix-row, .fw-inactive-row')) {
          if (el.hidden) continue;
          const ov = Math.round(el.scrollWidth - el.clientWidth);
          if (ov > 1) rowOv.push((el.dataset.suiteId || el.dataset.itemId || el.className) + ':' + ov);
        }
        const t0 = v.querySelector('.fw-suite-title');
        const t0s = getComputedStyle(t0);
        const i0 = v.querySelector('.fw-inactive-title');
        const freshNeutral = v.querySelector('.fw-suite-fresh:not([data-tone="warn"])');
        const ib = v.querySelector('.fw-band0-end [data-action="refresh"]').getBoundingClientRect();
        const badgeTitleOverlaps = [];
        const titleSummaryOverlaps = [];
        const titleActionOverlaps = [];
        const suiteHByBtns = {};
        let minSummaryW = Infinity;
        let minClippedSummaryW = Infinity;
        let minTitleW = Infinity;
        const textRect = (el) => {
          const box = el.getBoundingClientRect();
          if (!el.childNodes.length) return box;
          const rg = document.createRange();
          rg.selectNodeContents(el);
          const rr = rg.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const clipX = cs.overflowX !== 'visible';
          const clipY = cs.overflowY !== 'visible';
          return {
            left: clipX ? Math.max(rr.left, box.left) : rr.left,
            right: clipX ? Math.min(rr.right, box.right) : rr.right,
            top: clipY ? Math.max(rr.top, box.top) : rr.top,
            bottom: clipY ? Math.min(rr.bottom, box.bottom) : rr.bottom,
          };
        };
        for (const r of v.querySelectorAll('.fw-suite-row')) {
          const b = r.querySelector('.fw-suite-badge').getBoundingClientRect();
          const tEl = r.querySelector('.fw-suite-title');
          const t = tEl.getBoundingClientRect();
          const sEl = r.querySelector('.fw-suite-summary');
          const sWrap = r.querySelector('.fw-suite-summary-wrap').getBoundingClientRect();
          const hOverlap = Math.min(b.right, t.right) - Math.max(b.left, t.left);
          const vOverlap = Math.min(b.bottom, t.bottom) - Math.max(b.top, t.top);
          if (hOverlap > 1 && vOverlap > 1) badgeTitleOverlaps.push(r.dataset.suiteId + ':' + Math.round(hOverlap));
          const tt = textRect(tEl);
          const st = textRect(sEl);
          if (Math.min(tt.right, st.right) - Math.max(tt.left, st.left) > 1 && Math.min(tt.bottom, st.bottom) - Math.max(tt.top, st.top) > 1) {
            titleSummaryOverlaps.push(r.dataset.suiteId);
          }
          const visBtns = [...r.querySelectorAll('.fw-row-actions > .fw-btn')].filter((x) => !x.hidden);
          for (const ab of visBtns) {
            const ar = ab.getBoundingClientRect();
            if (Math.min(t.right, ar.right) - Math.max(t.left, ar.left) > 1 && Math.min(t.bottom, ar.bottom) - Math.max(t.top, ar.top) > 1) {
              titleActionOverlaps.push(r.dataset.suiteId + ':' + (ab.dataset.suiteAction || 'btn'));
            }
          }
          minSummaryW = Math.min(minSummaryW, Math.round(sWrap.width));
          if (sEl.scrollWidth > sEl.clientWidth + 1) {
            minClippedSummaryW = Math.min(minClippedSummaryW, Math.round(sEl.getBoundingClientRect().width));
          }
          minTitleW = Math.min(minTitleW, Math.round(t.width));
          (suiteHByBtns[visBtns.length] ||= []).push(Math.round(r.getBoundingClientRect().height));
        }
        const afHs = [...v.querySelectorAll('.fw-autofix-row')].map((r) => Math.round(r.getBoundingClientRect().height));
        const stackHs = [...v.querySelectorAll('.fw-stack-row')].map((r) => Math.round(r.getBoundingClientRect().height));
        const undersized = [];
        for (const ctrl of v.querySelectorAll('button, a[href], input, select')) {
          const r = ctrl.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          if (getComputedStyle(ctrl).visibility === 'hidden') continue;
          if (r.width < 43.5 || r.height < 43.5) {
            undersized.push((ctrl.dataset.action || ctrl.dataset.healthAction || ctrl.className || ctrl.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
        return {
          docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          scOv: Math.max(0, sc.scrollWidth - sc.clientWidth),
          rowOv,
          titleDisplay: t0s.display,
          titleAlign: t0s.textAlign,
          titleOverflow: t0s.textOverflow,
          inactDisplay: i0 ? getComputedStyle(i0).display : '',
          discJC: getComputedStyle(v.querySelector('.fw-disclosure-btn')).justifyContent,
          foldJC: getComputedStyle(v.querySelector('.fw-fold-toggle')).justifyContent,
          btnDeco: (() => {
            const probe = document.createElement('a');
            probe.className = 'fw-btn';
            probe.href = '/?view=diff';
            v.append(probe);
            const deco = getComputedStyle(probe).textDecorationLine;
            probe.remove();
            return deco;
          })(),
          freshPadStart: freshNeutral ? getComputedStyle(freshNeutral).paddingInlineStart : '',
          freshRadius: freshNeutral ? getComputedStyle(freshNeutral).borderStartStartRadius : '',
          iconBtn: { w: Math.round(ib.width), h: Math.round(ib.height) },
          badgeTitleOverlaps,
          titleSummaryOverlaps,
          titleActionOverlaps,
          minSummaryW,
          minClippedSummaryW: Number.isFinite(minClippedSummaryW) ? minClippedSummaryW : null,
          minTitleW,
          healthHeadH: Math.round(v.querySelector('.fw-health-head').getBoundingClientRect().height),
          suiteHByBtns,
          maxInactiveH: Math.max(0, ...[...v.querySelectorAll('.fw-inactive-row')].map((r) => Math.round(r.getBoundingClientRect().height))),
          maxAutofixH: Math.max(0, ...afHs),
          maxStackH: Math.max(0, ...stackHs),
          undersized,
        };
      `);

      assert.equal(m.docOv, 0, `${c.name}: 0px doc overflow`);
      assert.equal(m.scOv, 0, `${c.name}: 0px scroll overflow`);
      assert.deepEqual(m.rowOv, [], `${c.name}: 0px card/row overflow`);
      assert.equal(m.titleDisplay, 'block', `${c.name}: .fw-suite-title uses block display for ellipsis`);
      assert.equal(m.titleAlign, 'start', `${c.name}: .fw-suite-title start-aligned`);
      assert.equal(m.titleOverflow, 'ellipsis', `${c.name}: .fw-suite-title uses ellipsis`);
      assert.equal(m.inactDisplay, 'block', `${c.name}: .fw-inactive-title uses block display`);
      assert.ok(startVals.has(m.discJC), `${c.name}: .fw-disclosure-btn start-aligned, got ${m.discJC}`);
      assert.ok(startVals.has(m.foldJC), `${c.name}: .fw-fold-toggle start-aligned, got ${m.foldJC}`);
      assert.equal(m.btnDeco, 'none', `${c.name}: .fw-btn has no underline`);
      assert.equal(m.freshPadStart, '0px', `${c.name}: neutral .fw-suite-fresh has no stray pill indent`);
      assert.equal(m.freshRadius, '0px', `${c.name}: neutral .fw-suite-fresh has no corner-clipping pill radius`);
      assert.ok(m.maxInactiveH <= 56, `${c.name}: inactive suite row stays compact, got ${m.maxInactiveH}`);
      assert.deepEqual(m.badgeTitleOverlaps, [], `${c.name}: zero badge/title overlap`);
      assert.deepEqual(m.titleSummaryOverlaps, [], `${c.name}: zero title/summary text overlap`);
      assert.deepEqual(m.titleActionOverlaps, [], `${c.name}: zero title hit-box/action overlap`);
      assert.ok(m.maxStackH > 0 && m.maxStackH <= (c.coarse || c.mobile ? 56 : 40), `${c.name}: .fw-stack-row density, got ${m.maxStackH}px`);
      if (c.coarse) {
        assert.deepEqual(m.undersized, [], `${c.name}: every coarse-pointer control >= 44x44px`);
      } else {
        assert.equal(m.iconBtn.w, m.iconBtn.h, `${c.name}: refresh icon button is square (${m.iconBtn.w}x${m.iconBtn.h})`);
        assert.ok(m.iconBtn.h <= 30, `${c.name}: refresh icon button stays compact (${m.iconBtn.h}px)`);
      }
      if (!c.mobile) {
        assert.ok(m.minSummaryW >= 120, `${c.name}: suite summary track stays readable (>= 120px), got ${m.minSummaryW}`);
        if (m.minClippedSummaryW !== null) {
          assert.ok(m.minClippedSummaryW >= 120, `${c.name}: clipped suite summary >= 120px, got ${m.minClippedSummaryW}`);
        }
      }
      if (c.mobile) {
        const allMobileSuiteH = Object.values(m.suiteHByBtns).flat();
        assert.deepEqual(Object.keys(m.suiteHByBtns), ['1'], `${c.name}: mobile suite rows expose 1 trailing Run action (whole-row tap opens sheet): ${JSON.stringify(m.suiteHByBtns)}`);
        assert.ok(Math.max(...allMobileSuiteH) <= 52, `${c.name}: mobile 2-line suite row <= 52px: ${JSON.stringify(allMobileSuiteH)}`);
      }
      if (c.name === 'm443') {
        assert.ok(m.healthHeadH <= 90, `m443 health head compact (5 chips, <=6 suites): got ${m.healthHeadH}`);
        assert.ok(m.maxAutofixH <= 56, `m443 autofix row compact: got ${m.maxAutofixH}`);
        void singleDash;
      }
      if (c.name === 'd1440') {
        const allSuiteH = Object.values(m.suiteHByBtns).flat();
        assert.deepEqual(Object.keys(m.suiteHByBtns).sort(), ['1', '2', '3'], `d1440 keeps inline Triage/View Task/Run actions: ${JSON.stringify(m.suiteHByBtns)}`);
        assert.ok(Math.max(...allSuiteH) <= 36, `d1440 suite row <= 36px: ${JSON.stringify(allSuiteH)}`);
        assert.ok(m.minTitleW >= 190, `d1440 suite title column >= 190px, got ${m.minTitleW}`);
      }
      if (c.name === 'd1440_drawer') {
        const allSuiteH = Object.values(m.suiteHByBtns).flat();
        assert.ok(Math.max(...allSuiteH) <= 40, `d1440_drawer suite row <= 40px: ${JSON.stringify(allSuiteH)}`);
      }
      summary[c.name] = {
        healthHeadH: m.healthHeadH,
        suiteHByBtns: m.suiteHByBtns,
        maxAutofixH: m.maxAutofixH,
        maxStackH: m.maxStackH,
        minSummaryW: m.minSummaryW,
        minTitleW: m.minTitleW,
      };
    }

    await evalJs(cdp!, `document.documentElement.removeAttribute('data-theme');`);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    console.log('DENSITY_CDP_RECEIPTS', JSON.stringify(summary));
    assert.deepEqual(cdp!.consoleErrors, []);
    resetNet();
  });

  it('task-404: renders stock vs multi-source [[stack]] provenance, source filter, executor choice, auto-fix links & legacy pipeline redirects across viewports/LTR/RTL/themes', async () => {
    resetNet();
    cdp!.consoleErrors.length = 0;

    try {
      // 1. Stock single-source user: 1 feedback (trusted_owners) source + 1 impromptu executor,
      //    0 pending manual triage, active auto-fixing feedback, calm verdict + cleared nav badge.
      sim = createSim('clear');
      dashTransform = (p) => {
        p['configured_sources'] = [
          { id: 'feedback', label: 'Feedback', kind: 'store_channel', triage: 'trusted_owners', executor: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
        ];
        p['configured_executors'] = [
          { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
        ];
        p['sources'] = [
          { id: 'feedback', label: 'Feedback', kind: 'store_channel', triage: 'trusted_owners', executor: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [], active_count: 1, landed_count: 4 },
        ];
        p['executors'] = [
          { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', enabled: true, available: true, stale: false, stack_layer: 'base', shadowed_layers: [], active_count: 1, landed_count: 4 },
        ];
        p['auto_fixing'] = [
          { subject: 'binding:fb-1', kind: 'triage_fix', title: 'Tighten mobile toolbar spacing', binding_id: 'fb-1', source_id: 'feedback', task_id: 'task-701', task_stage: 'in_review', change_ref: 'pr/701', age_ms: 300_000 },
        ];
        p['auto_fixing_total'] = 1;
        p['verdict'] = {
          state: 'swarm_working',
          severity: 'none',
          needs_you_count: 0,
          blocking_count: 0,
          action_needed_count: 0,
          auto_fixing_count: 1,
          active_suites_count: 5,
          clean_suites_count: 5,
          live_promoted_rev: 512,
          last_promoted_binary_rev: 510,
          headline: 'Swarm working',
        };
      };
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/with-diff?view=flywheel` });
      await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length === 5`);
      const stockAudit = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const navBtn = document.querySelector('[data-chrome-id="flywheel"], [aria-label^="Flywheel"]');
        const badge = navBtn?.querySelector('imp-badge[data-part="count"]');
        const toggle = v.querySelector('[data-action="toggle-sources"]');
        const startedCollapsed = toggle.getAttribute('aria-expanded') === 'false';
        toggle.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const srcRows = [...v.querySelectorAll('[data-stack-group="sources"] .fw-stack-row')].map((r) => ({
          id: r.dataset.sourceId,
          kind: r.dataset.sourceKind,
          policy: r.querySelector('[data-part="policy"]')?.textContent?.trim() ?? '',
          layer: r.querySelector('[data-part="provenance"]')?.textContent?.trim() ?? '',
          meta: r.querySelector('.fw-stack-meta')?.textContent?.trim() ?? '',
          counts: r.querySelector('.fw-stack-counts')?.textContent?.trim() ?? '',
        }));
        const execRows = [...v.querySelectorAll('[data-stack-group="executors"] .fw-stack-row')].map((r) => r.dataset.executorId);
        // Single enabled executor omits the executor selector in the triage drawer.
        v.openDrawer({ kind: 'triage', id: 'bind-solo' }, null, { emit: false });
        const hasExecSelect = Boolean(v.querySelector('imp-drawer[open] [data-triage-input="executor"]'));
        v.closeDrawer({ emit: false, restoreFocus: false });
        return {
          headline: v.querySelector('.fw-verdict-headline')?.textContent?.trim() ?? '',
          band1Hidden: !v.querySelector('[data-band="needs-you"]'),
          navBadge: badge && !badge.hidden ? (badge.textContent?.trim() ?? '') : '',
          removed: v.querySelectorAll('[data-band="pipeline"], [data-band="items"], [data-band="trends"], .fw-stage-tile, .fw-lane-pill, .fw-lane-bar, imp-plot').length,
          startedCollapsed,
          summary: v.querySelector('[data-band="sources"] .fw-fold-meta')?.textContent?.trim() ?? '',
          srcRows,
          execRows,
          hasExecSelect,
          afMeta: v.querySelector('.fw-autofix-meta')?.textContent?.trim() ?? '',
          afDiffLabel: v.querySelector('[data-autofix-action="open-diff"]')?.textContent?.trim() ?? '',
        };
      `);
      assert.equal(stockAudit['headline'], 'Healthy · 5/5 suites passing');
      assert.equal(stockAudit['band1Hidden'], true);
      assert.equal(stockAudit['navBadge'], '');
      assert.equal(stockAudit['removed'], 0);
      assert.equal(stockAudit['startedCollapsed'], true);
      assert.equal(stockAudit['summary'], '1 source · 1 executor');
      assert.deepEqual(stockAudit['srcRows'], [{
        id: 'feedback',
        kind: 'store_channel',
        policy: 'trusted owners',
        layer: 'base',
        meta: 'channel → Impromptu',
        counts: '0 pending · 1 active',
      }]);
      assert.deepEqual(stockAudit['execRows'], ['impromptu']);
      assert.equal(stockAudit['hasExecSelect'], false, 'stock single-executor drawer hides executor picker');
      assert.equal(stockAudit['afMeta'], '', 'S5b: Auto-Fixing band deleted');
      assert.equal(stockAudit['afDiffLabel'], '');
      await saveShot(cdp!, 'flywheel_t404_stock_1440x900');

      // 2. Multi-source [[stack]] user: feedback (auto, base) + github_issues (manual, user overriding org)
      //    + github_prs (manual, user) + self (manual, user) + disabled legacy_feed, and 2 enabled + 1 disabled executors.
      resetNet();
      sim = createSim('needs_you');
      sim.parked = [];
      sim.bindings = [
        { binding_id: 'bind-g10', title: 'clients/web/src/api_*.rs exceeded G10 ceiling (+42 LOC)', status: 'pending', rev: 'rv-1', suite_id: 'arch-oss' },
        { binding_id: 'bind-gh-1', title: 'Document offline outbox retry semantics', status: 'pending', rev: 'rv-gh', suite_id: '' },
        { binding_id: 'bind-snoozed', title: 'Audit vendor LOC trend', status: 'deferred', rev: 'rv-2', suite_id: 'arch-vendor' },
      ];
      dashTransform = (p, q) => {
        const srcFilter = (q.get('source') ?? 'all').toLowerCase();
        const execFilter = (q.get('executor') ?? 'all').toLowerCase();
        p['configured_sources'] = [
          { id: 'feedback', label: 'Feedback', kind: 'store_channel', triage: 'auto', executor: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
          { id: 'gh_issues', label: 'Upstream Issues', kind: 'github_issues', triage: 'manual', executor: 'runner', enabled: true, stack_layer: 'user', shadowed_layers: ['org'] },
          { id: 'gh_prs', label: 'Upstream PRs', kind: 'github_prs', triage: 'manual', executor: 'impromptu', enabled: true, stack_layer: 'user', shadowed_layers: [] },
          { id: 'self', label: 'Self Health', kind: 'self', triage: 'manual', executor: 'impromptu', enabled: true, stack_layer: 'user', shadowed_layers: [] },
          { id: 'legacy_feed', label: 'Legacy Feed', kind: 'command', triage: 'manual', executor: 'impromptu', enabled: false, stack_layer: 'user', shadowed_layers: ['base'] },
        ];
        p['configured_executors'] = [
          { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
          { id: 'runner', label: 'Local Runner', kind: 'command', enabled: true, stack_layer: 'user', shadowed_layers: [] },
          { id: 'retired', label: 'Retired Bot', kind: 'external', enabled: false, stack_layer: 'user', shadowed_layers: ['org'] },
        ];
        p['sources'] = [
          { id: 'feedback', label: 'Feedback', active_count: 1, landed_count: 5 },
          { id: 'gh_issues', label: 'Upstream Issues', active_count: 0, landed_count: 2 },
          { id: 'gh_prs', label: 'Upstream PRs', active_count: 0, landed_count: 1 },
          { id: 'health:arch-oss', label: 'health:arch-oss', active_count: 2, landed_count: 3 },
        ];
        p['executors'] = [
          { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', enabled: true, available: true, stale: false, active_count: 3, landed_count: 9 },
          { id: 'runner', label: 'Local Runner', kind: 'command', enabled: true, available: true, stale: false, active_count: 0, landed_count: 2 },
        ];
        const allAtt = (p['attention_items'] as Array<Record<string, unknown>>).map((it) => {
          if (it['binding_id'] === 'bind-gh-1') {
            return { ...it, suite_id: null, source_id: 'gh_issues', executor_id: 'runner', detail: 'Awaiting triage from gh_issues' };
          }
          if (it['binding_id'] === 'bind-g10') {
            return { ...it, source_id: 'health:arch-oss', executor_id: 'impromptu', detail: 'Awaiting triage from health:arch-oss' };
          }
          return it;
        });
        const filtered = allAtt.filter((it) => {
          const sid = String(it['source_id'] ?? '');
          const eid = String(it['executor_id'] ?? 'impromptu');
          const okSrc = srcFilter === 'all' || (srcFilter === 'self' ? sid === 'self' || sid.startsWith('health:') : sid === srcFilter);
          const okExec = execFilter === 'all' || eid === execFilter;
          return okSrc && okExec;
        });
        p['attention_items'] = filtered;
        p['attention_items_total'] = filtered.length;
        p['triage_counts'] = { pending: filtered.length, fixing: 2, snoozed: 1, dismissed: 0 };
        (p['summary'] as Record<string, unknown>)['pending_triage_count'] = filtered.length;
        p['verdict'] = {
          state: filtered.length > 0 ? 'needs_you' : 'swarm_working',
          severity: filtered.length > 0 ? 'action_needed' : 'none',
          needs_you_count: filtered.length,
          blocking_count: 0,
          action_needed_count: filtered.length,
          auto_fixing_count: 2,
          active_suites_count: 5,
          clean_suites_count: 2,
          live_promoted_rev: 512,
          last_promoted_binary_rev: 510,
          headline: filtered.length > 0 ? `${filtered.length} ${filtered.length === 1 ? 'item needs' : 'items need'} you` : 'Swarm working',
        };
      };
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&section=sources` });
      await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view [data-stack-group="sources"] .fw-stack-row').length === 5 && document.querySelectorAll('imp-flywheel-view .fw-suite-row').length === 5`);

      const multiAudit = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const before = [...v.querySelectorAll('.fw-stack-row')];
        window.__fwShifts.length = 0;
        v.setState({ data: { ...v._data, snapshot_gen: 777 } });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const after = [...v.querySelectorAll('.fw-stack-row')];
        const cls = (window.__fwShifts || []).filter((e) => !e.hadRecentInput && e.sources.some((s) => s.inFw)).reduce((s, e) => s + e.value, 0);
        const ghProv = v.querySelector('[data-source-id="gh_issues"] [data-part="provenance"]');
        const legRow = v.querySelector('[data-source-id="legacy_feed"]');
        return {
          summary: v.querySelector('[data-band="sources"] .fw-fold-meta')?.textContent?.trim() ?? '',
          sameNodes: before.length === after.length && before.every((n, i) => n === after[i]),
          cls,
          ghLayer: ghProv?.textContent?.trim() ?? '',
          ghShadowed: ghProv?.dataset.shadowedLayers ?? '',
          ghTitle: ghProv?.title ?? '',
          selfCounts: v.querySelector('[data-source-id="self"] .fw-stack-counts')?.textContent?.trim() ?? '',
          ghCounts: v.querySelector('[data-source-id="gh_issues"] .fw-stack-counts')?.textContent?.trim() ?? '',
          legEnabled: legRow?.dataset.enabled ?? '',
          legStatus: legRow?.querySelector('[data-part="status"]')?.textContent?.trim() ?? '',
          attDetails: [...v.querySelectorAll('.fw-attention-row .fw-attention-detail')].map((e) => e.textContent?.trim() ?? ''),
          execCount: v.querySelectorAll('[data-stack-group="executors"] .fw-stack-row').length,
        };
      `);
      assert.equal(multiAudit['summary'], '4 sources · 2 executors · 2 disabled');
      assert.equal(multiAudit['sameNodes'], true, 'preserveDom keeps .fw-stack-row identity across SSE updates');
      assert.ok(Number(multiAudit['cls']) <= 0.01, `SSE update CLS <= 0.01, got ${multiAudit['cls']}`);
      assert.equal(multiAudit['ghLayer'], 'user');
      assert.equal(multiAudit['ghShadowed'], 'org');
      assert.match(String(multiAudit['ghTitle']), /overrides org/);
      assert.equal(multiAudit['selfCounts'], '1 pending · 2 active');
      assert.equal(multiAudit['ghCounts'], '1 pending · 0 active');
      assert.equal(multiAudit['legEnabled'], 'false');
      assert.equal(multiAudit['legStatus'], 'disabled');
      assert.equal(multiAudit['execCount'], 3);
      assert.deepEqual(multiAudit['attDetails'], [], 'S5b: Needs You band deleted');

      // Responsive matrix: 375x812, 443x862, 1024x768, 1440x900, 1680x1822 (LTR & RTL, dark & light).
      for (const [w, h, mobile] of [
        [375, 812, true],
        [443, 862, true],
        [1024, 768, false],
        [1440, 900, false],
        [1680, 1822, false],
      ] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: mobile ? 2 : 1, mobile });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const scheme of ['dark', 'light'] as const) {
            const r = await evalJs<{
              docOv: number;
              scOv: number;
              rowOv: string[];
              maxStackH: number;
              maxSuiteH: number;
              maxAutofixH: number;
              undersized: string[];
              minContrast: number;
            }>(cdp!, `
              document.documentElement.dir = '${dir}';
              window.__fwCdp.themeMod.setUserPrefs({ colorScheme: '${scheme}' });
              window.dispatchEvent(new Event('resize'));
              const v = document.querySelector('imp-flywheel-view');
              const afBtn = v.querySelector('.fw-autofix-head');
              if (afBtn && afBtn.getAttribute('aria-expanded') !== 'true') afBtn.click();
              await new Promise((ok) => requestAnimationFrame(() => requestAnimationFrame(ok)));
              const sc = v.querySelector('.fw-scroll');
              const rowOv = [];
              for (const el of v.querySelectorAll('.fw-stack-row, .fw-autofix-row, .fw-suite-row')) {
                const ov = Math.round(el.scrollWidth - el.clientWidth);
                if (ov > 1) rowOv.push((el.dataset.sourceId || el.dataset.executorId || el.dataset.suiteId || el.className) + ':' + ov);
              }
              const maxH = (sel) => Math.max(0, ...[...v.querySelectorAll(sel)].map((e) => Math.round(e.getBoundingClientRect().height)));
              const undersized = [];
              for (const c of v.querySelectorAll('[data-band="sources"] button, [data-band="auto-fixing"] button')) {
                const b = c.getBoundingClientRect();
                if (b.width === 0 && b.height === 0) continue;
                if (b.width < 43.5 || b.height < 43.5) undersized.push((c.dataset.sourceId || c.dataset.action || c.className) + ':' + Math.round(b.width) + 'x' + Math.round(b.height));
              }
              const cvs = document.createElement('canvas');
              cvs.width = 1; cvs.height = 1;
              const ctx = cvs.getContext('2d', { willReadFrequently: true });
              const rgb = (s) => {
                if (!s || s === 'transparent') return null;
                ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = s; ctx.fillRect(0, 0, 1, 1);
                const [rr, gg, bb, aa] = ctx.getImageData(0, 0, 1, 1).data;
                return aa === 0 ? null : { r: rr, g: gg, b: bb, a: aa / 255 };
              };
              const lum = ({ r, g, b }) => {
                const f = (x) => { const y = x / 255; return y <= 0.03928 ? y / 12.92 : Math.pow((y + 0.055) / 1.055, 2.4); };
                return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
              };
              const bgOf = (el) => {
                let cur = el;
                while (cur) {
                  const c = rgb(getComputedStyle(cur).backgroundColor);
                  if (c && c.a >= 0.95) return c;
                  cur = cur.parentElement;
                }
                return { r: 255, g: 255, b: 255, a: 1 };
              };
              const cr = (el) => {
                const fg = rgb(getComputedStyle(el).color);
                if (!fg) return 21;
                const [l1, l2] = [lum(fg), lum(bgOf(el))].sort((a, b) => b - a);
                return (l1 + 0.05) / (l2 + 0.05);
              };
              const samples = [...v.querySelectorAll('.fw-stack-name, .fw-stack-meta, .fw-stack-counts, .fw-autofix-title')];
              return {
                docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
                scOv: Math.max(0, sc.scrollWidth - sc.clientWidth),
                rowOv,
                maxStackH: maxH('.fw-stack-row'),
                maxSuiteH: maxH('.fw-suite-row'),
                maxAutofixH: maxH('.fw-autofix-row'),
                undersized,
                minContrast: Math.min(...samples.map(cr)),
              };
            `);
            const tag = `${w}x${h}/${dir}/${scheme}`;
            const cap = mobile ? 56 : 40;
            assert.equal(r.docOv, 0, `${tag}: 0px doc overflow`);
            assert.equal(r.scOv, 0, `${tag}: 0px scroll overflow`);
            assert.deepEqual(r.rowOv, [], `${tag}: 0px row overflow`);
            assert.ok(r.maxStackH <= cap, `${tag}: stack row <= ${cap}px, got ${r.maxStackH}`);
            assert.ok(r.maxSuiteH <= cap, `${tag}: suite row <= ${cap}px, got ${r.maxSuiteH}`);
            assert.ok(r.maxAutofixH <= cap, `${tag}: autofix row <= ${cap}px, got ${r.maxAutofixH}`);
            assert.ok(r.minContrast >= 4.5, `${tag}: WCAG AA >= 4.5, got ${r.minContrast.toFixed(2)}`);
            if (mobile) assert.deepEqual(r.undersized, [], `${tag}: coarse targets >= 44x44px`);
            if (dir === 'ltr' && ((w === 1440 && scheme === 'dark') || (w === 375 && scheme === 'light'))) {
              await saveShot(cdp!, `flywheel_t404_multi_${w}x${h}_${scheme}`);
            }
          }
        }
      }
      await evalJs(cdp!, `document.documentElement.dir = 'ltr';`);
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

      // Source filter click (?source=self) narrows triage rows & shows honest '—' pending on unfiltered siblings; Clear filter resets.
      await evalJs(cdp!, `document.querySelector('[data-source-id="self"]').click()`);
      await waitFor(cdp!, `new URL(location.href).searchParams.get('source') === 'self' && document.querySelector('[data-source-id="self"]')?.getAttribute('aria-pressed') === 'true' && document.querySelector('[data-source-id="gh_issues"] .fw-stack-counts')?.textContent?.includes('— pending')`);
      const filteredSnap = await evalJs<{ pressed: string; otherCounts: string; bar: string }>(cdp!, `
        return {
          pressed: document.querySelector('[data-source-id="self"]')?.getAttribute('aria-pressed') ?? '',
          otherCounts: document.querySelector('[data-source-id="gh_issues"] .fw-stack-counts')?.textContent?.trim() ?? '',
          bar: document.querySelector('.fw-sources-filter-text')?.textContent?.trim() ?? '',
        };
      `);
      assert.equal(filteredSnap.pressed, 'true');
      assert.equal(filteredSnap.otherCounts, '— pending · 0 active');
      assert.equal(filteredSnap.bar, 'Source: Self Health');
      await evalJs(cdp!, `document.querySelector('.fw-sources-filter-bar [data-action="clear-filter"]').click()`);
      await waitFor(cdp!, `!new URL(location.href).searchParams.get('source') && document.querySelector('[data-source-id="self"]')?.getAttribute('aria-pressed') !== 'true'`);

      // Triage drawer with > 1 enabled executor shows enabled-only executor picker and sends chosen executor on Accept.
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-g10' }, null, { focusDrawer: true })`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-drawer[open][data-state="open"] [data-triage-input="executor"]')) && Boolean(document.querySelector('imp-drawer[open][data-state="open"] [data-triage-action="accept"]:not(:disabled)'))`);
      await evalJs(cdp!, `
        const dr = document.querySelector('imp-drawer[open]');
        await Promise.allSettled(dr.getAnimations({ subtree: true }).map((a) => a.finished));
        await new Promise((r) => setTimeout(r, 80));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const execOpts = await evalJs<string[]>(cdp!, `
        const sel = document.querySelector('imp-drawer[open] [data-triage-input="executor"]');
        const vals = sel.options.map((o) => o.value);
        sel.value = 'runner';
        sel.dispatchEvent(new CustomEvent('imp-change', { bubbles: true }));
        return vals;
      `);
      assert.deepEqual(execOpts, ['', 'impromptu', 'runner'], 'disabled executor excluded from picker');
      await trustedClick(cdp!, `return document.querySelector('imp-drawer[open] [data-triage-action="accept"]');`);
      for (let i = 0; i < 50 && !sim.posts.some((p) => p.url === '/api/flywheel/triage/bind-g10'); i += 1) {
        await new Promise((r) => setTimeout(r, 20));
      }
      const accPost = sim.posts.find((p) => p.url === '/api/flywheel/triage/bind-g10');
      assert.equal(accPost?.body['action'], 'accept');
      assert.equal(accPost?.body['executor'], 'runner');

      // Read-only gating disables triage/health write buttons when callbacks are omitted.
      const roDisabled = await evalJs<{ runDue: boolean; runAll: boolean }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        v.setCallbacks({});
        return {
          runDue: Boolean(v.querySelector('[data-health-action="run-due"]')?.disabled),
          runAll: Boolean(v.querySelector('[data-health-action="run-all"]')?.disabled),
        };
      `);
      assert.deepEqual(roDisabled, { runDue: true, runAll: true });

      // 3. Legacy pipeline deep links forward cleanly to /?view=tasks&tab=pipeline.
      resetNet();
      sim = createSim('needs_you');
      for (const [fromQs, want] of [
        ['view=flywheel&section=pipeline', { view: 'tasks', tab: 'pipeline' }],
        ['view=flywheel&section=items&window=6h', { view: 'tasks', tab: 'pipeline', section: 'items', window: '6h' }],
        ['view=flywheel&section=trends&window=4d', { view: 'tasks', tab: 'pipeline', section: 'trends', window: '4d' }],
        ['view=flywheel&drawer=lane:train', { view: 'tasks', tab: 'pipeline', focus: 'lane:train' }],
        ['view=flywheel&focus=lane:promote', { view: 'tasks', tab: 'pipeline', focus: 'lane:promote' }],
        ['view=flywheel&focus=batch:94', { view: 'tasks', tab: 'pipeline', focus: 'batch:94' }],
        ['view=flywheel&focus=kpi:queued', { view: 'tasks', tab: 'pipeline', focus: 'kpi:queued' }],
        ['view=flywheel&scope=approved', { view: 'tasks', tab: 'pipeline', stage: 'approved' }],
      ] as const) {
        await cdp!.send('Page.navigate', { url: `${baseUrl}/?${fromQs}` });
        await waitFor(cdp!, `new URL(location.href).searchParams.get('view') === 'tasks' && new URL(location.href).searchParams.get('tab') === 'pipeline'`);
        const got = await evalJs<Record<string, string>>(cdp!, `return Object.fromEntries(new URL(location.href).searchParams.entries());`);
        for (const [k, val] of Object.entries(want)) {
          assert.equal(got[k], val, `${fromQs} -> ${k}=${val} (got ${JSON.stringify(got)})`);
        }
        assert.equal(got['drawer'], undefined, `${fromQs} strips legacy drawer=`);
      }

      // 4. Graceful fallback when tasks page is NOT registered: stay on flywheel, show dismissible notice,
      //    clear legacy params, and open auto-fixing task in local task drawer.
      for (const fromQs of ['view=flywheel&drawer=lane:train', 'view=flywheel&section=pipeline'] as const) {
        await cdp!.send('Page.navigate', { url: `${baseUrl}/no-tasks?${fromQs}` });
        await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-notice-banner:not([hidden])')) && Boolean(document.querySelector('imp-flywheel-view .fw-suite-row'))`);
        const fb = await evalJs<{ view: string; drawer: string | null; section: string | null; notice: string }>(cdp!, `
          const sp = new URL(location.href).searchParams;
          return {
            view: sp.get('view') ?? '',
            drawer: sp.get('drawer'),
            section: sp.get('section'),
            notice: document.querySelector('imp-flywheel-view .fw-notice-banner')?.textContent?.trim() ?? '',
          };
        `);
        assert.equal(fb.view, 'flywheel');
        assert.equal(fb.drawer, null);
        assert.equal(fb.section, null);
        assert.match(fb.notice, /Pipeline moved to Tasks/);
      }
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view').openDrawer({ kind: 'task', id: 'task-6714' })`);
      await waitFor(cdp!, `/Task details moved to Tasks/.test(document.querySelector('imp-flywheel-view .fw-notice-banner')?.textContent ?? '')`);
      assert.equal(await evalJs<boolean>(cdp!, `return Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]'));`), false, 'no duplicate Flywheel task drawer when Tasks is disabled');

      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await evalJs(cdp!, `document.documentElement.dir = 'ltr';`).catch(() => {});
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      resetNet();
    }
  });

  it('executes inline M2.1 control, triage, unbound findings, reopen, DAG preview, undo toast, revision popover & Sources disclosure (<100ms RAIL)', async () => {
    sim = createSim('needs_you');
    sim.promoteBroken = true;
    const g10 = sim.bindings.find((b) => b.binding_id === 'bind-g10');
    if (g10) { g10.status = 'accepted'; g10.task_id = 'task-6799'; }
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length === 5`);
    sim.promoteBroken = false;

    // 4. Band 0 Live Revision pill opens compact kpi:revision popover in < 100ms RAIL.
    const kpiAudit = await evalJs<{ ms: number; text: string }>(cdp!, `
      const t0 = performance.now();
      document.querySelector('.fw-rev-pill').click();
      const ms = performance.now() - t0;
      const pop = [...document.querySelectorAll('imp-popover')].find((p) => p.open);
      const dr = document.querySelector('imp-flywheel-view imp-drawer[open]');
      const surf = pop ?? dr;
      return { ms, text: surf?.textContent ?? '' };
    `);
    assert.ok(kpiAudit.ms < 100, `Revision KPI explain RAIL < 100ms, got ${kpiAudit.ms.toFixed(1)}ms`);
    assert.match(kpiAudit.text, /Live Revision/);
    assert.match(kpiAudit.text, /@512/);
    assert.match(kpiAudit.text, /@510/);
    assert.match(kpiAudit.text, /Live runtime provenance/);

    // 5. Band 3b unbound health finding Snooze in docked Suite drawer, DAG Sync dry-run -> sealed <imp-confirm-gate> apply, & Archive retired suite.
    await evalJs(cdp!, `
      const row = document.querySelector('.fw-suite-row[data-suite-id="arch-oss"]');
      [...row.querySelectorAll('button')].find((b) => /Triage/i.test(b.textContent)).click();
    `);
    await waitFor(cdp!, `[...document.querySelectorAll('imp-drawer[open] .fw-finding-row')].some((r) => r.textContent.includes('flywheel_routes.rs'))`);
    await evalJs(cdp!, `
      const frow = [...document.querySelectorAll('imp-drawer[open] .fw-finding-row')].find((r) => r.textContent.includes('flywheel_routes.rs'));
      [...frow.querySelectorAll('button')].find((b) => /Snooze/i.test(b.textContent)).click();
    `);
    await waitFor(cdp!, `document.querySelector('.fw-suite-row[data-suite-id="arch-oss"] .fw-suite-badge')?.dataset.tone === 'accent'`);
    const findingPost = sim.posts.find((p) => p.url === '/api/flywheel/health/findings');
    assert.ok(findingPost);
    assert.deepEqual(findingPost.body['fingerprints'], ['fp-unbound-1']);
    assert.equal(findingPost.body['expected_version'], 19);

    await evalJs(cdp!, `document.querySelector('.fw-suite-row[data-suite-id="dag_integrity"] .fw-suite-title').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-drawer[open] button[data-finding-action="sync-dag"]'))`);
    await evalJs(cdp!, `document.querySelector('imp-drawer[open] button[data-finding-action="sync-dag"]').click()`);
    await waitFor(cdp!, `[...document.querySelectorAll('imp-drawer[open] button')].some((b) => /Apply/i.test(b.textContent))`);
    await trustedClick(cdp!, `return [...document.querySelectorAll('imp-drawer[open] button')].find((b) => /Apply/i.test(b.textContent));`);
    await acceptConfirmGate(cdp!);
    await waitFor(cdp!, `document.querySelector('.fw-suite-row[data-suite-id="dag_integrity"] .fw-suite-badge')?.dataset.tone === 'ok'`);
    assert.equal(sim.dagSynced, true);
    const dagPosts = sim.posts.filter((p) => p.body['action'] === 'sync_dag_edges');
    assert.equal(dagPosts.length, 2);
    assert.deepEqual(dagPosts[0]?.body['task_ids'], ['task-6714']);
    assert.deepEqual(dagPosts[1]?.body['task_ids'], ['task-6714']);

    await evalJs(cdp!, `document.querySelector('[data-health-action="toggle-retired"]').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-inactive-row button'))`);
    await trustedClick(cdp!, `return [...document.querySelectorAll('.fw-inactive-row button')].find((b) => /Archive/i.test(b.textContent));`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-inactive-row button[data-armed="true"]'))`);
    await trustedClick(cdp!, `return document.querySelector('.fw-inactive-row button[data-armed="true"]');`);
    await waitFor(cdp!, `document.querySelector('.fw-inactive-wrap').hidden === true`);
    assert.equal(sim.retiredArchived, true);

    // 6. Sources & Executors disclosure expands in < 100ms RAIL with zero <imp-plot> or pipeline bands.
    const sourcesAudit = await evalJs<{ ms: number; expanded: boolean; rows: number; plots: number }>(cdp!, `
      const t0 = performance.now();
      const btn = document.querySelector('[data-band="sources"] .fw-fold-toggle');
      btn.click();
      const ms = performance.now() - t0;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return {
        ms,
        expanded: btn.getAttribute('aria-expanded') === 'true',
        rows: document.querySelectorAll('[data-band="sources"] .fw-stack-row').length,
        plots: document.querySelectorAll('imp-flywheel-view imp-plot').length,
      };
    `);
    assert.ok(sourcesAudit.ms < 100, `Sources expand RAIL < 100ms, got ${sourcesAudit.ms.toFixed(1)}ms`);
    assert.equal(sourcesAudit.expanded, true);
    assert.ok(sourcesAudit.rows >= 2);
    assert.equal(sourcesAudit.plots, 0);

    // Every single mutation included a unique non-empty client_op_id.
    const ctrlPosts = sim.posts.filter((p) => p.url !== '/api/flywheel/health/run');
    const opIds = new Set(ctrlPosts.map((p) => String(p.body['client_op_id'] ?? '')));
    assert.equal(opIds.size, ctrlPosts.length);
    assert.equal(opIds.has(''), false);
    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('M2.3: inspects all 4 drawer targets (docked 1440 & overlay 1024, Light+Dark), confirms breaker reset, handles j/k/Enter/Escape/r// + PageSearch, and restores focus= URL deep-links', async () => {
    sim = createSim('needs_you');
    sim.breakerOpen = true;
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });

    // 1. Cold-load URL deep-link round-trip across the 3 retained Flywheel focus targets; task: delegates to Tasks WorkDrawer.
    for (const [focusParam, expectRe] of [
      ['triage:bind-g10', /G10|Accept/i],
      ['suite:arch-oss', /Findings[\s\S]*Checks[\s\S]*Runs/i],
      ['kpi:revision', /Live @512[\s\S]*@510/i],
    ] as const) {
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=${encodeURIComponent(focusParam)}` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]'))`);
      await waitFor(cdp!, `${expectRe.toString()}.test(document.querySelector('imp-flywheel-view imp-drawer[open]')?.textContent ?? '')`);
      const snap = await evalJs<{ pin: string; side: string; overflow: number; focus: string }>(cdp!, `
        const dr = document.querySelector('imp-flywheel-view imp-drawer[open]');
        const sc = document.querySelector('imp-flywheel-view .fw-scroll');
        return {
          pin: dr.getAttribute('pin') ?? '',
          side: dr.getAttribute('side') ?? '',
          overflow: Math.max(
            document.documentElement.scrollWidth - window.innerWidth,
            sc ? sc.scrollWidth - sc.clientWidth : 0,
          ),
          focus: new URL(location.href).searchParams.get('focus') ?? '',
        };
      `);
      assert.equal(snap.side, 'end');
      assert.equal(snap.pin, 'docked', `${focusParam} stays docked at 1440×900`);
      assert.ok(snap.overflow <= 0, `${focusParam} must have 0px overflow at 1440×900, got ${snap.overflow}`);
      assert.equal(snap.focus, focusParam);
    }

    // 2. Suite drawer (1440×900 Light) switches Findings/Checks/Runs tabs with 0px overflow + preserveDom across target switch.
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=suite:arch-oss` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open] [role="tab"]'))`);
    await evalJs(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'light' });
      window.__fwDrawerRef = document.querySelector('imp-flywheel-view imp-drawer');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    await saveShot(cdp!, 'flywheel_m2_3_1440x900_suite_drawer_light');
    for (const tabLabel of ['Checks', 'Runs', 'Findings'] as const) {
      const ms = await evalJs<number>(cdp!, `
        const t0 = performance.now();
        [...document.querySelectorAll('imp-drawer[open] [role="tab"]')].find((b) => b.textContent.includes('${tabLabel}')).click();
        return performance.now() - t0;
      `);
      assert.ok(ms < 100, `Suite tab ${tabLabel} switch < 100ms RAIL, got ${ms.toFixed(1)}ms`);
    }

    // 3. Switching suite -> triage (1440×900 Dark) preserves exact <imp-drawer> DOM identity; task: deep-link delegates to Tasks WorkDrawer.
    await evalJs(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
      window.__fwCdp.mounted.setParams({ focus: 'triage:bind-g10' });
    `);
    await waitFor(
      cdp!,
      `/G10|Accept/i.test(document.querySelector('imp-flywheel-view imp-drawer[open]')?.textContent ?? '')`,
    );
    const sameDrawerEl = await evalJs<boolean>(cdp!, `return document.querySelector('imp-flywheel-view imp-drawer') === window.__fwDrawerRef;`);
    assert.equal(sameDrawerEl, true, 'switching drawer targets preserves exact <imp-drawer> DOM identity');
    const darkOverflow = await evalJs<number>(cdp!, `return document.documentElement.scrollWidth - window.innerWidth;`);
    assert.ok(darkOverflow <= 0);
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=task:task-6714` });
    await waitFor(cdp!, `(() => { const sp = new URL(location.href).searchParams; return sp.get('view') === 'tasks' && sp.get('task') === 'task-6714'; })()`);
    assert.equal(await evalJs<boolean>(cdp!, `return Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]'));`), false, 'task deep-link never opens duplicate Flywheel drawer');
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-suite-row[data-suite-id="arch-oss"] .fw-suite-title'))`);

    // 4. Breaker reset <imp-confirm-gate> from Band 1 while suite drawer is docked:
    //    Escape closes ONLY the confirm-gate while keeping drawer open; confirming resets breaker.
    await evalJs(cdp!, `
      const st = document.querySelector('[data-action="toggle-sources"]');
      if (st && st.getAttribute('aria-expanded') !== 'true') st.click();
      document.querySelector('.fw-suite-row[data-suite-id="arch-oss"] .fw-suite-title').click();
    `);
    await waitFor(cdp!, `new URL(location.href).searchParams.get('focus') === 'suite:arch-oss' && Boolean(document.querySelector('[data-part="circuit-breaker"] button[data-action="reset-breaker"]:not([hidden])'))`);
    const postsBeforeBreaker = sim.posts.length;
    await trustedClick(cdp!, `return document.querySelector('[data-part="circuit-breaker"] button[data-action="reset-breaker"]');`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-confirm-gate[open]'))`);
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-confirm-gate[open]')`);
    assert.equal(
      await evalJs<boolean>(cdp!, `return Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]'));`),
      true,
      'Escape on <imp-confirm-gate> must keep the underlying <imp-drawer> open',
    );
    assert.equal(sim.posts.length, postsBeforeBreaker, 'cancelled <imp-confirm-gate> sends 0 POSTs');
    await trustedClick(cdp!, `return document.querySelector('[data-part="circuit-breaker"] button[data-action="reset-breaker"]');`);
    await acceptConfirmGate(cdp!);
    await waitFor(cdp!, `!document.querySelector('[data-part="circuit-breaker"] button[data-action="reset-breaker"]:not([hidden])')`);
    assert.equal(sim.breakerOpen, false);

    // 5. Keyboard ergonomics: Escape closes drawer (clears focus= & returns focus to trigger), j/k/Enter navigates rows & opens drawer, r re-runs focused suite, / opens <imp-omnibox> with Flywheel PageSearchSource, and inputs/modifiers are never hijacked.
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);
    const afterClose = await evalJs<{ focus: string; activeOnTrigger: boolean }>(cdp!, `
      return {
        focus: new URL(location.href).searchParams.get('focus') ?? '',
        activeOnTrigger: document.activeElement?.matches?.('.fw-suite-row[data-suite-id="arch-oss"] .fw-suite-title') ?? false,
      };
    `);
    assert.equal(afterClose.focus, '', 'Escape clears focus= URL param');
    assert.equal(afterClose.activeOnTrigger, true, 'Escape returns focus to triggering element');

    // Blur to body and walk j/k across Band 1 -> Band 3 suites; Enter opens drawer in <100ms; r triggers suite health/run.
    await evalJs(cdp!, `document.activeElement?.blur?.();`);
    await pressKey(cdp!, 'j');
    const firstNav = await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`);
    assert.ok(firstNav.length > 0, 'j selects first visible navigable row');
    // Modifier shortcuts (Ctrl+j = 2, Meta+r = 4) must be completely ignored.
    const runsBeforeMod = sim.posts.filter((p) => p.url === '/api/flywheel/health/run').length;
    await pressKey(cdp!, 'j', 2);
    await pressKey(cdp!, 'r', 4);
    assert.equal(
      await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`),
      firstNav,
      'Ctrl+j must not move Flywheel row cursor',
    );
    assert.equal(sim.posts.filter((p) => p.url === '/api/flywheel/health/run').length, runsBeforeMod);

    // Step down with j until a suite row is selected, verify k steps back and j returns, then press r & Enter.
    for (let i = 0; i < 8; i += 1) {
      const cur = await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`);
      if (cur.startsWith('suite:')) break;
      await pressKey(cdp!, 'j');
    }
    const suiteNav = await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`);
    assert.match(suiteNav, /^suite:/, 'j selects Project Health suite row');
    await pressKey(cdp!, 'j');
    assert.notEqual(
      await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`),
      suiteNav,
    );
    await pressKey(cdp!, 'k');
    assert.equal(
      await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`),
      suiteNav,
    );
    await pressKey(cdp!, 'r');
    await waitFor(cdp!, `Boolean(document.querySelector('[data-fw-nav="${suiteNav}"]'))`);
    await new Promise((r) => setTimeout(r, 60));
    const suiteRunPost = sim.posts.filter((p) => p.url === '/api/flywheel/health/run').at(-1);
    assert.equal(suiteRunPost?.body['suite_id'], suiteNav.slice('suite:'.length), 'r re-runs focused suite');

    await pressKey(cdp!, 'Enter');
    await waitFor(cdp!, `new URL(location.href).searchParams.get('focus') === '${suiteNav}'`);
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);

    // `/` opens Flywheel page-search in <imp-omnibox>; typing j/k/r inside omnibox never hijacks rows; Escape closes omnibox cleanly.
    await pressKey(cdp!, '/');
    await waitFor(cdp!, `Boolean(document.querySelector('imp-omnibox[data-page-search], imp-omnibox[open]') || document.activeElement?.closest?.('imp-omnibox'))`);
    await pressKey(cdp!, 'j');
    assert.equal(
      await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`),
      suiteNav,
      'typing j inside omnibox input must never move Flywheel cursor',
    );
    await pressKey(cdp!, 'Escape');
    await pressKey(cdp!, 'Escape');

    // Source filter Escape step: activating source filter clears cleanly on Escape.
    await evalJs(cdp!, `window.__fwCdp.mounted.setParams({ source: 'health' }); document.activeElement?.blur?.();`);
    await waitFor(cdp!, `new URL(location.href).searchParams.get('source') === 'health' && (document.querySelector('button[data-action="filters"]')?.textContent ?? '').includes('Filters (1)')`);
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!new URL(location.href).searchParams.get('source')`);

    // 6. 1024×768 tablet/compact-desktop overlay drawer (Light & Dark): 0px overflow, input Escape clears filter before closing popover.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 768, deviceScaleFactor: 2, mobile: false });
    await evalJs(cdp!, `
      for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'light' });
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      document.querySelector('.fw-suite-row[data-suite-id="arch-oss"] .fw-suite-title').click();
    `);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]'))`);
    const compactAudit = await evalJs<{ overflow: number; pin: string }>(cdp!, `
      const dr = document.querySelector('imp-flywheel-view imp-drawer[open]');
      return {
        overflow: document.documentElement.scrollWidth - window.innerWidth,
        pin: dr.getAttribute('pin') ?? 'overlay',
      };
    `);
    assert.ok(compactAudit.overflow <= 0, `1024×768 drawer must have 0px overflow, got ${compactAudit.overflow}`);
    assert.notEqual(compactAudit.pin, 'docked', '1024×768 switches cleanly to overlay drawer');
    await new Promise((r) => setTimeout(r, 280));
    await saveShot(cdp!, 'flywheel_m2_3_1024x768_suite_drawer_light');
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);

    // Focus filter input inside Filters popover: typing j/k/r// is safe and Escape clears input BEFORE closing popover.
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view').focusInlineSearch();`);
    await waitFor(cdp!, `document.activeElement?.matches?.('imp-popover[open] input[data-fw-search="true"]')`);
    await pressKey(cdp!, 'j');
    await pressKey(cdp!, 'k');
    await pressKey(cdp!, 'r');
    await pressKey(cdp!, '/');
    assert.equal(
      await evalJs<string>(cdp!, `return document.querySelector('imp-popover[open] input[data-fw-search="true"]').value;`),
      'jkr/',
      'typing j/k/r// inside filter input inserts characters without hijacking shortcuts',
    );
    await pressKey(cdp!, 'Escape');
    assert.equal(
      await evalJs<boolean>(cdp!, `const i = document.querySelector('imp-popover[open] input[data-fw-search="true"]'); return Boolean(i) && i.value === '';`),
      true,
      'first Escape inside filter input clears value without closing popover',
    );
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-popover[open]')`);

    // Dark mode check at 1024×768 (triage drawer + legacy lane:train forwards to Tasks Pipeline).
    await evalJs(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
      document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-g10' }, null, { focusDrawer: true });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    await waitFor(cdp!, `new URL(location.href).searchParams.get('focus') === 'triage:bind-g10'`);
    assert.ok(
      (await evalJs<number>(cdp!, `return document.documentElement.scrollWidth - window.innerWidth;`)) <= 0,
    );
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=lane:train` });
    await waitFor(cdp!, `(() => { const sp = new URL(location.href).searchParams; return sp.get('view') === 'tasks' && sp.get('tab') === 'pipeline' && sp.get('focus') === 'lane:train'; })()`);

    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('UI/UX polish: inline code safety, Sources breadcrumbs, docked drawer z-index, quiet sync chip & 0.55 mobile sheet', async () => {
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setDeviceMetricsOverride', {
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length >= 1 && document.querySelector('imp-flywheel-view .fw-sync-chip')?.textContent === 'Live'`);

    // Band 0 quiet Live chip preserves textContent & slot width, and reveals on revalidating/offline/missing liveRev.
    const syncAudit = await evalJs<Record<string, unknown>>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      const sc = v.querySelector('.fw-sync-chip');
      const rev = v.querySelector('.fw-rev-pill');
      const snap = () => ({
        text: sc.textContent,
        chipLive: sc.dataset.live ?? null,
        quiet: sc.dataset.quiet ?? null,
        ariaHidden: sc.getAttribute('aria-hidden'),
        opacity: getComputedStyle(sc).opacity,
        w: Math.round(sc.getBoundingClientRect().width),
        revLive: rev.dataset.live ?? null,
        revTitle: rev.title,
      });
      const live = snap();
      v.setState({ revalidating: true });
      const syncing = snap();
      v.setState({ revalidating: false, fromCache: true });
      const cached = snap();
      v.setState({ fromCache: false, connectionState: 'reconnecting' });
      const reconnecting = snap();
      v.setState({ offline: true });
      const offline = snap();
      v.setState({ offline: false });
      const origData = v._data;
      v.setState({
        data: {
          ...origData,
          verdict: { ...origData.verdict, live_promoted_rev: null },
          summary: { ...origData.summary, live_promoted_rev: null },
          lane_health: origData.lane_health ? {
            ...origData.lane_health,
            promote_lane: origData.lane_health.promote_lane ? {
              ...origData.lane_health.promote_lane,
              live_promoted_rev: null,
              last_promoted_rev: null,
            } : undefined,
          } : undefined,
        },
      });
      const noRev = snap();
      v.setState({ data: origData });
      return { live, syncing, cached, reconnecting, offline, noRev };
    `);
    assert.deepEqual(
      {
        text: (syncAudit['live'] as Record<string, unknown>)['text'],
        chipLive: (syncAudit['live'] as Record<string, unknown>)['chipLive'],
        quiet: (syncAudit['live'] as Record<string, unknown>)['quiet'],
        ariaHidden: (syncAudit['live'] as Record<string, unknown>)['ariaHidden'],
        opacity: (syncAudit['live'] as Record<string, unknown>)['opacity'],
        revLive: (syncAudit['live'] as Record<string, unknown>)['revLive'],
      },
      { text: 'Live', chipLive: 'true', quiet: 'true', ariaHidden: 'true', opacity: '0', revLive: 'ok' },
    );
    assert.ok(Number((syncAudit['live'] as Record<string, unknown>)['w']) > 0, 'quiet Live chip retains slot geometry');
    for (const k of ['syncing', 'cached', 'reconnecting', 'offline', 'noRev']) {
      const s = syncAudit[k] as Record<string, unknown>;
      assert.equal(s['quiet'], null, `${k} sync chip must not be quiet`);
      assert.equal(s['ariaHidden'], null, `${k} sync chip must not be aria-hidden`);
      assert.equal(s['opacity'], '1', `${k} sync chip must be visible`);
    }
    assert.equal((syncAudit['syncing'] as Record<string, unknown>)['revLive'], 'syncing');
    assert.equal((syncAudit['cached'] as Record<string, unknown>)['revLive'], 'cached');
    assert.equal((syncAudit['cached'] as Record<string, unknown>)['chipLive'], 'false');
    assert.equal((syncAudit['reconnecting'] as Record<string, unknown>)['revLive'], 'warn');
    assert.equal((syncAudit['reconnecting'] as Record<string, unknown>)['chipLive'], 'false');
    assert.equal((syncAudit['offline'] as Record<string, unknown>)['revLive'], 'warn');
    assert.equal((syncAudit['offline'] as Record<string, unknown>)['chipLive'], 'false');
    assert.match(String((syncAudit['offline'] as Record<string, unknown>)['revTitle']), /^Cached revision @/);
    assert.equal((syncAudit['noRev'] as Record<string, unknown>)['revLive'], null);

    // Inline code safety + zero DOM churn on identical re-render, plus Sources & Executors breadcrumbs and labels.
    const polishAudit = await evalJs<Record<string, unknown>>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      const d = v._data;
      const codeTitle = 'Fix \`packages/flywheel\` and \`<script>alert(1)</script>\`';
      const patched = {
        ...d,
        snapshot_gen: 9991,
        executors: [{ id: 'impromptu', label: 'Impromptu', kind: 'impromptu', active_count: 7, landed_count: 11 }],
        sources: [
          { id: 'fw', label: 'imp::flywheel', kind: 'store_channel', triage: 'auto', executor: 'impromptu', active_count: 7, landed_count: 10 },
          { id: 'h-eff', label: 'Health:runtime Efficiency', kind: 'self', triage: 'manual', executor: 'impromptu', active_count: 0, landed_count: 1 },
        ],
        auto_fixing: d.auto_fixing.map((af, i) => i === 0 ? { ...af, title: codeTitle, task_stage: 'submitted' } : af),
      };
      v.setState({ data: patched });
      v.querySelector('[data-action="toggle-sources"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sourcesCrumbs = [...document.querySelectorAll('.imp-wb-breadcrumb-item')].map((e) => e.textContent.trim());
      const scriptCount = v.querySelectorAll('script').length;
      const srcLabels = [...v.querySelectorAll('[data-stack-group="sources"] .fw-stack-name')].map((e) => e.textContent);
      v.openDrawer({ kind: 'triage', id: 'bind-g10' }, null, { focusDrawer: false });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const triageOpen = Boolean(v.querySelector('imp-drawer[open]'));
      v.closeDrawer({ emit: true, restoreFocus: false });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { sourcesCrumbs, triageOpen, scriptCount, srcLabels };
    `);
    assert.equal(polishAudit['triageOpen'], true);
    assert.equal(polishAudit['scriptCount'], 0);
    assert.deepEqual(polishAudit['srcLabels'], ['imp::flywheel', 'Health: Runtime Efficiency']);

    // Docked suite drawer at 1440x900 sits below floating omnibox & shows gate chip + tonal finding CTAs.
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view .fw-suite-title').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open][pin="docked"] .fw-finding-row'))`);
    const dockedAudit = await evalJs<Record<string, unknown>>(cdp!, `
      const drw = document.querySelector('imp-flywheel-view imp-drawer[open]');
      const bb = document.querySelector('#pane-bottombar');
      const omni = document.querySelector('imp-omnibox');
      const or = omni?.getBoundingClientRect();
      const hit = or && or.width > 0 ? document.elementFromPoint(or.right - 20, or.top + or.height / 2) : null;
      const activeRow = document.querySelector('.fw-suite-row[data-drawer-open="true"]');
      const gate = drw.querySelector('.fw-drawer-gate')?.getBoundingClientRect();
      const crumbs = [...document.querySelectorAll('.imp-wb-breadcrumb-item')].map((e) => e.textContent.trim());
      return {
        drwZ: Number(getComputedStyle(drw).zIndex),
        bbZ: bb ? Number(getComputedStyle(bb).zIndex) : 0,
        hitInDrawer: Boolean(hit?.closest('imp-drawer')),
        activeShadow: activeRow ? getComputedStyle(activeRow).boxShadow : 'none',
        gateVisible: Boolean(gate && gate.width > 0 && gate.height > 0),
        primaryCount: drw.querySelectorAll('.fw-btn-primary').length,
        tonalCount: drw.querySelectorAll('.fw-btn-tonal').length,
        crumbs,
      };
    `);
    assert.ok(Number(dockedAudit['drwZ']) < Number(dockedAudit['bbZ']), `docked drawer z-index ${dockedAudit['drwZ']} < bottombar ${dockedAudit['bbZ']}`);
    assert.equal(dockedAudit['hitInDrawer'], false, 'floating omnibox right edge is not buried by docked drawer');
    assert.notEqual(dockedAudit['activeShadow'], 'none');
    assert.equal(dockedAudit['gateVisible'], true);
    assert.equal(dockedAudit['primaryCount'], 1);
    assert.ok(Number(dockedAudit['tonalCount']) >= 1);
    assert.equal((dockedAudit['crumbs'] as string[]).length, 2);
    assert.doesNotMatch((dockedAudit['crumbs'] as string[])[1]!, /^suite:/);

    // Overlay drawer at 1024x768 keeps --imp-z-sheet (above floating omnibox).
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 768, deviceScaleFactor: 1, mobile: false });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]:not([pin="docked"])'))`);
    const overlayZ = await evalJs<number>(cdp!, `return Number(getComputedStyle(document.querySelector('imp-flywheel-view imp-drawer[open]')).zIndex);`);
    assert.ok(overlayZ > Number(dockedAudit['bbZ']), `overlay drawer z-index ${overlayZ} stays above bottombar`);

    // Unknown focus=s1 (alone and with section=sources) is never hijacked by breadcrumb override; clearSnapshot clears override.
    const clearedCrumb = await evalJs<number>(cdp!, `
      let lastLen = -1;
      const v = document.querySelector('imp-flywheel-view');
      v.addEventListener('imp-workbench-detail', (ev) => { lastLen = ev.detail?.segments?.length ?? -1; }, { once: true });
      v.clearSnapshot();
      return lastLen;
    `);
    assert.equal(clearedCrumb, 0);
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=s1&section=sources` });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length >= 1`);
    const s1Crumbs = await evalJs<string[]>(cdp!, `return [...document.querySelectorAll('.imp-wb-breadcrumb-item')].map((e) => e.textContent.trim());`);
    assert.ok(s1Crumbs.some((c) => c.startsWith('s1')), `unknown focus=s1 preserved: ${s1Crumbs.join(' ')}`);

    // Mobile 443/375/320: Sources rows >= 44x44px, 0px overflow, stable gutter, >= 16px search & 0.55 suite sheet.
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    try {
      for (const w of [443, 375, 320]) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: 862, deviceScaleFactor: 2, mobile: true });
        if (w === 443) {
          await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h&section=sources` });
          await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-stack-row').length >= 2`);
          await evalJs(cdp!, `
            const v = document.querySelector('imp-flywheel-view');
            const d = v._data;
            v.setState({
              data: {
                ...d,
                executors: [{ id: 'impromptu', label: 'Impromptu', kind: 'impromptu', stack_layer: 'base', active_count: 26, landed_count: 36 }],
                sources: [{ id: 'h-eff', label: 'Health:runtime Efficiency', kind: 'self', triage: 'manual', executor: 'impromptu', stack_layer: 'user', active_count: 0, landed_count: 1 }],
              },
            });
          `);
        }
        await evalJs(cdp!, `await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        const mAudit = await evalJs<Record<string, unknown>>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const smallBtns = [...v.querySelectorAll('[data-band="sources"] button')]
            .filter((b) => !b.hidden && b.getBoundingClientRect().width > 0)
            .map((b) => { const r = b.getBoundingClientRect(); return { t: b.textContent.trim(), w: r.width, h: r.height }; })
            .filter((x) => x.w < 43.5 || x.h < 43.5);
          const cardOv = [...v.querySelectorAll('.fw-sources-card, .fw-stack-row')]
            .filter((e) => e.scrollWidth > e.clientWidth + 1)
            .map((e) => ({ cls: e.className, sw: e.scrollWidth, cw: e.clientWidth, txt: e.textContent }));
          return {
            smallBtns,
            cardOv,
            docOv: document.documentElement.scrollWidth - window.innerWidth,
            gutter: getComputedStyle(v.querySelector('.fw-scroll')).scrollbarGutter,
          };
        `);
        assert.deepEqual(mAudit['smallBtns'], [], `mobile ${w} Sources buttons >= 44x44`);
        assert.deepEqual(mAudit['cardOv'], [], `mobile ${w} zero Sources overflow`);
        assert.ok(Number(mAudit['docOv']) <= 0, `mobile ${w} zero doc overflow`);
        assert.equal(mAudit['gutter'], 'stable', `mobile ${w} scrollbar-gutter stays stable`);
      }
    } finally {
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    }

    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view').focusInlineSearch()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open] input[data-fw-search="true"]'))`);
    const mobileSearchFs = await evalJs<number>(cdp!, `return parseFloat(getComputedStyle(document.querySelector('imp-flywheel-view imp-sheet[open] input[data-fw-search="true"]')).fontSize);`);
    const bodyFs = await evalJs<number>(cdp!, `return parseFloat(getComputedStyle(document.body).fontSize);`);
    assert.ok(Math.abs(mobileSearchFs - bodyFs) < 0.1, `mobile 443 search input matches canonical --imp-fs-base (${bodyFs}px), got ${mobileSearchFs}`);
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open] .imp-sheet-close').click()`);
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);

    await evalJs(cdp!, `document.querySelector('imp-flywheel-view .fw-suite-title').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open] [data-drawer-action="run-suite"]'))`);
    await evalJs(cdp!, `await new Promise((r) => setTimeout(r, 300));`);
    const sheetAudit = await evalJs<Record<string, unknown>>(cdp!, `
      const sh = document.querySelector('imp-flywheel-view imp-sheet[open]');
      const rr = sh.querySelector('[data-drawer-action="run-suite"]').getBoundingClientRect();
      const gr = sh.querySelector('.fw-drawer-gate')?.getBoundingClientRect();
      return {
        runVisible: rr.top >= 0 && rr.bottom <= window.innerHeight && rr.height >= 43.5,
        gateVisible: Boolean(gr && gr.width > 0 && gr.height > 0),
        primaryCount: sh.querySelectorAll('.fw-btn-primary').length,
      };
    `);
    assert.deepEqual(sheetAudit, { runVisible: true, gateVisible: true, primaryCount: 1 });
    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('M3.1: drives mobile <imp-sheet> across all 4 focus= kinds + Filters, shared L/R short+long swipe (Accept/Snooze/Dismiss) + Undo + RTL + reduced-motion + external gate, calm state, offline banner & bottom-bar clearance', async () => {
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-suite-row'))`);
    await evalJs(cdp!, `window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'light' });`);

    // 1. Sticky Band 0 header stays pinned at top during scroll without clipping scrollIntoView or trapping focus,
    //    and --imp-reserve-bottom clearance keeps the last disclosure CTA unobstructed above the mobile tab bar.
    const scrollAudit = await evalJs<{
      stickyTop: number;
      stickyOpaque: boolean;
      lastBottomClear: boolean;
      overflow: number;
    }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      v.style.setProperty('--imp-reserve-bottom', '56px');
      for (const sel of ['[data-health-action="toggle-passing"]', '[data-action="toggle-sources"]']) {
        const b = v.querySelector(sel);
        if (b && b.getAttribute('aria-expanded') !== 'true') b.click();
      }
      await new Promise((r) => requestAnimationFrame(r));
      const sc = v.querySelector('.fw-scroll');
      sc.scrollTop = sc.scrollHeight;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const b0 = v.querySelector('.fw-band0');
      const b0r = b0.getBoundingClientRect();
      const lastBand = [...v.querySelectorAll('.fw-main > section:not([hidden])')].at(-1);
      const tr = lastBand.getBoundingClientRect();
      const scRect = sc.getBoundingClientRect();
      const bg = getComputedStyle(b0).backgroundColor;
      sc.scrollTop = 0;
      return {
        stickyTop: Math.round(b0r.top - scRect.top),
        stickyOpaque: Boolean(bg && bg !== 'transparent' && !bg.endsWith(', 0)')),
        lastBottomClear: tr.bottom <= scRect.bottom - 56 + 1,
        overflow: Math.max(0, sc.scrollWidth - sc.clientWidth),
      };
    `);
    assert.equal(scrollAudit.stickyTop, 0, 'Band 0 remains pinned at top on scroll');
    assert.equal(scrollAudit.stickyOpaque, true, 'sticky header has opaque surface token');
    assert.equal(scrollAudit.lastBottomClear, true, 'bottom-bar reserve leaves final CTA completely unobstructed');
    assert.equal(scrollAudit.overflow, 0);

    // 3. All 5 canonical focus= kinds open in bottom <imp-sheet> (NEVER <imp-drawer>) on mobile,
    //    sync URL focus=, pass 0px overflow & >=44px sheet touch targets, support 2-detent snap, and restore focus on close.
    const assertMobileSheet = async (expectedFocus: string, expectedKind: string): Promise<void> => {
      await waitFor(
        cdp!,
        `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open]')) && new URL(location.href).searchParams.get('focus') === '${expectedFocus}'`,
      );
      const st = await evalJs<{
        drawerOpen: boolean;
        kind: string;
        overflow: number;
        sheetOverflow: number;
        undersized: string[];
      }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const sh = v.querySelector('imp-sheet[open]');
        const body = sh.querySelector('.fw-drawer-body');
        const undersized = [];
        for (const c of sh.querySelectorAll('button, a[href], input, select')) {
          const r = c.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          if (r.width < 43.5 || r.height < 43.5) {
            undersized.push((c.className || c.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
        return {
          drawerOpen: Boolean(v.querySelector('imp-drawer[open]')),
          kind: sh.dataset.drawerKind ?? '',
          overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          sheetOverflow: body ? Math.max(0, body.scrollWidth - body.clientWidth) : 0,
          undersized,
        };
      `);
      assert.equal(st.drawerOpen, false, `desktop <imp-drawer> never opens on mobile for ${expectedFocus}`);
      assert.equal(st.kind, expectedKind);
      assert.equal(st.overflow, 0, `0px overflow with ${expectedFocus} sheet open`);
      assert.equal(st.sheetOverflow, 0, `0px sheet body overflow for ${expectedFocus}`);
      assert.deepEqual(st.undersized, [], `every interactive control in ${expectedFocus} sheet >= 44x44px`);
    };

    // (3a) triage:<binding_id> sheet (Light screenshot) + two-detent expand via handle ArrowUp
    await evalJs(cdp!, `
      document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-g10' }, null, { focusDrawer: true });
    `);
    await assertMobileSheet('triage:bind-g10', 'triage');
    const expandedVal = await evalJs<string>(cdp!, `
      const h = document.querySelector('imp-flywheel-view imp-sheet[open] .imp-sheet-handle');
      h.focus();
      h.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }));
      return h.getAttribute('aria-valuenow') ?? '';
    `);
    assert.equal(expandedVal, '92', 'bottom sheet expands from half (55%) to full (92%) detent');
    await waitFor(
      cdp!,
      `(() => { const s = document.querySelector('imp-flywheel-view imp-sheet[open]'); return s?.dataset.state === 'open' && Math.abs(parseFloat(s.style.getPropertyValue('--_sheet-y') || '0')) < 2; })()`,
    );
    await saveShot(cdp!, 'flywheel_m3_1_390x844_sheet_triage_light');

    // (3b) suite:<suite_id> sheet (Dark screenshot)
    await evalJs(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
      document.querySelector('imp-flywheel-view imp-sheet[open] .imp-sheet-close').click();
    `);
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]') && !new URL(location.href).searchParams.get('focus')`);
    await evalJs(cdp!, `document.querySelector('.fw-suite-row[data-suite-id="arch-oss"] .fw-suite-title').click()`);
    await assertMobileSheet('suite:arch-oss', 'suite');
    await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open]')?.dataset.state === 'open'`);
    await saveShot(cdp!, 'flywheel_m3_1_390x844_sheet_suite_dark');

    // Close via Escape and verify opener focus restoration to the suite trigger.
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]') && !new URL(location.href).searchParams.get('focus')`);
    assert.equal(
      await evalJs<boolean>(cdp!, `return Boolean(document.activeElement?.closest('.fw-suite-row[data-suite-id="arch-oss"]'));`),
      true,
      'closing mobile sheet restores focus to the suite opener',
    );

    // (3c) kpi:revision sheet via direct tap on the mobile revision badge
    await evalJs(cdp!, `document.querySelector('.fw-rev-pill').click()`);
    await assertMobileSheet('kpi:revision', 'kpi');

    // (3d) legacy lane:submit deep-link forwards cleanly to Tasks Pipeline
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=lane:submit` });
    await waitFor(cdp!, `(() => { const sp = new URL(location.href).searchParams; return sp.get('view') === 'tasks' && sp.get('tab') === 'pipeline' && sp.get('focus') === 'lane:submit'; })()`);

    // (3e) task:<task_id> deep-link delegates to Tasks WorkDrawer; triage:<id> sheet resizes 375×812 -> 1440×900 docked drawer -> 375×812 sheet
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=task:task-6714` });
    await waitFor(cdp!, `(() => { const sp = new URL(location.href).searchParams; return sp.get('view') === 'tasks' && sp.get('task') === 'task-6714'; })()`);
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=triage:bind-g10` });
    await assertMobileSheet('triage:bind-g10', 'triage');

    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(cdp!, `window.dispatchEvent(new Event('resize'));`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open][pin="docked"]')) && !document.querySelector('imp-flywheel-view imp-sheet[open]')`);
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    await evalJs(cdp!, `window.dispatchEvent(new Event('resize'));`);
    await assertMobileSheet('triage:bind-g10', 'triage');
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);

    // 4. Mobile Filters sheet, direct header Refresh & <imp-confirm-gate> safety preserved for breaker reset.
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-action="filters"]').click()`);
    await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open]')?.dataset.sheetAux === 'filters'`);
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);

    sim.breakerOpen = true;
    await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled === false`);
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]').click()`);
    await evalJs(cdp!, `const st = document.querySelector('[data-action="toggle-sources"]'); if (st && st.getAttribute('aria-expanded') !== 'true') st.click();`);
    await waitFor(cdp!, `Boolean(document.querySelector('[data-part="circuit-breaker"] button[data-action="reset-breaker"]:not([hidden])'))`);
    await trustedClick(cdp!, `return document.querySelector('[data-part="circuit-breaker"] button[data-action="reset-breaker"]');`);
    await acceptConfirmGate(cdp!);
    await waitFor(cdp!, `!document.querySelector('[data-part="circuit-breaker"] button[data-action="reset-breaker"]:not([hidden])')`);
    assert.equal(sim.posts.at(-1)?.body['action'], 'reset_breaker');

    // 5. Offline status strip on mobile preserves cached snapshot, disables write CTAs & provides >=44px Retry.
    await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(false);`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-status-strip:not([hidden])'))`);
    const offlineAudit = await evalJs<{ text: string; retryOk: boolean; acceptDisabled: boolean }>(cdp!, `
      const strip = document.querySelector('.fw-status-strip');
      const retry = strip.querySelector('button[data-action="status-retry"]');
      const rr = retry.getBoundingClientRect();
      const acc = document.querySelector('button[data-health-action="run-due"]');
      return {
        text: strip.textContent ?? '',
        retryOk: rr.width >= 43.5 && rr.height >= 43.5,
        acceptDisabled: Boolean(acc?.disabled),
      };
    `);
    assert.match(offlineAudit.text, /Offline/i);
    assert.equal(offlineAudit.retryOk, true);
    assert.equal(offlineAudit.acceptDisabled, true);
    await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(true);`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-status-strip[hidden]'))`);

    // 6. Calm mobile state (needs_you == 0): Band 1 hidden, calm summary card shown, nav badge null.
    sim = createSim('clear');
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `document.querySelector('imp-flywheel-view .fw-verdict-headline')?.textContent?.trim() === 'Healthy'`);
    const calmAudit = await evalJs<{ band1Hidden: boolean; verdict: string; overflow: number }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      return {
        band1Hidden: !v.querySelector('[data-band="needs-you"]'),
        verdict: v.querySelector('.fw-verdict-headline')?.textContent?.trim() ?? '',
        overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
      };
    `);
    assert.equal(calmAudit.band1Hidden, true);
    assert.equal(calmAudit.verdict, 'Healthy');
    assert.equal(calmAudit.overflow, 0);

    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('M3.2 + M3.3: offline IDB cold reload (<=100ms), E_OFFLINE_ONE_WAY, two-way outbox + Undo toast + 409, sign-out IDB wipe, Zone B resume & glanceable redact_locked', async (t) => {
    resetNet();
    cdp!.consoleErrors.length = 0;
    sim = createSim('needs_you');
    sim.breakerOpen = true;
    sim.autoEtag = true;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });

    // 1. Uncached offline cold open -> <imp-state-card kind="offline"> + Retry, 0 fetches, no Live dot.
    await cdp!.send('Page.navigate', { url: `${baseUrl}/offline-harness?mode=offline&inst=cdp-empty` });
    await waitFor(cdp!, `Boolean(window.__fwOff?.ready && document.querySelector('imp-flywheel-view imp-state-card[kind="offline"]'))`);
    const emptyAudit = await evalJs<{ calls: number; live: string; hasRetry: boolean; title: string }>(cdp!, `
      const sc = document.querySelector('imp-flywheel-view imp-state-card[kind="offline"]');
      const chip = document.querySelector('imp-flywheel-view .fw-sync-chip');
      const retry = sc?.querySelector('button') ?? sc?.shadowRoot?.querySelector('button');
      return {
        calls: window.__fwOff.calls.length,
        live: chip?.dataset.live ?? '',
        hasRetry: Boolean(retry && /retry/i.test(retry.textContent ?? '')),
        title: sc?.getAttribute('title') ?? sc?.textContent ?? '',
      };
    `);
    assert.equal(emptyAudit.calls, 0);
    assert.equal(emptyAudit.live, 'false');
    assert.equal(emptyAudit.hasRetry, true, 'empty offline state card must offer Retry');
    assert.match(emptyAudit.title, /Offline/i);

    // 2. Live mount populates real partitioned imp-ui-v2 IDB (dashboard + health + triage) & opens ?focus=triage:bind-g10.
    await cdp!.send('Page.navigate', { url: `${baseUrl}/offline-harness?mode=live&inst=cdp-m32&view=flywheel&focus=triage:bind-g10` });
    await waitFor(cdp!, `Boolean(window.__fwOff?.ready && document.querySelector('imp-flywheel-view .fw-suite-row'))`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]'))`);
    await waitFor(cdp!, `window.__fwOff.readPageKeys().then((k) => k.length === 3)`);
    const seededKeys = await evalJs<{ dbName: string; keys: string[] }>(cdp!, `
      return { dbName: window.__fwOff.dbName, keys: await window.__fwOff.readPageKeys() };
    `);
    assert.equal(seededKeys.dbName, 'imp-ui-v2:cdp-m32:ph-cdp:default');
    assert.deepEqual(seededKeys.keys, [
      'snap:flywheel_dashboard',
      'snap:flywheel_health',
      'snap:flywheel_triage',
    ]);

    // 3. Full offline cold reload (new document, 0 in-memory cache, netBlocked=true) renders <= 100 ms.
    const postsBeforeOffline = sim.posts.length;
    // Other suites share the CPU and can only add time, so an over-budget reload is re-measured (at most 3 reloads);
    // a real slowdown fails every one.
    for (let attempt = 1; attempt <= 3; attempt += 1) {
      await cdp!.send('Page.navigate', { url: `${baseUrl}/offline-harness?mode=offline&inst=cdp-m32&view=flywheel&reload=${attempt}` });
      await waitFor(cdp!, `new URLSearchParams(location.search).get('reload') === '${attempt}' && window.__fwOff?.ready && window.__fwOff.hydrateMs !== null`);
      const ms = await evalJs<number>(cdp!, 'return window.__fwOff.hydrateMs;');
      if (ms <= 100) break;
      t.diagnostic(`offline cold reload attempt ${attempt} took ${ms.toFixed(1)}ms`);
    }
    const coldAudit = await evalJs<{
      hydrateMs: number;
      calls: number;
      stripText: string;
      stripTone: string;
      chipText: string;
      chipLive: string;
      chipTone: string;
      dotTone: string;
      disabledMap: Record<string, { disabled: boolean; reason: string }>;
      snoozeDisabled: boolean;
      rowCount: number;
    }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      const strip = v.querySelector('.fw-status-strip');
      const chip = v.querySelector('.fw-sync-chip');
      const dot = v.querySelector('.fw-verdict-dot');
      const probe = (sel) => {
        const b = v.querySelector(sel);
        return b ? { disabled: Boolean(b.disabled), reason: b.dataset.offlineReason || b.title || '' } : { disabled: false, reason: 'MISSING' };
      };
      const st = v.querySelector('[data-action="toggle-sources"]');
      if (st && st.getAttribute('aria-expanded') !== 'true') st.click();
      v.openDrawer({ kind: 'triage', id: 'bind-g10' }, null, { emit: false });
      const snooze = v.querySelector('button[data-triage-action="defer"]');
      return {
        hydrateMs: window.__fwOff.hydrateMs,
        calls: window.__fwOff.calls.length,
        stripText: strip?.textContent?.trim() ?? '',
        stripTone: strip?.dataset.tone ?? '',
        chipText: chip?.textContent?.trim() ?? '',
        chipLive: chip?.dataset.live ?? '',
        chipTone: chip?.dataset.tone ?? '',
        dotTone: dot?.dataset.tone ?? '',
        disabledMap: {
          accept: probe('button[data-triage-action="accept"]'),
          runHealth: probe('button[data-health-action="run-due"], button[data-health-action="run-all"]'),
        },
        snoozeDisabled: Boolean(snooze?.disabled),
        rowCount: v.querySelectorAll('.fw-suite-row').length,
      };
    `);
    t.diagnostic(`offline IDB cold-reload hydrateMs=${coldAudit.hydrateMs.toFixed(2)}ms`);
    assert.ok(coldAudit.hydrateMs <= 100, `offline cold reload took ${coldAudit.hydrateMs.toFixed(1)}ms (> 100ms)`);
    assert.equal(coldAudit.calls, 0, '0 network calls on offline cold reload');
    assert.ok(coldAudit.rowCount >= 3, 'cached attention rows rendered (no blank pane)');
    assert.match(coldAudit.stripText, /Offline · cached /);
    assert.equal(coldAudit.stripTone, 'warn');
    assert.match(coldAudit.chipText, /Offline · cached /);
    assert.equal(coldAudit.chipLive, 'false');
    assert.equal(coldAudit.chipTone, 'warn');
    assert.notEqual(coldAudit.dotTone, 'ok');
    for (const [name, info] of Object.entries(coldAudit.disabledMap)) {
      assert.equal(info.disabled, true, `${name} must be disabled offline (got ${JSON.stringify(info)})`);
      assert.equal(info.reason, 'Needs connection', `${name} must show Needs connection`);
    }
    assert.equal(coldAudit.snoozeDisabled, false, 'two-way Snooze stays enabled for offline queueing');

    // 4. Programmatic E_OFFLINE_ONE_WAY gating across every one-way/online_only action (0 leaked POSTs).
    const gateCodes = await evalJs<{ codes: Record<string, string>; noticeCode: string; calls: number }>(cdp!, `
      const { ctrl, fwMod } = window.__fwOff;
      const codes = {};
      const grab = async (k, fn) => {
        try { await fn(); codes[k] = 'ALLOWED'; }
        catch (e) { codes[k] = e?.code || String(e); }
      };
      for (const action of fwMod.FLYWHEEL_ONLINE_ONLY_CONTROL_ACTIONS) {
        await grab('control:' + action, () => ctrl.control({ action, task_id: 'task-6612', task_ids: ['task-6714'], lane: 'submit', suite_id: 'arch-old', dry_run: false, confirmed: true }));
      }
      await grab('triage:accept', () => ctrl.triage({ bindingId: 'bind-g10', action: 'accept', expectedRevision: 'rv-1' }));
      await grab('triage:reject_external', () => ctrl.triage({ bindingId: 'bind-g10', action: 'reject', expectedRevision: 'rv-1', executor: 'github:pr' }));
      await grab('health/run', () => ctrl.runHealth({ suiteId: 'arch-oss', force: true }));
      await grab('sync_dag_edges', () => ctrl.previewDagSync(['task-6714']));
      await grab('unbound_finding', () => ctrl.triageFinding({ kind: 'unbound', suiteId: 'arch-oss', fingerprints: ['fp-1'], action: 'defer' }));
      const notice = document.querySelector('imp-flywheel-view [data-error-code]');
      return { codes, noticeCode: notice?.dataset.errorCode ?? '', calls: window.__fwOff.calls.length };
    `);
    for (const [k, code] of Object.entries(gateCodes.codes)) {
      assert.equal(code, 'E_OFFLINE_ONE_WAY', `${k} must reject with E_OFFLINE_ONE_WAY`);
    }
    assert.equal(gateCodes.noticeCode, 'E_OFFLINE_ONE_WAY');
    assert.equal(gateCodes.calls, 0);
    assert.equal(sim.posts.length, postsBeforeOffline);

    // 4b. External triage Dismiss (inline + drawer) and direct accept conflict Confirm latest disable offline;
    // failed/unknown outbox entries render in the outbox banner with Dismiss.
    const extUi = await evalJs<{
      inlineExtDisabled: boolean;
      inlineExtReason: string;
      drawerExtDisabled: boolean;
      drawerExtReason: string;
      directAcceptDisabled: boolean;
      inlineLocalDisabled: boolean;
      hasUnknownCard: boolean;
      hasFailedCard: boolean;
    }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      v.openDrawer({ kind: 'triage', id: 'bind-g10' });
      v.setState({
        triageDetail: {
          bindingId: 'bind-g10',
          loading: false,
          error: null,
          title: 'External PR',
          body: null,
          sourceName: 'github',
          itemKind: 'pr',
          fileScopes: [],
          priority: 2,
          revisionFingerprint: 'rv-1',
          triageStatus: 'pending',
          decisionReason: null,
          deferredUntilMs: null,
          executorName: 'github:pr',
          externalExecutor: true,
          taskId: null,
          suiteId: 'arch-oss',
        },
        triageConflict: {
          bindingId: 'bind-g10',
          currentRevision: 'rv-2',
          title: 'bind-g10',
          retry: { bindingId: 'bind-g10', action: 'accept', expectedRevision: 'rv-1' },
        },
        queuedTriage: [
          { clientOpId: 'op-u', bindingId: 'bind-u', action: 'defer', expectedRevision: 'r1', status: 'unknown', createdAt: 1 },
          { clientOpId: 'op-f', bindingId: 'bind-f', action: 'reject', expectedRevision: 'r1', status: 'failed', errorMessage: 'mismatch', createdAt: 1 },
        ],
      });
      const drBtn = v.querySelector('button[data-triage-action="reject"]');
      const cfBtn = v.querySelector('button[data-triage-action="confirm-conflict"]');
      const hasUnknownCard = Boolean(v.querySelector('[data-outbox-status="unknown"] button[data-outbox-action="dismiss"]'));
      const hasFailedCard = Boolean(v.querySelector('[data-outbox-status="failed"] button[data-outbox-action="dismiss"]'));
      const snap = {
        drawerExtDisabled: Boolean(drBtn?.disabled),
        drawerExtReason: drBtn?.dataset.offlineReason ?? '',
        directAcceptDisabled: Boolean(cfBtn?.disabled),
        hasUnknownCard,
        hasFailedCard,
      };
      v.setState({ triageDetail: null, triageConflict: null, queuedTriage: [] });
      const drLocal = v.querySelector('button[data-triage-action="reject"]');
      const localDisabled = Boolean(drLocal?.disabled);
      v.closeDrawer();
      return { ...snap, localDisabled };
    `);
    assert.equal(extUi.drawerExtDisabled, true, 'external drawer Dismiss disabled offline');
    assert.equal(extUi.drawerExtReason, 'Needs connection');
    assert.equal(extUi.directAcceptDisabled, true, 'direct accept conflict Confirm latest disabled offline');
    assert.equal((extUi as unknown as { localDisabled: boolean }).localDisabled, false, 'local drawer Dismiss stays enabled offline');
    assert.equal(extUi.hasUnknownCard, true, 'unknown outbox entry surfaced with Dismiss');
    assert.equal(extUi.hasFailedCard, true, 'failed outbox entry surfaced with Dismiss');

    // 5. Reconnecting banner + still fail-closed.
    await evalJs(cdp!, `window.__fwOff.emitSync({ kind: 'status', state: 'reconnecting' });`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-status-strip[data-state="reconnecting"]:not([hidden])'))`);
    const reconnText = await evalJs<string>(cdp!, `return document.querySelector('.fw-status-strip').textContent ?? '';`);
    assert.match(reconnText, /Reconnecting/);
    await evalJs(cdp!, `window.__fwOff.emitSync({ kind: 'status', state: 'offline' });`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-status-strip[data-state="offline"]:not([hidden])'))`);

    // 6. Click two-way Snooze offline -> Queued offline chip + Undo toast -> click Undo cancels with 0 POSTs.
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-g10' }, null, { emit: false }); document.querySelector('button[data-triage-action="defer"]').click();`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-queued-chip')) && Boolean(document.querySelector('imp-toast[undo]'))`);
    const toastAudit = await evalJs<{ chipText: string; toastText: string; queuedCount: number; undoClicked: boolean }>(cdp!, `
      const chip = document.querySelector('.fw-queued-chip');
      const toastEl = [...document.querySelectorAll('imp-toast[undo]')].at(-1);
      const undoBtn = toastEl ? [...toastEl.querySelectorAll('button')].find((b) => !b.hidden && /undo/i.test(b.textContent ?? '')) : null;
      const out = {
        chipText: chip?.textContent?.trim() ?? '',
        toastText: toastEl?.textContent?.trim() ?? '',
        queuedCount: window.__fwOff.state.outbox.peek().filter((e) => e.status === 'queued').length,
        undoClicked: Boolean(undoBtn),
      };
      undoBtn?.click();
      return out;
    `);
    assert.equal(toastAudit.undoClicked, true, 'Undo button rendered on offline queued toast');
    assert.match(toastAudit.chipText, /Queued offline/);
    assert.match(toastAudit.toastText, /Queued offline/);
    assert.equal(toastAudit.queuedCount, 1);
    await waitFor(cdp!, `!document.querySelector('.fw-queued-chip') && window.__fwOff.state.outbox.peek().length === 0`);
    assert.equal(sim.posts.length, postsBeforeOffline);

    // 7. Queue defer (will 409) + reopen (will succeed), reconnect, inspect Needs review card & Confirm latest.
    await evalJs(cdp!, `
      await window.__fwOff.ctrl.triage({ bindingId: 'bind-g10', action: 'defer', expectedRevision: 'rv-1', untilMs: 1700086400000 });
      await window.__fwOff.ctrl.triage({ bindingId: 'bind-g10', action: 'defer', expectedRevision: 'rv-1', untilMs: 1700086400000 });
      await window.__fwOff.ctrl.triage({ bindingId: 'bind-snoozed', action: 'reopen', expectedRevision: 'rv-2' });
    `);
    assert.equal(sim.posts.length, postsBeforeOffline, '0 live POSTs before reconnect');
    const qLen = await evalJs<number>(cdp!, `return window.__fwOff.state.outbox.peek().length;`);
    assert.equal(qLen, 2, 'duplicate offline defer dedupes to 1 entry');

    sim.bindings.find((b) => b.binding_id === 'bind-g10')!.rev = 'rv-99';
    await evalJs(cdp!, `
      window.__fwOff.netBlocked = false;
      window.__fwOff.emitSync({ kind: 'hello', storeId: 'default', headSeq: 2 });
      window.__fwOff.emitSync({ kind: 'status', state: 'live' });
    `);
    await waitFor(
      cdp!,
      `Boolean(document.querySelector('button[data-conflict-action="apply-latest"]')) && Boolean(document.querySelector('button[data-conflict-action="take-server"]')) && window.__fwOff.state.outbox.peek().every((e) => e.action?.payload?.binding_id !== 'bind-snoozed' || e.status === 'acked')`,
    );
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-snoozed')!.status, 'pending');
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-g10')!.status, 'pending', '409 must not overwrite server state');
    // Click the inline row Confirm latest (not the banner button) and confirm the outbox conflict is resolved, not orphaned.
    await evalJs(cdp!, `document.querySelector('button[data-conflict-action="apply-latest"]').click();`);
    await waitFor(cdp!, `!document.querySelector('[data-outbox-conflict], button[data-conflict-action="apply-latest"], button[data-attention-action="confirm-conflict"]') && window.__fwOff.state.outbox.peek().every((e) => e.status === 'acked') && window.__fwOff.state.sync.peek().conflictCount === 0`);
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-g10')!.status, 'deferred');

    // 8. > 5m stale snapshot banner when live (wait for post-commit invalidation reload to settle first).
    await evalJs(cdp!, `await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled`);
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view').setState({ fetchedAtMs: Date.now() - 360_000, revalidating: false });`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-status-strip[data-state="stale"][data-tone="warn"]:not([hidden])'))`);

    // 9. Zone B ImpHost.lifecycle.onResume burst -> 1 coalesced If-None-Match dashboard + health 304.
    await new Promise((r) => setTimeout(r, 300));
    const getsBeforeResume = sim.gets.length;
    await evalJs(cdp!, `
      window.__fwOff.emitResume(8000);
      window.__fwOff.emitResume(8000);
      window.__fwOff.emitResume(8000);
    `);
    await new Promise((r) => setTimeout(r, 150));
    const resumeGets = sim.gets.slice(getsBeforeResume);
    assert.equal(resumeGets.length, 2, `expected 2 coalesced resume GETs, got ${JSON.stringify(resumeGets)}`);
    assert.ok(resumeGets.every((g) => g.ifNoneMatch !== null && g.status === 304), `expected 304 ETag hits: ${JSON.stringify(resumeGets)}`);

    // 10. Sign-out IDB wipe removes snapshots & queued outbox entries from real imp-ui-v2 IDB.
    await evalJs(cdp!, `
      window.__fwOff.netBlocked = true;
      window.__fwOff.emitSync({ kind: 'status', state: 'offline' });
    `);
    await waitFor(cdp!, `window.__fwOff.ctrl.getConnectionState() === 'offline'`);
    const beforePurge = await evalJs<{ pages: number; outbox: number }>(cdp!, `
      await window.__fwOff.ctrl.triage({ bindingId: 'bind-snoozed', action: 'reject', expectedRevision: 'rv-3' });
      const st = await window.__fwOff.storage.stats();
      return { pages: st.pages.count, outbox: st.outbox.count };
    `);
    assert.ok(beforePurge.pages >= 2, `expected cached pages before purge, got ${JSON.stringify(beforePurge)}`);
    assert.ok(beforePurge.outbox >= 1, `expected queued outbox before purge, got ${JSON.stringify(beforePurge)}`);
    const afterPurge = await evalJs<{ hasDb: boolean; outboxMem: number; hasOfflineCard: boolean }>(cdp!, `
      await window.__fwOff.ctrl.purgeOffline({ wipeState: true });
      const dbs = await indexedDB.databases();
      return {
        hasDb: dbs.some((d) => d.name === window.__fwOff.dbName),
        outboxMem: window.__fwOff.state.outbox.peek().length,
        hasOfflineCard: Boolean(document.querySelector('imp-flywheel-view imp-state-card[kind="offline"]')),
      };
    `);
    assert.equal(afterPurge.hasDb, false, 'imp-ui-v2 DB must be wiped on sign-out');
    assert.equal(afterPurge.outboxMem, 0);
    assert.equal(afterPurge.hasOfflineCard, true);

    // Cold reload after sign-out shows empty offline card (0 resurrected snapshots/outbox).
    await cdp!.send('Page.navigate', { url: `${baseUrl}/offline-harness?mode=offline&inst=cdp-m32` });
    await waitFor(cdp!, `Boolean(window.__fwOff?.ready && document.querySelector('imp-flywheel-view imp-state-card[kind="offline"]'))`);
    const postReloadStats = await evalJs<{ pages: number; outbox: number }>(cdp!, `
      const st = await window.__fwOff.storage.stats();
      return { pages: st.pages.count, outbox: st.outbox.count };
    `);
    assert.deepEqual(postReloadStats, { pages: 0, outbox: 0 });

    // 11. M3.3: <imp-flywheel-glance> sm/md × inline/glance × unlocked/locked + XSS + deep-link + asset fetch at 375×812.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    const glanceAudit = await evalJs<{
      specId: string;
      specStatus: number;
      lockedLeaks: string[];
      lockedRedactedCount: number;
      smItemCount: number;
      offlineDotTone: string;
      offlineStatusText: string;
      xssTriggered: boolean;
      injectedTags: number;
      clickedUrl: string;
      overflowLight: number;
      overflowDark: number;
    }>(cdp!, `
      const { fwMod, themeMod } = window.__fwOff;
      const specResp = await fetch('/plugin-assets/flywheel/0123456789abcdef/ui/glance.view.json');
      const specJson = await specResp.json();
      const dashResp = await fetch('/api/flywheel/dashboard?window=24h');
      const dash = await dashResp.json();
      const secretTitle = 'SECRET_TITLE_XYZ <img src=x onerror="window.__xss=1">';
      dash.verdict = { state: 'needs_you', severity: 'blocking', needs_you_count: 1, blocking_count: 1, auto_fixing_count: 0, headline: 'Blocked on SECRET_TITLE_XYZ' };
      dash.attention_items = [{
        subject: 'task-secret-42',
        kind: 'parked',
        severity: 'blocking',
        priority: 0,
        title: secretTitle,
        detail: 'SECRET_DETAIL_ABC',
        blocks_count: 2,
        age_ms: 5000,
        primary_action: 'unpark',
        task_id: 'task-secret-42',
      }];

      document.getElementById('app').hidden = true;
      const stage = document.getElementById('glance-stage');
      stage.hidden = false;
      stage.replaceChildren();
      let clickedUrl = '';
      const addCard = (id, data, opts) => {
        const el = document.createElement('imp-flywheel-glance');
        el.id = id;
        stage.append(el);
        el.setSummary(fwMod.projectFlywheelGlanceSummary(data, opts), {
          nowMs: 1700000120000,
          onNavigate: (u) => { clickedUrl = u; },
        });
        return el;
      };
      const smLocked = addCard('sm-locked', dash, { displayMode: 'glance', sizeSlot: 'sm', locked: true, connection: 'offline', cachedAtMs: 1700000000000 });
      const mdLocked = addCard('md-locked', dash, { displayMode: 'glance', sizeSlot: 'md', locked: true, connection: 'offline', cachedAtMs: 1700000000000 });
      const mdOpen = addCard('md-open', dash, { displayMode: 'inline', sizeSlot: 'md', locked: false, connection: 'live' });
      const healthyDash = { ...dash, verdict: { state: 'healthy', severity: 'ok', needs_you_count: 0, blocking_count: 0, auto_fixing_count: 0, headline: 'All clear' }, attention_items: [] };
      const smHealthyOff = addCard('sm-healthy-off', healthyDash, { displayMode: 'glance', sizeSlot: 'sm', locked: false, connection: 'offline', cachedAtMs: 1700000000000 });

      const lockedHtml = smLocked.outerHTML + mdLocked.outerHTML;
      const lockedLeaks = ['SECRET_TITLE_XYZ', 'SECRET_DETAIL_ABC', 'task-secret-42', 'onerror'].filter((s) => lockedHtml.includes(s));
      mdOpen.querySelector('a.fw-glance-item-title')?.click();

      themeMod.setTheme?.('light');
      const overflowLight = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);
      themeMod.setTheme?.('dark');
      const overflowDark = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);

      return {
        specId: specJson.id,
        specStatus: specResp.status,
        lockedLeaks,
        lockedRedactedCount: mdLocked.querySelectorAll('[data-privacy="redact_locked"][data-redacted="true"]').length,
        smItemCount: smLocked.querySelectorAll('.fw-glance-item').length,
        offlineDotTone: smHealthyOff.querySelector('.fw-verdict-dot')?.dataset.tone ?? '',
        offlineStatusText: smHealthyOff.querySelector('.fw-glance-status')?.textContent?.trim() ?? '',
        xssTriggered: Boolean(window.__xss),
        injectedTags: stage.querySelectorAll('img, script').length,
        clickedUrl,
        overflowLight,
        overflowDark,
      };
    `);
    assert.equal(glanceAudit.specStatus, 200);
    assert.equal(glanceAudit.specId, 'flywheel-dashboard-glance');
    assert.deepEqual(glanceAudit.lockedLeaks, []);
    assert.equal(glanceAudit.lockedRedactedCount, 1);
    assert.equal(glanceAudit.smItemCount, 0);
    assert.equal(glanceAudit.offlineDotTone, 'neutral');
    assert.equal(glanceAudit.offlineStatusText, 'Offline · cached 2m ago');
    assert.equal(glanceAudit.xssTriggered, false);
    assert.equal(glanceAudit.injectedTags, 0);
    assert.equal(glanceAudit.clickedUrl, '/?view=tasks&task=task-secret-42');
    assert.equal(glanceAudit.overflowLight, 0);
    assert.equal(glanceAudit.overflowDark, 0);

    const pageErrs = await evalJs<string[]>(cdp!, `return window.__fwErrs;`);
    assert.deepEqual(pageErrs, []);
    const isExpected409 = (msg: string) =>
      msg.includes('"source":"network"') &&
      msg.includes('409 (Conflict)') &&
      msg.includes('/api/flywheel/triage/bind-g10');
    assert.equal(cdp!.consoleErrors.filter(isExpected409).length, 1, 'expected exactly 1 intentional 409 network log');
    assert.deepEqual(cdp!.consoleErrors.filter((m) => !isExpected409(m)), []);
    cdp!.consoleErrors.length = 0;
  });

  it('delivers frame-0 peekPage zero-flash SWR, 120ms quiet cold skeleton, filtered-only Clear filter, 0 dup GETs & CLS <= 0.01 at 1440/443/375', async () => {
    const readFwCls = async () =>
      evalJs<{ cls: number; rawCls: number; overflow: number; scrollOverflow: number; sources: string[] }>(cdp!, `
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const entries = (window.__fwShifts || []).filter((e) => e.sources.some((s) => s.inFw));
        const cls = entries.filter((e) => !e.hadRecentInput).reduce((a, e) => a + e.value, 0);
        const rawCls = entries.reduce((a, e) => a + e.value, 0);
        const sc = document.querySelector('imp-flywheel-view .fw-scroll');
        return {
          cls: Number(cls.toFixed(5)),
          rawCls: Number(rawCls.toFixed(5)),
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          scrollOverflow: sc ? sc.scrollWidth - sc.clientWidth : 0,
          sources: entries.flatMap((e) => e.sources.filter((s) => s.inFw).map((s) => s.label + ':' + e.value.toFixed(5))),
        };
      `);

    const receipts: Record<string, unknown> = {};
    cdp!.consoleErrors.length = 0;

    // 1. Cold uncached 0-120ms quiet -> delayed skeleton -> hydrated content, plus 0 dup GETs on boot.
    resetNet();
    sim = createSim('needs_you');
    dashDelayMs = 260;
    healthDelayMs = 260;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view'))`);
    const quietSnap = await evalJs<{ loadState: string; skels: number; cards: number; clearBtns: number }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      return {
        loadState: v.dataset.loadState ?? '',
        skels: v.querySelectorAll('imp-skeleton').length,
        cards: v.querySelectorAll('imp-state-card').length,
        clearBtns: v.querySelectorAll('[data-action="clear-filter"]').length,
      };
    `);
    assert.deepEqual(quietSnap, { loadState: 'quiet', skels: 0, cards: 0, clearBtns: 0 }, 'cold 0-120ms window stays quiet with zero skeleton/empty/Clear filter');
    await waitFor(cdp!, `document.querySelector('imp-flywheel-view')?.dataset.loadState === 'skeleton'`, 1_000);
    const skelSnap = await evalJs<{ skels: number; cards: number; clearBtns: number }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      return {
        skels: v.querySelectorAll('imp-skeleton').length,
        cards: v.querySelectorAll('imp-state-card').length,
        clearBtns: v.querySelectorAll('[data-action="clear-filter"]').length,
      };
    `);
    assert.ok(skelSnap.skels > 0, 'delayed skeleton renders after 120ms');
    assert.equal(skelSnap.cards, 0, 'never flashes empty state card during cold load');
    assert.equal(skelSnap.clearBtns, 0);
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length === 5`);
    const coldDashGets = fwGets.filter((g) => g.url.startsWith('/api/flywheel/dashboard')).length;
    const coldHealthGets = fwGets.filter((g) => g.url.startsWith('/api/flywheel/health')).length;
    assert.equal(coldDashGets, 1, '0 duplicate dashboard GETs on cold boot');
    assert.equal(coldHealthGets, 1, '0 duplicate health GETs on cold boot');

    // 2. Warm frame-0 peekPage SWR (0 flashes, ETag/304, 0 dup GETs) + staggered cold CLS + SWR/banner/offline CLS across 1440/443/375.
    for (const [w, h, mobile] of [
      [1440, 900, false],
      [443, 862, true],
      [375, 812, true],
    ] as const) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });

      // 2a. Staggered cold mount (dashboard fast, health +180ms with retired suite disclosure) in clear & needs_you.
      const coldClsByMode: Record<string, number> = {};
      for (const mode of ['clear', 'needs_you'] as const) {
        resetNet();
        sim = createSim(mode);
        dashDelayMs = 20;
        healthDelayMs = 180;
        await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
        const expectedSuites = mobile ? (mode === 'clear' ? 0 : 3) : 5;
        const expectedPassing = mobile
          ? (mode === 'clear' ? 'All 5 suites passing' : 'Passing suites (2)')
          : '';
        await waitFor(
          cdp!,
          `(() => {
            const v = document.querySelector('imp-flywheel-view');
            if (!v || v.querySelectorAll('.fw-suite-row').length !== ${expectedSuites}) return false;
            const pb = v.querySelector('[data-health-action="toggle-passing"]');
            const pt = pb && !pb.hidden && !pb.parentElement?.hidden ? (pb.textContent?.trim() ?? '') : '';
            return pt === ${JSON.stringify(expectedPassing)};
          })()`,
        );
        await new Promise((r) => setTimeout(r, 80));
        const m = await readFwCls();
        assert.ok(m.rawCls <= 0.01, `cold ${mode} CLS <= 0.01 at ${w}x${h}, got ${m.rawCls} (${m.sources.join(', ')})`);
        assert.equal(m.overflow, 0, `0px doc overflow at ${w}x${h} ${mode}`);
        assert.equal(m.scrollOverflow, 0, `0px scroll overflow at ${w}x${h} ${mode}`);
        coldClsByMode[mode] = m.rawCls;
      }

      // 2b. Warm peekPage open from /?view=tasks -> frame-0 paint, 0 flashes, ETag/304, 0 dup GETs, then fresh SWR + notice/healthError/offline.
      resetNet();
      sim = createSim('needs_you');
      dashEtag = '"fw-d-1"';
      healthEtag = '"fw-h-1"';
      dashDelayMs = 180;
      healthDelayMs = 180;
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=tasks` });
      await waitFor(cdp!, `Boolean(window.__fwCdp?.mounted?.params?.peek?.().view === 'tasks' && window.__fwCdp?.mounted?.offlineCache && !customElements.get('imp-flywheel-view') && !document.querySelector('imp-flywheel-view') && document.querySelector('#pane-tasks .imp-tasks-shell'))`);

      const seedDash = buildDashboard(sim, '24h', 'all', 'all');
      const seedHealth = buildHealth(sim);
      await evalJs(cdp!, `
        const oc = window.__fwCdp.mounted.offlineCache;
        const part = oc.partition;
        const tz = -new Date().getTimezoneOffset();
        const url = '/api/flywheel/dashboard?window=24h&tz_offset_min=' + tz;
        const now = Date.now();
        await oc.putPage({
          key: 'snap:flywheel_dashboard',
          scopeKey: 'snap',
          kind: 'snap',
          payload: {
            v: 1,
            instanceId: part.instanceId,
            principalHash: part.principalHash,
            storeId: part.storeId,
            entries: { [url]: { etag: '"fw-d-1"', fetchedAtMs: now, data: ${JSON.stringify(seedDash)} } },
          },
        });
        await oc.putPage({
          key: 'snap:flywheel_health',
          scopeKey: 'snap',
          kind: 'snap',
          payload: {
            v: 1,
            instanceId: part.instanceId,
            principalHash: part.principalHash,
            storeId: part.storeId,
            etag: '"fw-h-1"',
            fetchedAtMs: now,
            data: ${JSON.stringify(seedHealth)},
          },
        });
      `);
      fwGets = [];
      const warmOpen = await evalJs<{
        frame0LoadState: string;
        frame0Suites: number;
        frame0Passing: string;
        frame0Attention: number;
        frame0Skels: number;
        frame0Cards: number;
        flashes: number;
        syncText: string;
      }>(cdp!, `
        window.__fwShifts.length = 0;
        let flashes = 0;
        const scan = () => {
          const v = document.querySelector('imp-flywheel-view');
          if (!v) return;
          if (v.querySelector('imp-skeleton, imp-state-card') || v.dataset.loadState !== 'content') flashes += 1;
        };
        const mo = new MutationObserver(scan);
        mo.observe(document.getElementById('app'), { childList: true, subtree: true, attributes: true, attributeFilter: ['data-load-state'] });
        await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'flywheel' });
        const mountDl = Date.now() + 4000;
        while (!document.querySelector('imp-flywheel-view') && Date.now() < mountDl) {
          await new Promise((r) => requestAnimationFrame(r));
        }
        const v = document.querySelector('imp-flywheel-view');
        const pb = v?.querySelector('[data-health-action="toggle-passing"]');
        const frame0 = {
          frame0LoadState: v?.dataset.loadState ?? '',
          frame0Suites: v?.querySelectorAll('.fw-suite-row').length ?? 0,
          frame0Passing: pb && !pb.hidden && !pb.parentElement?.hidden ? (pb.textContent?.trim() ?? '') : '',
          frame0Attention: v?.querySelectorAll('.fw-attention-row').length ?? 0,
          frame0Skels: v?.querySelectorAll('imp-skeleton').length ?? 0,
          frame0Cards: v?.querySelectorAll('imp-state-card').length ?? 0,
        };
        // Rapid view toggle while revalidation is in flight must not emit duplicate GETs or flash.
        await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'tasks', tab: 'explore' });
        await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'flywheel' });
        const deadline = Date.now() + 4000;
        while (Date.now() < deadline && v?.querySelector('.fw-sync-chip')?.textContent !== 'Live') {
          await new Promise((r) => setTimeout(r, 20));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        mo.disconnect();
        return { ...frame0, flashes, syncText: v?.querySelector('.fw-sync-chip')?.textContent ?? '' };
      `);
      assert.equal(warmOpen.frame0LoadState, 'content', `frame-0 content at ${w}x${h}`);
      assert.equal(warmOpen.frame0Suites, mobile ? 3 : 5, `frame-0 health suites at ${w}x${h}`);
      assert.equal(warmOpen.frame0Passing, mobile ? 'Passing suites (2)' : '', `frame-0 folded passing suites at ${w}x${h}`);
      assert.equal(warmOpen.frame0Attention, 0, `S5b: zero attention rows at ${w}x${h}`);
      assert.equal(warmOpen.frame0Skels, 0);
      assert.equal(warmOpen.frame0Cards, 0);
      assert.equal(warmOpen.flashes, 0, `0 warm flashes at ${w}x${h}`);
      assert.equal(warmOpen.syncText, 'Live');

      const warmDash = fwGets.filter((g) => g.url.startsWith('/api/flywheel/dashboard'));
      const warmHealth = fwGets.filter((g) => g.url.startsWith('/api/flywheel/health'));
      assert.equal(warmDash.length, 1, `0 dup dashboard GETs on warm open at ${w}x${h}`);
      assert.equal(warmHealth.length, 1, `0 dup health GETs on warm open at ${w}x${h}`);
      assert.equal(warmDash[0]!.inm, '"fw-d-1"');
      assert.equal(warmDash[0]!.status, 304);
      assert.equal(warmHealth[0]!.inm, '"fw-h-1"');
      assert.equal(warmHealth[0]!.status, 304);
      const warmCls = await readFwCls();
      assert.ok(warmCls.rawCls <= 0.01, `warm open CLS <= 0.01 at ${w}x${h}, got ${warmCls.rawCls} (${warmCls.sources.join(', ')})`);

      // 2c. Cached-to-fresh SWR reconciliation + banner/healthError/offline arrival & dismiss.
      dashEtag = '"fw-d-2"';
      dashRevOverride = 519;
      dashDelayMs = 20;
      healthDelayMs = 20;
      const expectedRev = mobile ? '@519' : 'Live @519';
      const updateState = await evalJs<{
        revText: string;
        statusShown: boolean;
        statusDismissOk: boolean;
        statusHiddenAfterDismiss: boolean;
      }>(cdp!, `
        window.__fwShifts.length = 0;
        const v = document.querySelector('imp-flywheel-view');
        v.querySelector('[data-action="refresh"]').click();
        const deadline = Date.now() + 4000;
        while (Date.now() < deadline && v.querySelector('.fw-rev-pill')?.textContent !== ${JSON.stringify(expectedRev)}) {
          await new Promise((r) => setTimeout(r, 20));
        }
        const revText = v.querySelector('.fw-rev-pill')?.textContent ?? '';
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        v.setState({ error: 'Transient 503', healthError: 'Health probe timeout' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        v.setState({ offline: true, fetchedAtMs: Date.now() - 120000 });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const strip = v.querySelector('.fw-status-strip');
        const statusShown = Boolean(strip && !strip.hidden);
        const sDismiss = v.querySelector('[data-action="dismiss-status"]');
        const sdr = sDismiss?.getBoundingClientRect();
        const statusDismissOk = Boolean(sdr && sdr.width >= 43.5 && sdr.height >= 43.5);
        sDismiss?.click();
        const statusHiddenAfterDismiss = Boolean(strip?.hidden);
        v.querySelector('[data-action="dismiss-notice"]')?.click();
        v.querySelector('[data-health-action="dismiss-error"]')?.click();
        v.setState({ error: null, healthError: null, offline: false, fetchedAtMs: Date.now() });
        return { revText, statusShown, statusDismissOk, statusHiddenAfterDismiss };
      `);
      assert.equal(updateState.revText, expectedRev, `SWR refreshed rev pill at ${w}x${h}`);
      if (mobile) {
        assert.equal(updateState.statusShown, true, `mobile offline status strip shown at ${w}x${h}`);
        assert.equal(updateState.statusDismissOk, true, `mobile status dismiss >= 44x44px at ${w}x${h}`);
        assert.equal(updateState.statusHiddenAfterDismiss, true, `mobile status strip dismissible at ${w}x${h}`);
      }
      await new Promise((r) => setTimeout(r, 60));
      const updateCls = await readFwCls();
      assert.ok(updateCls.rawCls <= 0.01, `SWR/banner/offline CLS <= 0.01 at ${w}x${h}, got ${updateCls.rawCls} (${updateCls.sources.join(', ')})`);
      assert.equal(updateCls.overflow, 0);
      assert.equal(updateCls.scrollOverflow, 0);

      receipts[`${w}x${h}`] = {
        coldClearCls: coldClsByMode['clear'],
        coldNeedsCls: coldClsByMode['needs_you'],
        warmCls: warmCls.rawCls,
        updateCls: updateCls.rawCls,
        warmFlashes: warmOpen.flashes,
        warmDashGets: warmDash.length,
        warmHealthGets: warmHealth.length,
        overflow: updateCls.overflow,
      };
    }

    // 3. 4-way empty states: Clear filter gated strictly on active non-empty filter (items, health, root) + signOut wipe.
    resetNet();
    sim = createSim('clear');
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length === 5`);

    const emptyAudit = await evalJs<Record<string, unknown>>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      const inspect = (sel) => {
        const sc = v.querySelector(sel + ' imp-state-card');
        return {
          kind: sc?.dataset.kind ?? null,
          filtered: sc?.dataset.filtered ?? null,
          clearBtn: Boolean(sc?.querySelector('[data-action="clear-filter"]')),
        };
      };
      // Sources: filtered empty (non-matching search) vs unfiltered empty (0 sources/executors).
      v.querySelector('[data-action="toggle-sources"]').click();
      v.focusInlineSearch();
      const sInp = v.querySelector('input[data-fw-search="true"]');
      sInp.value = 'zzz-no-match';
      sInp.dispatchEvent(new Event('input', { bubbles: true }));
      const sourcesFiltered = inspect('[data-band="sources"]');
      v.querySelector('[data-band="sources"] [data-action="clear-filter"]').click();
      const sourcesAfterClear = v.querySelectorAll('[data-band="sources"] .fw-stack-row').length;
      const origData = v._data;
      v.setState({ data: { ...origData, sources: [], executors: [], configured_sources: [], configured_executors: [] } });
      const sourcesUnfiltered = inspect('[data-band="sources"]');
      v.setState({ data: origData });

      // Health: filtered empty (Needs Triage has 0 suites in clear scenario).
      v.querySelector('[data-health-filter="needs_triage"]').click();
      const healthFiltered = inspect('[data-band="health"]');
      v.querySelector('[data-health-action="clear-filter"]').click();
      const healthAfterClear = v.querySelectorAll('.fw-suite-row').length;
      // Health: unfiltered empty (enabled: true, 0 suites).
      v.setState({ health: { enabled: true, now_ms: Date.now(), ratchet_warn_pct: 80, open_triage_count: 0, suites: [] } });
      const healthUnfiltered = inspect('[data-band="health"]');

      // Root: unfiltered empty vs filtered empty, plus stale DOM rows purged.
      v.setState({ data: null, loading: false, loadingVisible: false, error: null, executor: 'all', source: 'all' });
      const rootUnfiltered = inspect('.fw-state-wrap');
      const staleRowsAfterNull = v.querySelectorAll('.fw-stack-row, .fw-suite-row, .fw-attention-row').length;
      v.setState({ executor: 'swarm' });
      const rootFiltered = inspect('.fw-state-wrap');

      // Sign-out wipes offlineCache L1 snapshot.
      const oc = window.__fwCdp.mounted.offlineCache;
      await window.__fwCdp.mounted.signOut({ navigate: false });
      const peekAfterSignOut = oc.peekPage('snap:flywheel_dashboard');

      return {
        sourcesUnfiltered,
        sourcesFiltered,
        sourcesAfterClear,
        healthFiltered,
        healthAfterClear,
        healthUnfiltered,
        rootUnfiltered,
        staleRowsAfterNull,
        rootFiltered,
        peekAfterSignOut,
      };
    `);
    assert.deepEqual(emptyAudit['sourcesUnfiltered'], { kind: 'empty', filtered: 'false', clearBtn: false });
    assert.deepEqual(emptyAudit['sourcesFiltered'], { kind: 'empty', filtered: 'true', clearBtn: true });
    assert.equal(emptyAudit['sourcesAfterClear'], 4);
    assert.deepEqual(emptyAudit['healthFiltered'], { kind: 'empty', filtered: 'true', clearBtn: true });
    assert.equal(emptyAudit['healthAfterClear'], 5);
    assert.deepEqual(emptyAudit['healthUnfiltered'], { kind: 'empty', filtered: 'false', clearBtn: false });
    assert.deepEqual(emptyAudit['rootUnfiltered'], { kind: 'empty', filtered: 'false', clearBtn: false });
    assert.equal(emptyAudit['staleRowsAfterNull'], 0);
    assert.deepEqual(emptyAudit['rootFiltered'], { kind: 'empty', filtered: 'true', clearBtn: true });
    assert.equal(emptyAudit['peekAfterSignOut'], null);

    console.log('S4A_CDP_RECEIPTS', JSON.stringify(receipts));
    assert.deepEqual(cdp!.consoleErrors, []);
    resetNet();
  });

  it('omits Controls button and keeps direct Filters, Refresh, Run Due, resolved triage (K>0 & K==0), ? commands & focus restore', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    const waitUntil = async (pred: () => boolean, label: string) => {
      const deadline = Date.now() + 4_000;
      while (!pred()) {
        if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
        await new Promise((r) => setTimeout(r, 20));
      }
    };
    const dashGetCount = () => fwGets.filter((g) => g.url.startsWith('/api/flywheel/dashboard')).length;

    const auditHeader = async (mobile: boolean) =>
      evalJs<{
        controlsCount: number;
        legacyCount: number;
        filtersVisible: boolean;
        refreshVisible: boolean;
        singleRow: boolean;
        band0Height: number;
        docOv: number;
        scOv: number;
        b0Ov: number;
        b0StartOv: number;
        undersized: string[];
        overlaps: string[];
        clippedBtns: string[];
        lowContrast: string[];
        sheetDirectChild: boolean;
        filterLabel: string;
        filterAria: string;
        filterActive: string;
        searchVisible: boolean;
      }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const sc = v.querySelector('.fw-scroll');
        const b0 = v.querySelector('.fw-band0');
        const b0Start = b0.querySelector('.fw-band0-start');
        const b0End = b0.querySelector('.fw-band0-end');
        const sh = v.querySelector('imp-sheet');
        const fb = b0End.querySelector('button[data-action="filters"]');
        const rb = b0End.querySelector('button[data-action="refresh"]');
        const chip = b0End.querySelector('button[data-action="clear-search-filter"]');
        const vis = (e) => {
          if (!e) return false;
          const r = e.getBoundingClientRect();
          return r.width > 0 && r.height > 0 && getComputedStyle(e).visibility !== 'hidden';
        };
        const sr = b0Start.getBoundingClientRect();
        const er = b0End.getBoundingClientRect();
        const br = b0.getBoundingClientRect();
        const rtl = getComputedStyle(b0).direction === 'rtl';
        const separated = rtl ? er.right <= sr.left + 1 : sr.right <= er.left + 1;
        const btns = [...b0.querySelectorAll('button')].filter(vis);
        const undersized = [];
        const clippedBtns = [];
        const overlaps = [];
        for (const b of btns) {
          const r = b.getBoundingClientRect();
          const id = b.dataset.action || b.dataset.kpiExplain || b.dataset.window || b.className;
          if (${mobile} && (r.width < 43.5 || r.height < 43.5)) {
            undersized.push(id + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
          if (r.left < br.left - 1 || r.right > br.right + 1 || b.scrollWidth > b.clientWidth + 1) {
            clippedBtns.push(id + ':' + Math.round(r.left) + '..' + Math.round(r.right) + '/sw' + b.scrollWidth + '>' + b.clientWidth);
          }
        }
        for (let i = 0; i < btns.length; i++) {
          for (let j = i + 1; j < btns.length; j++) {
            const a = btns[i].getBoundingClientRect();
            const c = btns[j].getBoundingClientRect();
            if (Math.min(a.right, c.right) - Math.max(a.left, c.left) > 0.5 && Math.min(a.bottom, c.bottom) - Math.max(a.top, c.top) > 0.5) {
              overlaps.push((btns[i].dataset.action || btns[i].className) + '/' + (btns[j].dataset.action || btns[j].className));
            }
          }
        }
        const cvs = document.createElement('canvas');
        cvs.width = 1; cvs.height = 1;
        const ctx = cvs.getContext('2d', { willReadFrequently: true });
        const parseRgb = (s) => {
          if (!s || s === 'transparent') return null;
          ctx.clearRect(0, 0, 1, 1);
          ctx.fillStyle = s;
          ctx.fillRect(0, 0, 1, 1);
          const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
          return a === 0 ? null : { r, g, b, a: a / 255 };
        };
        const lum = ({ r, g, b }) => {
          const f = (c) => { const x = c / 255; return x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4); };
          return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
        };
        const effBg = (el) => {
          for (let cur = el; cur; cur = cur.parentElement) {
            const c = parseRgb(getComputedStyle(cur).backgroundColor);
            if (c && c.a >= 0.95) return c;
          }
          return { r: 255, g: 255, b: 255, a: 1 };
        };
        const lowContrast = [];
        for (const el of [fb, rb, chip].filter((e) => vis(e) && !e.disabled)) {
          const fg = parseRgb(getComputedStyle(el).color);
          if (!fg) continue;
          const [l1, l2] = [lum(fg), lum(effBg(el))].sort((a, b) => b - a);
          const cr = (l1 + 0.05) / (l2 + 0.05);
          if (cr < 4.5) lowContrast.push((el.dataset.action || el.className) + ':' + cr.toFixed(2));
        }
        return {
          controlsCount: v.querySelectorAll('button[data-action="controls"]').length,
          legacyCount: v.querySelectorAll('[data-pop-kind="controls"], [data-sheet-aux="controls"], [data-control-cmd], .fw-ctrl-stack').length,
          filtersVisible: vis(fb),
          refreshVisible: vis(rb) || !document.querySelector('[data-action="refresh-flywheel"]'),
          singleRow: Math.abs((sr.top + sr.height / 2) - (er.top + er.height / 2)) <= 6 && separated,
          band0Height: Math.round(br.height),
          docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          scOv: Math.max(0, sc.scrollWidth - sc.clientWidth),
          b0Ov: Math.max(0, b0.scrollWidth - b0.clientWidth),
          b0StartOv: Math.max(0, b0Start.scrollWidth - b0Start.clientWidth),
          undersized,
          overlaps,
          clippedBtns,
          lowContrast,
          sheetDirectChild: sh?.parentElement === v && !sh?.closest('.fw-scroll'),
          filterLabel: fb?.textContent?.trim() ?? '',
          filterAria: fb?.getAttribute('aria-label') ?? '',
          filterActive: fb?.dataset.active ?? '',
          searchVisible: vis(chip),
        };
      `);

    const auditFiltersOverlay = async (rootSel: string, mobile: boolean) =>
      evalJs<{
        expanded: string;
        facets: string[];
        overflow: number;
        bodyOverflow: number;
        inViewport: boolean;
        undersized: string[];
        tightGaps: string[];
        clippedBtns: string[];
      }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const root = document.querySelector(${JSON.stringify(rootSel)});
        const body = root.querySelector('.fw-drawer-body, .fw-popover-body') ?? root;
        const undersized = [];
        const clippedBtns = [];
        for (const b of root.querySelectorAll('button, a[href], input, select')) {
          const r = b.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          if (${mobile} && (r.width < 43.5 || r.height < 43.5)) {
            undersized.push((b.textContent?.trim() || b.className) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
          if (b.scrollWidth > b.clientWidth + 1) {
            clippedBtns.push((b.textContent?.trim() || b.className) + ':' + b.scrollWidth + '>' + b.clientWidth);
          }
        }
        const tightGaps = [];
        if (${mobile}) {
          for (const row of body.querySelectorAll('.fw-facet-chips')) {
            const btns = [...row.querySelectorAll('button')].filter((b) => b.getBoundingClientRect().width > 0);
            for (let i = 0; i < btns.length; i++) {
              for (let j = i + 1; j < btns.length; j++) {
                const a = btns[i].getBoundingClientRect();
                const c = btns[j].getBoundingClientRect();
                const gap = Math.max(0, c.left - a.right, a.left - c.right, c.top - a.bottom, a.top - c.bottom);
                if (gap < 7.5) tightGaps.push((btns[i].textContent?.trim() ?? '') + '/' + (btns[j].textContent?.trim() ?? '') + ':' + gap.toFixed(1));
              }
            }
          }
        }
        const rr = root.getBoundingClientRect();
        return {
          expanded: v.querySelector('button[data-action="filters"]')?.getAttribute('aria-expanded') ?? '',
          facets: [...body.querySelectorAll('.fw-facet-label')].map((l) => l.textContent?.trim() ?? ''),
          overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          bodyOverflow: Math.max(0, body.scrollWidth - body.clientWidth),
          inViewport: rr.left >= -1 && rr.right <= window.innerWidth + 1 && rr.top >= -1 && rr.bottom <= window.innerHeight + 1,
          undersized,
          tightGaps,
          clippedBtns,
        };
      `);

    try {
      // 1. Header parity across 443x862, 375x812, 1024x768, 1440x900 (incl. terminal-one-dark,
      //    10-digit rev, LTR/RTL, active filter count (2) + long search clear chip, and CLS <= 0.01).
      dashRevOverride = 1_000_000_512;
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-suite-row')) && document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled === false`);
      await evalJs(cdp!, `
        window.__fwCdp.themeMod.setTheme({ theme: 'terminal-one-dark' }, { persist: false });
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await saveShot(cdp!, 'flywheel_no_controls_443x862_one_dark');

      for (const [w, h, mobile] of [
        [443, 862, true],
        [375, 812, true],
        [1024, 768, false],
        [1440, 900, false],
      ] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: mobile ? 2 : 1, mobile });
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const crowded of [false, true] as const) {
            await evalJs(cdp!, `
              document.documentElement.dir = '${dir}';
              window.dispatchEvent(new Event('resize'));
              await new Promise((r) => requestAnimationFrame(r));
              const v = document.querySelector('imp-flywheel-view');
              v.setState({ executor: ${crowded ? "'swarm'" : "'all'"}, source: ${crowded ? "'health'" : "'all'"} });
              if (${crowded}) {
                v.focusInlineSearch();
                const inp = v.querySelector('input[data-fw-search="true"]');
                inp.value = 'runtime-efficiency-timeout-check';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
                v.closeFilters();
                if (v.sheetOpen) v.closeDrawer({ emit: false, restoreFocus: false });
              } else {
                v.querySelector('button[data-action="clear-search-filter"]')?.click();
              }
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            `);
            const tag = `${w}x${h}/${dir}/${crowded ? 'crowded' : 'idle'}`;
            const ha = await auditHeader(mobile);
            assert.equal(ha.controlsCount, 0, `${tag}: zero Controls button`);
            assert.equal(ha.legacyCount, 0, `${tag}: zero legacy Controls overlay DOM`);
            assert.equal(ha.filtersVisible, true, `${tag}: Filters visible`);
            assert.equal(ha.refreshVisible, false, `${tag}: Refresh lives in the top bar only`);
            assert.equal(ha.singleRow, true, `${tag}: single-row Band 0`);
            if (mobile) {
              assert.ok(ha.band0Height >= 48 && ha.band0Height <= 60, `${tag}: compact mobile Band 0 height=${ha.band0Height}`);
              assert.deepEqual(ha.undersized, [], `${tag}: >=44x44px hit boxes`);
            }
            assert.equal(ha.docOv, 0, `${tag}: 0px doc overflow`);
            assert.equal(ha.scOv, 0, `${tag}: 0px scroll overflow`);
            assert.equal(ha.b0Ov, 0, `${tag}: 0px band0 overflow`);
            assert.equal(ha.b0StartOv, 0, `${tag}: 0px band0-start overflow`);
            assert.deepEqual(ha.overlaps, [], `${tag}: zero overlapping header buttons`);
            assert.deepEqual(ha.clippedBtns, [], `${tag}: zero clipped header buttons`);
            assert.deepEqual(ha.lowContrast, [], `${tag}: WCAG AA header contrast`);
            assert.equal(ha.sheetDirectChild, true, `${tag}: imp-sheet stays outside .fw-scroll`);
            assert.equal(ha.searchVisible, crowded, `${tag}: search clear chip visibility`);
            assert.equal(ha.filterActive, crowded ? 'true' : '', `${tag}: active filter indicator`);
            assert.equal(ha.filterAria, crowded ? 'Filters (2)' : 'Filters', `${tag}: Filters aria-label`);
            assert.equal(ha.filterLabel, crowded ? (mobile ? '2' : 'Filters (2)') : (mobile ? '' : 'Filters'), `${tag}: Filters visible text`);
            if (w === 443 && dir === 'ltr' && crowded) await saveShot(cdp!, 'flywheel_no_controls_443x862_active');
            if (w === 375 && dir === 'ltr' && !crowded) await saveShot(cdp!, 'flywheel_no_controls_375x812_idle');
            if (w === 375 && dir === 'ltr' && crowded) await saveShot(cdp!, 'flywheel_no_controls_375x812_active');
            if (w === 1440 && dir === 'ltr' && !crowded) await saveShot(cdp!, 'flywheel_no_controls_1440x900_dark');
          }
        }
      }
      // Also confirm 320x568 crowded has 0px document/scroll/band0 overflow.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 320, height: 568, deviceScaleFactor: 2, mobile: true });
      await evalJs(cdp!, `
        document.documentElement.dir = 'ltr';
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const h320 = await auditHeader(true);
      assert.equal(h320.docOv, 0, '320x568 crowded doc overflow');
      assert.equal(h320.scOv, 0, '320x568 crowded scroll overflow');
      assert.equal(h320.b0Ov, 0, '320x568 crowded band0 overflow');
      assert.deepEqual(h320.undersized, [], '320x568 crowded >=44x44px hit boxes');
      // Clear search chip & filters back to idle at 443x862.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await evalJs(cdp!, `
        window.dispatchEvent(new Event('resize'));
        const v = document.querySelector('imp-flywheel-view');
        v.querySelector('button[data-action="clear-search-filter"]').click();
        v.setState({ executor: 'all', source: 'all' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);

      // 2. Mobile 443x862 Filters <imp-sheet>: facets, active count, DOM/focus stability, reset, Escape focus restore.
      await evalJs(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const sc = v.querySelector('.fw-scroll');
        if (sc) sc.scrollTop = 60;
        v.querySelector('button[data-action="filters"]').click();
      `);
      await waitFor(
        cdp!,
        `(() => { const s = document.querySelector('imp-flywheel-view imp-sheet[open][data-sheet-aux="filters"]'); return s?.dataset.state === 'open'; })()`,
      );
      await new Promise((r) => setTimeout(r, 220));
      const mSheet = await auditFiltersOverlay('imp-flywheel-view imp-sheet[open]', true);
      assert.equal(mSheet.expanded, 'true');
      assert.deepEqual(mSheet.facets, ['Executor', 'Source']);
      assert.equal(mSheet.overflow, 0);
      assert.equal(mSheet.bodyOverflow, 0);
      assert.deepEqual(mSheet.undersized, []);
      assert.deepEqual(mSheet.tightGaps, []);
      assert.deepEqual(mSheet.clippedBtns, []);
      await saveShot(cdp!, 'flywheel_no_controls_443x862_filters_sheet');

      const sameFacetNode = await evalJs<boolean>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const btn = v.querySelector('imp-sheet[open] button[data-facet-slot="facet:executor:swarm"]');
        btn.focus();
        v.setState({ healthDetailLoading: true });
        v.setState({ healthDetailLoading: false });
        return v.querySelector('imp-sheet[open] button[data-facet-slot="facet:executor:swarm"]') === btn && document.activeElement === btn;
      `);
      assert.equal(sameFacetNode, true, 'unrelated state updates keep Filters sheet DOM & focus intact');

      await evalJs(cdp!, `
        const b = document.querySelector('imp-sheet[open] button[data-facet-slot="facet:executor:swarm"]');
        b.focus();
        b.click();
      `);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="filters"]')?.getAttribute('aria-label') === 'Filters (1)'`);
      assert.equal(
        await evalJs<string>(cdp!, `return document.activeElement?.dataset?.facetSlot ?? '';`),
        'facet:executor:swarm',
        'selecting executor facet keeps focus on the chip',
      );
      await evalJs(cdp!, `
        const b = document.querySelector('imp-sheet[open] button[data-facet-slot="facet:source:health"]');
        b.focus();
        b.click();
      `);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="filters"]')?.getAttribute('aria-label') === 'Filters (2)' && Boolean(document.querySelector('imp-sheet[open] button[data-action="reset-filters"]'))`);
      await evalJs(cdp!, `
        const b = document.querySelector('imp-sheet[open] button[data-action="reset-filters"]');
        b.focus();
        b.click();
      `);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="filters"]')?.getAttribute('aria-label') === 'Filters' && !document.querySelector('imp-sheet[open] button[data-action="reset-filters"]')`);
      assert.equal(
        await evalJs<boolean>(cdp!, `return Boolean(document.querySelector('imp-sheet[open]')?.contains(document.activeElement));`),
        true,
        'Reset filters keeps focus inside the open Filters sheet',
      );
      await pressKey(cdp!, 'Escape');
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);
      assert.deepEqual(
        await evalJs<{ expanded: string; focused: string }>(cdp!, `
          return {
            expanded: document.querySelector('imp-flywheel-view button[data-action="filters"]')?.getAttribute('aria-expanded') ?? '',
            focused: document.activeElement?.dataset?.action ?? '',
          };
        `),
        { expanded: 'false', focused: 'filters' },
      );

      // 3. Direct mobile Refresh, zero migrated inline lane actions, Health Run Due, and offline gating.
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled === false`);
      const beforeRefresh = dashGetCount();
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]').click();`);
      await waitUntil(() => dashGetCount() > beforeRefresh, 'mobile header Refresh GET');
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled === false`);

      assert.equal(
        await evalJs<number>(cdp!, `return document.querySelectorAll('imp-flywheel-view .fw-lane-btn').length;`),
        0,
        'inline lane actions migrated to Tasks Pipeline',
      );
      const beforeHealth = dashGetCount();
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-health-action="run-due"]').click();`);
      await waitUntil(
        () => sim.posts.some((p) => p.url === '/api/flywheel/health/run' && p.body['only_due'] === true) && dashGetCount() > beforeHealth,
        'health/run:only_due + reload',
      );
      await waitFor(
        cdp!,
        `document.querySelector('imp-flywheel-view button[data-health-action="run-due"]')?.disabled === false && document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled === false`,
      );

      await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(false);`);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-health-action="run-due"]')?.disabled === true`);
      const offAudit = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const runDue = v.querySelector('button[data-health-action="run-due"]');
        const refresh = v.querySelector('button[data-action="refresh"]');
        const filters = v.querySelector('button[data-action="filters"]');
        const resolved = v.querySelector('button[data-action="resolved-triage"]');
        return {
          runDueDis: Boolean(runDue?.disabled),
          runDueReason: runDue?.dataset.offlineReason || runDue?.title || null,
          refreshDis: Boolean(refresh?.disabled),
          filtersDis: Boolean(filters?.disabled),
          resolvedDis: Boolean(resolved?.disabled),
        };
      `);
      assert.deepEqual(offAudit, {
        runDueDis: true,
        runDueReason: 'Needs connection',
        refreshDis: false,
        filtersDis: false,
        resolvedDis: false,
      });
      await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(true);`);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-health-action="run-due"]')?.disabled === false`);

      // 4. Snoozed & dismissed at K > 0 (no "Unable to load" flash) and K == 0 (mobile & desktop) + ? command parity.
      const kPosFirstFrame = await evalJs<{ inBand1: boolean; text: string }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ resolvedTriage: null, resolvedTriageLoading: false });
        const btn = v.querySelector('button[data-action="resolved-triage"]');
        const inBand1 = Boolean(btn?.closest('[data-band="needs-you"]'));
        btn.click();
        return { inBand1, text: v.querySelector('imp-sheet[open] .fw-drawer-body')?.textContent ?? '' };
      `);
      assert.equal(kPosFirstFrame.inBand1, false, 'S5b: Needs You band removed');
      assert.doesNotMatch(kPosFirstFrame.text, /Unable to load resolved triage/);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-sheet[open][data-sheet-aux="resolved"] button[data-triage-action="reopen"]'))`);
      await pressKey(cdp!, 'Escape');
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);
      assert.equal(
        await evalJs<string>(cdp!, `return document.activeElement?.dataset?.action ?? '';`),
        'resolved-triage',
        'closing resolved sheet restores focus to resolved-triage button',
      );

      // Switch to K == 0 with 1 snoozed binding.
      sim = createSim('clear');
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view[data-mobile="true"] button[data-action="resolved-triage"]:not([hidden])'))`);
      await evalJs(cdp!, `
        window.__fwCdp.themeMod.setTheme({ theme: 'terminal-one-dark' }, { persist: false });
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await saveShot(cdp!, 'flywheel_no_controls_443x862_clear');

      for (const [w, h] of [[443, 862], [375, 812]] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 2, mobile: true });
        await evalJs(cdp!, `window.dispatchEvent(new Event('resize')); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        const k0m = await evalJs<{ b1Hidden: boolean; b1H: number; inCalm: boolean; text: string; w: number; h: number; ov: number }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const b1 = v.querySelector('[data-band="needs-you"]');
          const btn = v.querySelector('button[data-action="resolved-triage"]');
          const r = btn.getBoundingClientRect();
          return {
            b1Hidden: !b1,
            b1H: 0,
            inCalm: !btn.hidden,
            text: btn.textContent?.trim() ?? '',
            w: r.width,
            h: r.height,
            ov: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth, v.querySelector('.fw-scroll').scrollWidth - v.querySelector('.fw-scroll').clientWidth),
          };
        `);
        assert.equal(k0m.b1Hidden, true, `${w}x${h} K==0 Band 1 hidden`);
        assert.equal(k0m.b1H, 0, `${w}x${h} K==0 Band 1 0px`);
        assert.equal(k0m.inCalm, true, `${w}x${h} K==0 resolved-triage in calm card`);
        assert.equal(k0m.text, '1 snoozed');
        assert.ok(k0m.w >= 43.5 && k0m.h >= 43.5, `${w}x${h} resolved-triage >=44x44px (${k0m.w}x${k0m.h})`);
        assert.equal(k0m.ov, 0, `${w}x${h} K==0 0px overflow`);
      }
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-action="resolved-triage"]').click();`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-sheet[open][data-sheet-aux="resolved"] button[data-triage-action="reopen"]'))`);
      await pressKey(cdp!, 'Escape');
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);

      // Mobile fallback focus restore when opener is detached and 0 navigable rows exist.
      const mobileFallback = await evalJs<{ action: string; visible: boolean; disabled: boolean }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const orig = v._data;
        const detached = document.createElement('button');
        v.openDrawer({ kind: 'triage', id: 'bind-missing' }, detached, { emit: false, focusDrawer: true });
        v.setState({ data: null, loading: false, loadingVisible: false });
        v.closeDrawer({ emit: false, restoreFocus: true });
        const ae = document.activeElement;
        const r = ae?.getBoundingClientRect();
        const out = { action: ae?.dataset?.action ?? '', visible: Boolean(ae?.isConnected && r && r.width > 0 && r.height > 0), disabled: Boolean(ae?.disabled) };
        v.setState({ data: orig });
        return out;
      `);
      // Also check mobile aux sheet close with detached opener & no rows.
      const mobileAuxFallback = await evalJs<{ action: string; visible: boolean }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const orig = v._data;
        v.querySelector('button[data-action="resolved-triage"]').click();
        v.setState({ data: null, loading: false, loadingVisible: false });
        v.closeDrawer({ emit: false, restoreFocus: true });
        const ae = document.activeElement;
        const r = ae?.getBoundingClientRect();
        const out = { action: ae?.dataset?.action ?? '', visible: Boolean(ae?.isConnected && r && r.width > 0 && r.height > 0) };
        v.setState({ data: orig });
        return out;
      `);
      assert.equal(mobileFallback.visible, true, 'mobile drawer close never focuses detached/hidden node');
      assert.equal(mobileFallback.disabled, false);
      assert.deepEqual(mobileAuxFallback, { action: 'filters', visible: true }, 'mobile sheet close with hidden opener falls back to visible Filters button');

      // 5. Desktop 1024x768 & 1440x900: K == 0 resolved popover, Filters popover, ? command parity, and fallback focus.
      for (const [w, h] of [[1024, 768], [1440, 900]] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: false });
        await evalJs(cdp!, `
          window.dispatchEvent(new Event('resize'));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view:not([data-mobile])'))`);
        const k0d = await evalJs<{ b1Hidden: boolean; b1H: number; visible: boolean; outsideBand1: boolean; ov: number }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const b1 = v.querySelector('[data-band="needs-you"]');
          const btn = v.querySelector('button[data-action="resolved-triage"]');
          const r = btn.getBoundingClientRect();
          return {
            b1Hidden: !b1,
            b1H: 0,
            visible: !btn.hidden && r.width > 0 && r.height > 0,
            outsideBand1: !btn.closest('[data-band="needs-you"]'),
            ov: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth, v.querySelector('.fw-scroll').scrollWidth - v.querySelector('.fw-scroll').clientWidth),
          };
        `);
        assert.deepEqual(k0d, { b1Hidden: true, b1H: 0, visible: true, outsideBand1: true, ov: 0 }, `${w}x${h} K==0 resolved-triage`);
        if (w === 1440) await saveShot(cdp!, 'flywheel_no_controls_1440x900_clear');

        await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-action="filters"]').click();`);
        await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-popover[open][data-pop-kind="filters"]'))`);
        const dPop = await auditFiltersOverlay('imp-flywheel-view imp-popover[open]', false);
        assert.equal(dPop.expanded, 'true', `${w}x${h} Filters aria-expanded`);
        assert.deepEqual(dPop.facets, ['Executor', 'Source']);
        assert.equal(dPop.overflow, 0);
        assert.equal(dPop.bodyOverflow, 0);
        assert.equal(dPop.inViewport, true);
        assert.deepEqual(dPop.clippedBtns, []);
        await pressKey(cdp!, 'Escape');
        await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-popover[open]')`);
        assert.equal(
          await evalJs<string>(cdp!, `return document.querySelector('imp-flywheel-view button[data-action="filters"]')?.getAttribute('aria-expanded') ?? '';`),
          'false',
        );
      }

      // ? page-search command parity (online + offline + zero-resolved hiding) & open_resolved execution.
      const searchAudit = await evalJs<{ onlineCmds: string[]; offlineHasResolved: boolean; zeroHidden: boolean; zeroHasResolved: boolean }>(cdp!, `
        const { findPageSearch } = await import('@imp/components/omnibox_search.js');
        const v = document.querySelector('imp-flywheel-view');
        const src = findPageSearch(v);
        const onlineCmds = src.getItems().filter((i) => i.id.startsWith('flywheel:cmd:')).map((i) => i.id);
        v.setState({ offline: true });
        const offlineHasResolved = src.getItems().some((i) => i.id === 'flywheel:cmd:open_resolved');
        const orig = v._data;
        v.setState({ offline: false, data: { ...orig, triage_counts: { pending: 0, fixing: 0, snoozed: 0, dismissed: 0 } } });
        const zeroHidden = Boolean(v.querySelector('button[data-action="resolved-triage"]')?.hidden);
        const zeroHasResolved = src.getItems().some((i) => i.id === 'flywheel:cmd:open_resolved');
        v.setState({ data: orig });
        src.getItems().find((i) => i.id === 'flywheel:cmd:open_resolved')?.onSelect?.();
        return { onlineCmds, offlineHasResolved, zeroHidden, zeroHasResolved };
      `);
      assert.deepEqual(searchAudit.onlineCmds, [
        'flywheel:cmd:run_due_health',
        'flywheel:cmd:open_resolved',
        'flywheel:cmd:open_pipeline',
      ]);
      assert.equal(searchAudit.offlineHasResolved, true, 'open_resolved stays searchable offline');
      assert.equal(searchAudit.zeroHidden, true, 'resolved-triage hides when snoozed + dismissed == 0');
      assert.equal(searchAudit.zeroHasResolved, false, 'open_resolved omitted when snoozed + dismissed == 0');
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-popover[open][data-pop-kind="resolved"] button[data-triage-action="reopen"]'))`);
      await pressKey(cdp!, 'Escape');
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-popover[open]')`);
      assert.equal(
        await evalJs<string>(cdp!, `return document.querySelector('imp-flywheel-view button[data-action="resolved-triage"]')?.getAttribute('aria-expanded') ?? '';`),
        'false',
      );

      // Desktop docked drawer fallback focus: refresh when enabled, filters when refresh is disabled.
      const desktopFallback = await evalJs<{ idle: string; busy: string }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const orig = v._data;
        const detached = document.createElement('button');
        v.setDrawerDocked(true);
        v.openDrawer({ kind: 'triage', id: 'bind-missing' }, detached, { emit: false, focusDrawer: true });
        v.setState({ data: null, loading: false, loadingVisible: false, revalidating: false });
        v.closeDrawer({ emit: false, restoreFocus: true });
        const idle = document.activeElement?.dataset?.action ?? '';
        v.openDrawer({ kind: 'triage', id: 'bind-missing' }, detached, { emit: false, focusDrawer: false });
        v.setState({ revalidating: true });
        v.closeDrawer({ emit: false, restoreFocus: true });
        const busy = document.activeElement?.dataset?.action ?? '';
        v.setState({ data: orig, revalidating: false });
        return { idle, busy };
      `);
      assert.deepEqual(desktopFallback, { idle: 'filters', busy: 'filters' });

      await evalJs(cdp!, `
        const { findPageSearch } = await import('@imp/components/omnibox_search.js');
        const src = findPageSearch(document.querySelector('imp-flywheel-view'));
        src.getItems().find((i) => i.id === 'flywheel:cmd:open_pipeline')?.onSelect?.();
      `);
      await waitFor(cdp!, `new URL(location.href).searchParams.get('view') === 'tasks' && new URL(location.href).searchParams.get('tab') === 'pipeline'`);

      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await evalJs(cdp!, `document.documentElement.dir = 'ltr';`).catch(() => {});
      resetNet();
    }
  });

  it('keeps 0px layout shift (CLS === 0) and suppresses brief Syncing flashes across mobile Filters sheet, Band 0, glance & queued chip', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    const waitUntil = async (pred: () => boolean, label: string, ms = 6_000) => {
      const deadline = Date.now() + ms;
      while (!pred()) {
        if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
        await new Promise((r) => setTimeout(r, 15));
      }
    };
    const failures: string[] = [];

    try {
      // 1. Mobile Filters sheet + header Refresh button (320/375/443, terminal-one-dark & default, LTR/RTL, scaled).
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-suite-row'))`);
      await evalJs(cdp!, `
        const lk = document.createElement('link');
        lk.rel = 'stylesheet';
        lk.href = '/theme/themes/terminal-one-dark.css';
        await new Promise((ok, fail) => { lk.onload = ok; lk.onerror = fail; document.head.append(lk); });
        document.querySelector('imp-flywheel-view button[data-action="filters"]').click();
      `);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open][data-sheet-aux="filters"]')?.dataset.state === 'open'`);
      await evalJs(cdp!, `
        const sh = document.querySelector('imp-flywheel-view imp-sheet[open]');
        await Promise.allSettled(sh.getAnimations({ subtree: true }).map((a) => a.finished));
        await new Promise((r) => setTimeout(r, 80));
      `);

      for (const [w, h, theme, scheme, dir, scale] of [
        [443, 862, 'terminal-one-dark', 'dark', 'ltr', '1'],
        [443, 862, 'terminal-one-dark', 'dark', 'rtl', '1'],
        [443, 862, 'default', 'light', 'ltr', '1.25'],
        [375, 812, 'terminal-one-dark', 'dark', 'ltr', '1'],
        [320, 568, 'terminal-one-dark', 'dark', 'ltr', '1'],
        [320, 568, 'default', 'light', 'ltr', '1.25'],
      ] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 2, mobile: true });
        const res = await evalJs<{
          diffs: string[];
          sameNodes: boolean;
          cls: number;
          ov: number;
          syncBusy: string | null;
          syncDisabled: boolean;
          clippedBtn: boolean;
        }>(cdp!, `
          document.documentElement.dir = '${dir}';
          window.__fwCdp.themeMod.setTheme({ theme: '${theme}' }, { persist: false });
          window.__fwCdp.themeMod.setUserPrefs({ colorScheme: '${scheme}' });
          document.documentElement.style.setProperty('--imp-text-scale', '${scale}');
          window.dispatchEvent(new Event('resize'));
          const v = document.querySelector('imp-flywheel-view');
          const sh = v.querySelector('imp-sheet[open]');
          const now = Date.now();
          v.setState({ revalidating: false, fetchedAtMs: now });
          await Promise.allSettled(sh.getAnimations({ subtree: true }).map((a) => a.finished));
          await new Promise((r) => setTimeout(r, 60));
          const body = sh.querySelector('.fw-drawer-body');
          body.scrollTop = body.scrollHeight;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const rect = (e) => { const b = e.getBoundingClientRect(); return [b.x, b.y, b.width, b.height]; };
          const read = () => {
            const group = body.querySelector('.fw-facet-group');
            const chip = group.querySelector('button');
            const btn = v.querySelector('.fw-band0-end button[data-action="refresh"]');
            const icon = btn.querySelector('imp-icon');
            return {
              nodes: [group, chip, btn],
              rects: { group: rect(group), chip: rect(chip), btn: rect(btn), icon: rect(icon) },
              st: body.scrollTop,
              sh: body.scrollHeight,
              busy: btn.getAttribute('aria-busy'),
              disabled: btn.disabled,
              clipped: btn.scrollWidth > btn.clientWidth + 1,
            };
          };
          window.__fwShifts.length = 0;
          const a = read();
          v.setState({ revalidating: true, fetchedAtMs: now });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const b = read();
          v.setState({ revalidating: false, fetchedAtMs: now - 30_000 });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const c = read();
          const diffs = [];
          for (const [tag, cur] of [['sync', b], ['age30s', c]]) {
            if (cur.st !== a.st) diffs.push(tag + ':scrollTop:' + (cur.st - a.st));
            if (cur.sh !== a.sh) diffs.push(tag + ':scrollHeight:' + (cur.sh - a.sh));
            for (const k of Object.keys(a.rects)) {
              const d = a.rects[k].map((x, i) => Math.round((cur.rects[k][i] - x) * 100) / 100);
              if (d.some((z) => Math.abs(z) > 0.01)) diffs.push(tag + ':' + k + ':' + JSON.stringify(d));
            }
          }
          const sameNodes = a.nodes.every((n, i) => n === b.nodes[i] && n === c.nodes[i]);
          const cls = (window.__fwShifts || []).filter((e) => e.sources.some((s) => s.inFw)).reduce((s, e) => s + e.value, 0);
          const ov = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth, body.scrollWidth - body.clientWidth);
          return { diffs, sameNodes, cls, ov, syncBusy: b.busy, syncDisabled: b.disabled, clippedBtn: b.clipped };
        `);
        const tag = `sheet@${w}x${h}/${theme}/${dir}/s${scale}`;
        if (res.diffs.length) failures.push(`${tag} diffs=${res.diffs.join(';')}`);
        if (!res.sameNodes) failures.push(`${tag} replaced DOM nodes on refresh toggle`);
        if (res.cls !== 0) failures.push(`${tag} cls=${res.cls}`);
        if (res.ov !== 0) failures.push(`${tag} ov=${res.ov}`);
        if (res.syncBusy !== 'true' || !res.syncDisabled) failures.push(`${tag} busy=${res.syncBusy} disabled=${res.syncDisabled}`);
        if (res.clippedBtn) failures.push(`${tag} clipped refresh btn`);
      }

      // 2. Band 0 + first content bands across all breakpoints, LTR & RTL, with/without liveRev, drawer open, window=6h, and queued chip.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view .fw-sync-chip')?.textContent === 'Live'`);
      await evalJs(cdp!, `
        const lk = document.createElement('link');
        lk.rel = 'stylesheet';
        lk.href = '/theme/themes/terminal-one-dark.css';
        await new Promise((ok, fail) => { lk.onload = ok; lk.onerror = fail; document.head.append(lk); });
      `);
      const vps = [
        [320, 568, true, false, 'terminal-one-dark', 'dark', '1', '1'],
        [375, 812, true, false, 'terminal-one-dark', 'dark', '1', '1'],
        [443, 862, true, false, 'terminal-one-dark', 'dark', '1', '1'],
        [443, 862, true, false, 'terminal-one-dark', 'dark', '1.25', '1'],
        [443, 862, true, false, 'default', 'light', '1.25', '0.9'],
        [600, 800, true, false, 'terminal-one-dark', 'dark', '1', '1'],
        [768, 1024, false, false, 'terminal-one-dark', 'dark', '1', '1'],
        [840, 900, false, false, 'default', 'light', '1', '1'],
        [900, 900, false, false, 'terminal-one-dark', 'dark', '1', '1'],
        [1024, 768, false, false, 'terminal-one-dark', 'dark', '1', '1'],
        [1024, 768, false, true, 'terminal-one-dark', 'dark', '1', '1'],
        [1120, 800, false, true, 'terminal-one-dark', 'dark', '1', '1'],
        [1440, 900, false, false, 'terminal-one-dark', 'dark', '1', '1'],
        [1440, 900, false, false, 'default', 'light', '1', '1'],
      ] as const;
      for (const [w, h, mobile, drawer, theme, scheme, scale, density] of vps) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
        for (const dir of ['ltr', 'rtl'] as const) {
          const res = await evalJs<{ diffs: string[]; cls: number; clsSrc: string[]; ov: number; qRowDelta: number }>(cdp!, `
            document.documentElement.dir = '${dir}';
            window.__fwCdp.themeMod.setTheme({ theme: '${theme}' }, { persist: false });
            window.__fwCdp.themeMod.setUserPrefs({ colorScheme: '${scheme}' });
            document.documentElement.style.setProperty('--imp-text-scale', '${scale}');
            document.documentElement.style.setProperty('--imp-density', '${density}');
            window.dispatchEvent(new Event('resize'));
            const v = document.querySelector('imp-flywheel-view');
            const orig = v._data;
            if (${drawer}) {
              v.setDrawerDocked(true);
              v.openDrawer({ kind: 'kpi', id: 'revision' }, null, { emit: false, focusDrawer: false });
            } else {
              v.closeDrawer({ emit: false, restoreFocus: false });
            }
            const now = Date.now();
            v.setState({ data: orig, windowId: '6h', revalidating: false, fromCache: false, offline: false, connectionState: 'live', queuedTriage: [], fetchedAtMs: now });
            await Promise.allSettled(v.getAnimations({ subtree: true }).map((a) => a.finished));
            await new Promise((r) => setTimeout(r, 60));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const sels = [
              '.fw-band0', '.fw-band0-start', '.fw-band0-title', '.fw-verdict-headline',
              '.fw-band0-meta', '.fw-rev-pill', '.fw-band0-end',
              '.fw-band0-end [data-action="filters"]',
              '.fw-band0-end [data-action="refresh"]',
              '.fw-main', '[data-band="sources"]',
            ];
            const snap = () => Object.fromEntries(sels.map((s) => {
              const e = v.querySelector(s);
              if (!e) return [s, null];
              const b = e.getBoundingClientRect();
              return [s, [b.x, b.y, b.width, b.height]];
            }));
            const mkStates = (d) => [
              ['syncing', { data: d, revalidating: true, fromCache: false, offline: false, connectionState: 'live', fetchedAtMs: now }],
              ['live1', { data: d, revalidating: false, fromCache: false, offline: false, connectionState: 'live', fetchedAtMs: now }],
              ['warming', { data: { ...d, warming: true }, revalidating: false, fromCache: false, offline: false, connectionState: 'live', fetchedAtMs: now }],
              ['cached5s', { data: d, revalidating: false, fromCache: true, offline: false, connectionState: 'live', fetchedAtMs: now - 5_000 }],
              ['cachedSync', { data: d, revalidating: true, fromCache: true, offline: false, connectionState: 'live', fetchedAtMs: now - 5_000 }],
              ['live2', { data: d, revalidating: false, fromCache: false, offline: false, connectionState: 'live', fetchedAtMs: now }],
              ['stale', { data: d, revalidating: false, fromCache: false, offline: false, connectionState: 'live', fetchedAtMs: now - 360_000 }],
              ['reconn', { data: d, revalidating: false, fromCache: false, connectionState: 'reconnecting', fetchedAtMs: now - 120_000 }],
              ['offline', { data: d, revalidating: false, fromCache: false, offline: true, connectionState: 'offline', fetchedAtMs: now - 120_000 }],
              ['offlineNoAge', { data: d, revalidating: false, fromCache: false, offline: true, connectionState: 'offline', fetchedAtMs: null, lastSyncedAtMs: null }],
              ['live3', { data: d, revalidating: false, fromCache: false, offline: false, connectionState: 'live', fetchedAtMs: now }],
            ];
            const diffs = [];
            if (${drawer} && v.querySelector('.fw-workspace')?.dataset.drawerOpen !== 'true') {
              diffs.push('expected data-drawer-open=true');
            }
            const allShifts = [];
            const runSeq = async (prefix, baseData, includeWin) => {
              v.setState({ data: baseData, windowId: '6h', revalidating: false, fromCache: false, offline: false, connectionState: 'live', fetchedAtMs: now });
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              window.__fwShifts.length = 0;
              const base = snap();
              const seq = mkStates(baseData);
              if (includeWin) {
                seq.push(['win24h', { windowId: '24h' }], ['win6h', { windowId: '6h' }]);
              }
              for (const [name, patch] of seq) {
                v.setState(patch);
                await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                const cur = snap();
                for (const s of sels) {
                  if (!base[s] || !cur[s]) continue;
                  const delta = base[s].map((x, i) => Math.round((cur[s][i] - x) * 100) / 100);
                  if (delta.some((z) => Math.abs(z) > 0.01)) diffs.push(prefix + name + ':' + s + ':' + JSON.stringify(delta));
                }
              }
              await new Promise((r) => setTimeout(r, 10));
              for (const e of window.__fwShifts) {
                if (e.sources.some((s) => s.inFw)) allShifts.push(e);
              }
            };
            await runSeq('', orig, true);
            const noRev = {
              ...orig,
              verdict: { ...orig.verdict, live_promoted_rev: null },
              summary: { ...orig.summary, live_promoted_rev: null },
              lane_health: { ...orig.lane_health, promote_lane: { ...orig.lane_health.promote_lane, live_promoted_rev: null, last_promoted_rev: null } },
            };
            await runSeq('noRev.', noRev, false);
            if (getComputedStyle(v.querySelector('.fw-rev-pill')).display !== 'none') {
              diffs.push('noRev:rev-pill-not-hidden');
            }
            // Queued triage chip queued -> inflight keeps attention row height and chip size stable.
            v.setState({ data: orig, offline: true, queuedTriage: [{ clientOpId: 'op-q', bindingId: 'bind-g10', action: 'defer', status: 'queued' }] });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const qChip = v.querySelector('.fw-queued-chip');
            const qH = qChip?.closest('.fw-outbox-queued-row')?.getBoundingClientRect().height ?? 0;
            const qW = qChip?.getBoundingClientRect().width ?? 0;
            v.setState({ queuedTriage: [{ clientOpId: 'op-q', bindingId: 'bind-g10', action: 'defer', status: 'inflight' }] });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const iChip = v.querySelector('.fw-queued-chip');
            const iH = iChip?.closest('.fw-outbox-queued-row')?.getBoundingClientRect().height ?? 0;
            const iW = iChip?.getBoundingClientRect().width ?? 0;
            if (qH === 0) diffs.push('queuedChip:missing');
            if (Math.abs(iW - qW) > 0.01) diffs.push('queuedChipW:' + Math.round((iW - qW) * 100) / 100);
            v.setState({ offline: false, connectionState: 'live', queuedTriage: [], fetchedAtMs: now });
            const sc = v.querySelector('.fw-scroll');
            const ov = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth, sc.scrollWidth - sc.clientWidth);
            return {
              diffs,
              cls: allShifts.reduce((s, e) => s + e.value, 0),
              clsSrc: [...new Set(allShifts.flatMap((e) => e.sources.filter((s) => s.inFw).map((s) => s.label)))],
              ov,
              qRowDelta: Math.round((iH - qH) * 100) / 100,
            };
          `);
          const tag = `band0@${w}x${h}${drawer ? '_dr' : ''}/${theme}/${dir}/s${scale}`;
          if (res.diffs.length) failures.push(`${tag} diffs=${res.diffs.slice(0, 6).join(';')}`);
          if (res.cls !== 0) failures.push(`${tag} cls=${res.cls.toFixed(6)}(${res.clsSrc.join(',')})`);
          if (res.ov !== 0) failures.push(`${tag} ov=${res.ov}`);
          if (res.qRowDelta !== 0) failures.push(`${tag} queuedRowDelta=${res.qRowDelta}`);
        }
      }

      // 3. Forced-colors check + real manual refresh & window=6h switch (fast: 0 Syncing flash; slow: surfaces Syncing with 0px shift).
      await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      const fcOk = await evalJs<{ liveBorder: string; warnBorder: string; liveShift: number }>(cdp!, `
        document.documentElement.dir = 'ltr';
        document.documentElement.style.removeProperty('--imp-text-scale');
        document.documentElement.style.removeProperty('--imp-density');
        const v = document.querySelector('imp-flywheel-view');
        const sc = v.querySelector('.fw-sync-chip');
        const now = Date.now();
        v.setState({ offline: false, connectionState: 'live', fetchedAtMs: now });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r1 = sc.getBoundingClientRect();
        const liveBorder = getComputedStyle(sc).borderTopStyle + ':' + getComputedStyle(sc).borderTopColor;
        v.setState({ connectionState: 'reconnecting', fetchedAtMs: now - 120_000 });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r2 = sc.getBoundingClientRect();
        const warnBorder = getComputedStyle(sc).borderTopStyle + ':' + getComputedStyle(sc).borderTopColor;
        v.setState({ connectionState: 'live', fetchedAtMs: now });
        return { liveBorder, warnBorder, liveShift: Math.abs(r2.x - r1.x) + Math.abs(r2.y - r1.y) + Math.abs(r2.width - r1.width) + Math.abs(r2.height - r1.height) };
      `);
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
      if (fcOk.liveShift > 0.01) failures.push(`forced-colors syncChip shift=${fcOk.liveShift}`);
      if (!fcOk.warnBorder.startsWith('solid:') || fcOk.warnBorder === fcOk.liveBorder) {
        failures.push(`forced-colors border live=${fcOk.liveBorder} warn=${fcOk.warnBorder}`);
      }

      // Fast manual refresh + window switch (24h -> 6h) must not blink Syncing… or Cached; slow manual refresh surfaces Syncing….
      dashEtag = '"fw-sync-1"';
      dashDelayMs = 20;
      const beforeGets = fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length;
      await evalJs(cdp!, `
        // Let the forced-colors -> normal --imp-border-width (1.5px -> 1px) frame settle before measuring refresh CLS.
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await new Promise((r) => setTimeout(r, 30));
        const v = document.querySelector('imp-flywheel-view');
        const sc = v.querySelector('.fw-sync-chip');
        window.__seenSync = [];
        window.__syncMo = new MutationObserver(() => window.__seenSync.push(sc.textContent + '|' + (sc.dataset.quiet ?? '')));
        window.__syncMo.observe(sc, { childList: true, characterData: true, subtree: true, attributes: true, attributeFilter: ['data-quiet'] });
        window.__fwShifts.length = 0;
        v.querySelector('[data-action="refresh"]').click();
      `);
      await waitUntil(() => fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length > beforeGets, 'fast manual refresh GET');
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view [data-action="refresh"]')?.disabled === false`);
      const fastManual = await evalJs<{ seen: string[]; cls: number; src: string[] }>(cdp!, `
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        window.__syncMo.disconnect();
        const es = (window.__fwShifts || []).filter((e) => e.sources.some((s) => s.inFw));
        return {
          seen: window.__seenSync,
          cls: es.reduce((s, e) => s + e.value, 0),
          src: [...new Set(es.flatMap((e) => e.sources.map((s) => s.label)))],
        };
      `);
      if (fastManual.seen.some((s) => s.startsWith('Syncing') || s.startsWith('Cached'))) {
        failures.push(`fast manual refresh flashed: ${fastManual.seen.join(',')}`);
      }
      if (fastManual.cls !== 0) failures.push(`fast manual refresh cls=${fastManual.cls}(${fastManual.src.join(',')})`);

      // Window param switch 6h -> 24h -> 6h with 0px shift.
      dashDelayMs = 0;
      const winGets0 = fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length;
      await evalJs(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        window.__winBase = ['.fw-band0', '.fw-band0-start', '.fw-band0-meta', '.fw-rev-pill', '.fw-band0-end', '.fw-main'].map((s) => {
          const b = v.querySelector(s).getBoundingClientRect();
          return [s, b.x, b.y, b.width, b.height];
        });
        window.__fwShifts.length = 0;
        window.__fwCdp.mounted.setParams({ window: '24h' });
      `);
      await waitUntil(() => fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length > winGets0, 'win 24h GET');
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view [data-action="refresh"]')?.disabled === false`);
      const winGets1 = fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length;
      await evalJs(cdp!, `window.__fwCdp.mounted.setParams({ window: '6h' });`);
      await waitUntil(() => fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length > winGets1, 'win 6h GET');
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view [data-action="refresh"]')?.disabled === false`);
      const winRes = await evalJs<{ diffs: string[]; cls: number; src: string[] }>(cdp!, `
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const v = document.querySelector('imp-flywheel-view');
        const diffs = [];
        for (const [s, x, y, w, h] of window.__winBase) {
          const b = v.querySelector(s).getBoundingClientRect();
          if ([b.x - x, b.y - y, b.width - w, b.height - h].some((d) => Math.abs(d) > 0.01)) {
            diffs.push(s + ':' + JSON.stringify([b.x - x, b.y - y, b.width - w, b.height - h]));
          }
        }
        const es = (window.__fwShifts || []).filter((e) => e.sources.some((s) => s.inFw));
        return { diffs, cls: es.reduce((s, e) => s + e.value, 0), src: [...new Set(es.flatMap((e) => e.sources.map((s) => s.label)))] };
      `);
      if (winRes.diffs.length) failures.push(`window switch diffs=${winRes.diffs.join(';')}`);
      if (winRes.cls !== 0) failures.push(`window switch cls=${winRes.cls}(${winRes.src.join(',')})`);

      // Slow held manual refresh: quiet initially (rev dot syncing + tooltip), then surfaces Syncing… after debounce with 0 CLS.
      holdDashGet = true;
      await evalJs(cdp!, `
        window.__fwShifts.length = 0;
        document.querySelector('imp-flywheel-view [data-action="refresh"]').click();
      `);
      await waitUntil(() => heldDashGets.length >= 1, 'held manual refresh GET');
      const earlySlow = await evalJs<{ text: string; quiet: string | null; revLive: string | null; revTitle: string }>(cdp!, `
        await new Promise((r) => requestAnimationFrame(r));
        const v = document.querySelector('imp-flywheel-view');
        const sc = v.querySelector('.fw-sync-chip');
        const rev = v.querySelector('.fw-rev-pill');
        return { text: sc.textContent ?? '', quiet: sc.dataset.quiet ?? null, revLive: rev.dataset.live ?? null, revTitle: rev.title };
      `);
      if (earlySlow.quiet !== 'true' || earlySlow.revLive !== 'syncing' || !earlySlow.revTitle.includes('Syncing…')) {
        failures.push(`early slow refresh not quiet-syncing: ${JSON.stringify(earlySlow)}`);
      }
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view .fw-sync-chip')?.textContent === 'Syncing…' && !document.querySelector('imp-flywheel-view .fw-sync-chip')?.dataset.quiet`, 2_000);
      holdDashGet = false;
      releaseDashGets();
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view .fw-sync-chip')?.textContent === 'Live' && document.querySelector('imp-flywheel-view [data-action="refresh"]')?.disabled === false`);
      const slowCls = await evalJs<number>(cdp!, `
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return (window.__fwShifts || []).filter((e) => e.sources.some((s) => s.inFw)).reduce((s, e) => s + e.value, 0);
      `);
      if (slowCls !== 0) failures.push(`slow manual refresh cls=${slowCls}`);

      // Also verify Workbench topbar sync chip toggle produces 0px shift on visible topbar siblings at 443 & 1440.
      for (const [tw, th, tm] of [[443, 862, true], [1440, 900, false]] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: tw, height: th, deviceScaleFactor: 1, mobile: tm });
        const tbDiffs = await evalJs<string[]>(cdp!, `
          window.dispatchEvent(new Event('resize'));
          window.__fwCdp.mounted.setOnline(true);
          await new Promise((r) => setTimeout(r, 40));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const hasTabs = document.querySelector('.imp-wb-topbar')?.getAttribute('data-has-tabs') === 'true';
          const sels = ['.imp-wb-topbar', ...(${tm} && hasTabs ? [] : ['.imp-wb-breadcrumb-list']), '.imp-wb-reload-btn', '.imp-wb-feedback-btn', 'imp-flywheel-view'];
          const snap = () => sels.map((s) => { const e = document.querySelector(s); if (!e) return null; const b = e.getBoundingClientRect(); return [s, b.x, b.y, b.width, b.height]; });
          const a = snap();
          window.__fwCdp.mounted.setOnline(false);
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const b = snap();
          window.__fwCdp.mounted.setOnline(true);
          const out = [];
          for (let i = 0; i < a.length; i++) {
            if (!a[i] || !b[i]) continue;
            const d = [1, 2, 3, 4].map((k) => Math.round((b[i][k] - a[i][k]) * 100) / 100);
            if (d.some((z) => Math.abs(z) > 0.01)) out.push(a[i][0] + ':' + JSON.stringify(d));
          }
          return out;
        `);
        if (tbDiffs.length) failures.push(`topbar@${tw}x${th} diffs=${tbDiffs.join(';')}`);
      }

      // 4. Real SSE-triggered revalidation (fast & slow) with mobile Filters sheet open + glance status 0px shift.
      resetNet();
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/offline-harness?mode=live&inst=cdp-sync-cls&view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(window.__fwOff?.ready && document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-suite-row'))`);
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-action="filters"]').click();`);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open][data-sheet-aux="filters"]')?.dataset.state === 'open'`);
      await evalJs(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const sh = v.querySelector('imp-sheet[open]');
        await Promise.allSettled(sh.getAnimations({ subtree: true }).map((a) => a.finished));
        await new Promise((r) => setTimeout(r, 80));
        const body = sh.querySelector('.fw-drawer-body');
        const group = body.querySelector('.fw-facet-group');
        const rb = v.querySelector('button[data-action="refresh"]');
        const sc = v.querySelector('.fw-sync-chip');
        window.__sseGroup = group;
        window.__sseFiltersY = group.getBoundingClientRect().y;
        window.__sseBusy = [];
        window.__sseMo = new MutationObserver(() => {
          window.__sseBusy.push((rb.getAttribute('aria-busy') ?? '') + '|' + (sc.textContent ?? ''));
        });
        window.__sseMo.observe(rb, { attributes: true, attributeFilter: ['aria-busy'] });
        window.__sseMo.observe(sc, { childList: true, characterData: true, subtree: true });
      `);
      // Fast SSE delta (20ms): zero aria-busy/Syncing… flash, same DOM facet group, 0px filter shift.
      dashDelayMs = 20;
      const sseGets0 = fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length;
      await evalJs(cdp!, `window.__fwOff.emitDelta({ kind: 'delta', storeId: 'default', ops: [{ kind: 'emit_event', eventKind: 'trace.flywheel_triage', target: 'flywheel_binding:b1' }] });`);
      await waitUntil(() => fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length > sseGets0, 'fast SSE GET');
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled === false`);
      const fastSse = await evalJs<{ seen: string[]; sameGroup: boolean; dy: number }>(cdp!, `
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const group = document.querySelector('imp-sheet[open] .fw-drawer-body .fw-facet-group');
        return {
          seen: window.__sseBusy.slice(),
          sameGroup: group === window.__sseGroup,
          dy: Math.round((group.getBoundingClientRect().y - window.__sseFiltersY) * 100) / 100,
        };
      `);
      if (fastSse.seen.some((d) => d.startsWith('true|') || d.includes('Syncing'))) failures.push(`fast SSE flashed busy/Syncing: ${fastSse.seen.join(',')}`);
      if (!fastSse.sameGroup) failures.push('fast SSE replaced Filters sheet DOM');
      if (fastSse.dy !== 0) failures.push(`fast SSE shifted filters dy=${fastSse.dy}`);

      // Slow SSE delta (held): surfaces aria-busy & Syncing… with 0px shift on filters & same DOM facet group.
      dashDelayMs = 0;
      holdDashGet = true;
      await evalJs(cdp!, `window.__fwOff.emitDelta({ kind: 'delta', storeId: 'default', ops: [{ kind: 'emit_event', eventKind: 'trace.flywheel_triage', target: 'flywheel_binding:b2' }] });`);
      await waitUntil(() => heldDashGets.length >= 1, 'slow SSE held GET');
      await waitFor(
        cdp!,
        `document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.getAttribute('aria-busy') === 'true' && document.querySelector('imp-flywheel-view .fw-sync-chip')?.textContent === 'Syncing…'`,
        2_000,
      ).catch(() => { failures.push('slow SSE did not surface aria-busy/Syncing…'); });
      const slowSse = await evalJs<{ sameGroup: boolean; dy: number }>(cdp!, `
        const group = document.querySelector('imp-sheet[open] .fw-drawer-body .fw-facet-group');
        return {
          sameGroup: group === window.__sseGroup,
          dy: Math.round((group.getBoundingClientRect().y - window.__sseFiltersY) * 100) / 100,
        };
      `);
      holdDashGet = false;
      releaseDashGets();
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.disabled === false && !document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.hasAttribute('aria-busy')`);
      if (!slowSse.sameGroup) failures.push('slow SSE replaced Filters sheet DOM');
      if (slowSse.dy !== 0) failures.push(`slow SSE shifted filters dy=${slowSse.dy}`);

      // Glance card .fw-glance-status Live -> Reconnecting -> Offline keeps .fw-glance-title & .fw-glance-metrics at 0px shift.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 768, deviceScaleFactor: 1, mobile: false });
      const glanceDiffs = await evalJs<string[]>(cdp!, `
        window.__sseMo?.disconnect();
        const { fwMod } = window.__fwOff;
        const dash = await (await fetch('/api/flywheel/dashboard?window=6h')).json();
        dash.verdict = { ...dash.verdict, headline: '3 need you · Shipping 4.4/hr · very long glance headline' };
        document.getElementById('app').hidden = true;
        const stage = document.getElementById('glance-stage');
        stage.hidden = false;
        stage.style.width = '360px';
        stage.replaceChildren();
        const el = document.createElement('imp-flywheel-glance');
        stage.append(el);
        const snap = (conn, cachedAtMs) => {
          el.setSummary(fwMod.projectFlywheelGlanceSummary(dash, { displayMode: 'glance', sizeSlot: 'sm', locked: false, connection: conn, cachedAtMs }), { nowMs: 1700000120000 });
          return ['.fw-glance-head', '.fw-glance-title', '.fw-glance-metrics'].map((s) => {
            const b = el.querySelector(s).getBoundingClientRect();
            return [s, b.x, b.y, b.width, b.height];
          });
        };
        const base = snap('live', null);
        const diffs = [];
        for (const [conn, ts] of [['reconnecting', 1700000000000], ['offline', 1700000000000], ['live', null]]) {
          const cur = snap(conn, ts);
          for (let i = 0; i < base.length; i++) {
            const d = [1, 2, 3, 4].map((k) => Math.round((cur[i][k] - base[i][k]) * 100) / 100);
            if (d.some((z) => Math.abs(z) > 0.01)) diffs.push(conn + ':' + base[i][0] + ':' + JSON.stringify(d));
          }
        }
        return diffs;
      `);
      if (glanceDiffs.length) failures.push(`glance diffs=${glanceDiffs.join(';')}`);

      assert.deepEqual(failures, [], `sync layout shift / flash regressions:\n${failures.join('\n')}`);
      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => undefined);
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      resetNet();
    }
  });

  it('enforces dense Project Health header, suite sheet/drawer budgets, hairline rows, clean-suite tab latch & a11y scaling', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    const baseDash = buildDashboard(sim, '24h', 'all', 'all');
    const denseHealth = buildHealth(sim) as { suites: Array<Record<string, unknown>> } & Record<string, unknown>;
    const NOW = Number(denseHealth['now_ms'] ?? Date.now());
    denseHealth.suites = [
      {
        suite_id: 'runtime-efficiency',
        label: 'Runtime Efficiency (KV-Cache, Landing Time, Quota)',
        kind: 'static',
        gate: 'triage',
        enabled: true,
        configured: true,
        last_run_at_ms: NOW - 7_200_000,
        last_status: 'fail',
        ratchet_ok: true,
        last_promoted_rev: 50,
        last_duration_ms: 48_054,
        schedule_cron: '0 */6 * * *',
        display_status: 'needs_triage',
        freshness: { state: 'stale', label: 'Stale · behind @500', detail: 'Behind @500' },
        counts: { unhandled_errors: 1, unhandled_warnings: 1, above_goal: 1 },
        metrics: [
          {
            id: 'uncached_tok',
            label: 'Uncached tokens per landed change',
            value: 1_694_026.17,
            unit: 'tok',
            direction: 'down',
            target: 850_000,
          },
          { id: 'hit', label: 'KV-Cache Hit Rate', value: 88, unit: '%', direction: 'up', target: 95 },
        ],
        open_violations: [
          { fingerprint: 'fp-e1', gate_id: 'EFF-PROV-02', severity: 'warning', summary: 'Retry spike observed', path: 'telemetry.db:usage_events' },
          { fingerprint: 'fp-e2', gate_id: 'EFF-LAND-01', severity: 'error', summary: 'Landing p90 elevated', path: 'telemetry.db:usage_events' },
        ],
        history: [
          { ts_ms: NOW - 600_000, status: 'fail', ratchet_ok: false, violation_count: 2, duration_ms: 24_700, trigger: 'path_change', promoted_rev: 1000000512 },
        ],
      },
      {
        suite_id: 'arch-semantic',
        label: 'Semantic Architecture Rubric (Core)',
        kind: 'semantic',
        gate: 'triage',
        enabled: true,
        configured: true,
        last_run_at_ms: NOW - 240_000,
        last_status: 'pass',
        ratchet_ok: true,
        last_promoted_rev: 1000000512,
        last_duration_ms: 26_932,
        schedule_cron: '0 9 * * 1',
        trigger_paths: ['plugins/**'],
        display_status: 'passing',
        freshness: { state: 'current', label: 'Current · @1000000512', detail: 'Checked at @1000000512' },
        counts: { within_limit: 1, at_goal: 1 },
        metrics: [
          { id: 'hooks', label: 'Blocking pre-commit hooks', value: 9, unit: 'hooks', direction: 'down', baseline: 9, target: 5 },
          { id: 'reg', label: 'Regressed architecture metrics', value: 0, unit: 'metrics', direction: 'down', baseline: 0, target: 0 },
        ],
        open_violations: [],
        history: [
          { ts_ms: NOW - 240_000, status: 'pass', ratchet_ok: true, violation_count: 0, duration_ms: 26_932, trigger: 'manual', promoted_rev: 1000000512 },
          { ts_ms: NOW - 660_000, status: 'pass', ratchet_ok: true, violation_count: 0, duration_ms: 24_700, trigger: 'path_change', promoted_rev: 1000000512 },
        ],
      },
    ];
    denseHealth['triage_counts'] = { pending: 0, fixing: 0, snoozed: 0, dismissed: 0 };

    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-suite-row'))`);

    // 1. Mobile 2-chip header hides redundant filter bar when <= 6 suites, expands cleanly, and keeps transparent hit-slop borders.
    const cardAudit = await evalJs<{
      headH: number;
      segHidden: boolean;
      segDisplay: string;
      passBadgeAria: string;
      runDueBorderTop: string;
      runDueH: number;
      minFontPx: number;
      rowOverlaps: string[];
      segShownAt7: boolean;
      segShownOnActiveFilter: boolean;
    }>(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
      document.documentElement.setAttribute('data-theme', 'terminal-one-dark');
      const v = document.querySelector('imp-flywheel-view');
      const h = ${JSON.stringify(denseHealth)};
      v.setState({ data: ${JSON.stringify(baseDash)}, health: h });
      const pt = v.querySelector('[data-health-action="toggle-passing"]');
      if (pt && pt.getAttribute('aria-expanded') === 'false') pt.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const hc = v.querySelector('.fw-health-card');
      const seg = hc.querySelector('.fw-seg');
      const rd = hc.querySelector('[data-health-action="run-due"]');
      const rds = getComputedStyle(rd);
      const btns = [...hc.querySelectorAll('button')].filter((b) => b.getBoundingClientRect().width > 0);
      const rowOverlaps = [];
      for (let i = 0; i < btns.length; i++) {
        for (let j = i + 1; j < btns.length; j++) {
          const a = btns[i].getBoundingClientRect(), b = btns[j].getBoundingClientRect();
          if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1) {
            rowOverlaps.push(btns[i].className + ' x ' + btns[j].className);
          }
        }
      }
      let minFontPx = Infinity;
      for (const el of hc.querySelectorAll('h2, button, span, code')) {
        const r = el.getBoundingClientRect();
        if (r.width === 0 || r.height === 0 || !(el.textContent || '').trim()) continue;
        minFontPx = Math.min(minFontPx, parseFloat(getComputedStyle(el).fontSize));
      }
      const snap = {
        headH: Math.round(hc.querySelector('.fw-health-head').getBoundingClientRect().height),
        segHidden: seg.hidden,
        segDisplay: getComputedStyle(seg).display,
        passBadgeAria: v.querySelector('.fw-suite-row[data-suite-id="arch-semantic"] .fw-suite-badge')?.getAttribute('aria-label') ?? '',
        runDueBorderTop: rds.borderTopColor,
        runDueH: Math.round(rd.getBoundingClientRect().height),
        minFontPx,
        rowOverlaps,
      };
      // > 6 active suites reveals mobile filter bar; active filter keeps it visible after returning to 2 suites.
      const extra = Array.from({ length: 5 }, (_, i) => ({ ...h.suites[1], suite_id: 'extra-' + i, label: 'Extra ' + i }));
      v.setState({ health: { ...h, suites: [...h.suites, ...extra] } });
      const segShownAt7 = !seg.hidden && getComputedStyle(seg).display !== 'none';
      hc.querySelector('[data-health-filter="passing"]').click();
      v.setState({ health: h });
      const segShownOnActiveFilter = !seg.hidden && getComputedStyle(seg).display !== 'none';
      hc.querySelector('[data-health-filter="all"]').click();
      return { ...snap, segShownAt7, segShownOnActiveFilter };
    `);
    assert.ok(cardAudit.headH <= 56, `m443 2-chip health header <= 56px, got ${cardAudit.headH}`);
    assert.equal(cardAudit.segHidden, true);
    assert.equal(cardAudit.segDisplay, 'none', 'mobile .fw-seg[hidden] is actually display:none');
    assert.equal(cardAudit.passBadgeAria, 'Passing');
    assert.equal(cardAudit.runDueBorderTop, 'rgba(0, 0, 0, 0)', 'compact mobile button keeps transparent hit-slop border');
    assert.ok(cardAudit.runDueH >= 44);
    assert.ok(cardAudit.minFontPx >= 11, `font floor >= 11px, got ${cardAudit.minFontPx}`);
    assert.deepEqual(cardAudit.rowOverlaps, [], 'zero overlapping button hit boxes in Project Health card');
    assert.equal(cardAudit.segShownAt7, true, 'mobile filter bar appears when > 6 active suites');
    assert.equal(cardAudit.segShownOnActiveFilter, true, 'mobile filter bar stays visible while filtered');

    // 2. Async clean-suite open latches to Checks, preserves manual tab switch, drops kicker, hits >= 65% content share & hairline rows.
    const sheetAudit = await evalJs<{
      kickerCount: number;
      activeAfterAsync: string;
      latchedAfterSse: string;
      chromeToPanel: number;
      contentShare: number;
      sub: string;
      runInline: boolean;
      maxCheckH: number;
      checkTopBorder: string;
      maxRunH: number;
      runTopBorder: string;
      overlaps: string[];
      undersized: string[];
      effTab: string;
      effSub: string;
      effLocInTop: boolean;
      effMinMetricNameW: number;
      effBodyOv320: number;
      taskIdInStrip: boolean;
    }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      const h = ${JSON.stringify(denseHealth)};
      v.setState({ health: null });
      v.openDrawer({ kind: 'suite', id: 'arch-semantic' }, null, { emit: false });
      await new Promise((r) => requestAnimationFrame(r));
      v.setState({ health: h });
      await new Promise((r) => setTimeout(r, 320));
      const sh = v.querySelector('imp-sheet[open]');
      const hr = sh.getBoundingClientRect();
      const visH = Math.min(hr.bottom, window.innerHeight) - Math.max(hr.top, 0);
      const pr = sh.querySelector('.fw-drawer-tabpanel').getBoundingClientRect();
      const sr = sh.querySelector('.fw-drawer-strip').getBoundingClientRect();
      const rr = sh.querySelector('[data-drawer-action="run-suite"]').getBoundingClientRect();
      const activeAfterAsync = sh.querySelector('[role="tab"][aria-selected="true"]')?.dataset.suiteTab ?? '';
      const checks = [...sh.querySelectorAll('.fw-check-row')];
      const maxCheckH = Math.max(0, ...checks.map((e) => Math.round(e.getBoundingClientRect().height)));
      const checkTopBorder = checks[0] ? getComputedStyle(checks[0]).borderTopWidth : 'missing';
      const btns = [...sh.querySelectorAll('button, a[href]')].filter((b) => b.getBoundingClientRect().width > 0);
      const overlaps = [];
      const undersized = [];
      for (let i = 0; i < btns.length; i++) {
        const a = btns[i].getBoundingClientRect();
        if (a.width < 43.5 || a.height < 43.5) undersized.push(btns[i].className + ':' + Math.round(a.width) + 'x' + Math.round(a.height));
        for (let j = i + 1; j < btns.length; j++) {
          const b = btns[j].getBoundingClientRect();
          if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1) {
            overlaps.push(btns[i].className + ' x ' + btns[j].className);
          }
        }
      }
      sh.querySelector('[data-suite-tab="runs"]').click();
      await new Promise((r) => requestAnimationFrame(r));
      const runs = [...sh.querySelectorAll('.fw-run-row')];
      const maxRunH = Math.max(0, ...runs.map((e) => Math.round(e.getBoundingClientRect().height)));
      const runTopBorder = runs[0] ? getComputedStyle(runs[0]).borderTopWidth : 'missing';
      sh.querySelector('[data-suite-tab="findings"]').click();
      v.setState({ health: { ...h, now_ms: ${NOW + 1000} } });
      const latchedAfterSse = sh.querySelector('[role="tab"][aria-selected="true"]')?.dataset.suiteTab ?? '';
      const sub = sh.querySelector('.fw-drawer-sub')?.textContent?.trim() ?? '';

      v.openDrawer({ kind: 'suite', id: 'runtime-efficiency' }, null, { emit: false });
      await new Promise((r) => requestAnimationFrame(r));
      const effTab = sh.querySelector('[role="tab"][aria-selected="true"]')?.dataset.suiteTab ?? '';
      const effSub = sh.querySelector('.fw-drawer-sub')?.textContent?.trim() ?? '';
      const effLocInTop = Boolean(sh.querySelector('.fw-finding-top .fw-code-ref')?.textContent?.includes('telemetry.db:usage_events'));
      sh.querySelector('[data-suite-tab="checks"]').click();
      await new Promise((r) => requestAnimationFrame(r));
      const effMinMetricNameW = Math.min(...[...sh.querySelectorAll('.fw-metric-name')].map((e) => Math.round(e.getBoundingClientRect().width)));

      v.openDrawer({ kind: 'triage', id: 'bind-g10' }, null, { emit: false });
      await new Promise((r) => requestAnimationFrame(r));
      const taskIdInStrip = (sh.querySelector('.fw-drawer-strip')?.textContent ?? '').length > 0;
      v.openDrawer({ kind: 'suite', id: 'runtime-efficiency' }, null, { emit: false });
      sh.querySelector('[data-suite-tab="checks"]').click();
      return {
        kickerCount: v.querySelectorAll('.fw-drawer-kicker').length,
        activeAfterAsync,
        latchedAfterSse,
        chromeToPanel: Math.round(pr.top - hr.top),
        contentShare: Number(((visH - (pr.top - hr.top)) / visH).toFixed(2)),
        sub,
        runInline: rr.left >= sr.right - 1 && rr.top <= sr.bottom,
        maxCheckH,
        checkTopBorder,
        maxRunH,
        runTopBorder,
        overlaps,
        undersized,
        effTab,
        effSub,
        effLocInTop,
        effMinMetricNameW,
        effBodyOv320: 0,
        taskIdInStrip,
      };
    `);
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 320, height: 568, deviceScaleFactor: 2, mobile: true });
    sheetAudit.effBodyOv320 = await evalJs<number>(cdp!, `
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const b = document.querySelector('imp-sheet[open] .fw-drawer-body');
      return b ? Math.max(0, b.scrollWidth - b.clientWidth) : 999;
    `);
    assert.equal(sheetAudit.kickerCount, 0, 'decorative .fw-drawer-kicker removed');
    assert.equal(sheetAudit.activeAfterAsync, 'checks', 'clean suite with metrics opens on Checks after async load');
    assert.equal(sheetAudit.latchedAfterSse, 'findings', 'manual tab choice survives SSE refresh');
    assert.ok(sheetAudit.chromeToPanel <= 175, `m443 suite sheet chrome <= 175px, got ${sheetAudit.chromeToPanel}`);
    assert.ok(sheetAudit.contentShare >= 0.65, `m443 suite sheet content share >= 0.65, got ${sheetAudit.contentShare}`);
    assert.equal(sheetAudit.sub, 'arch-semantic · Every 7d + path changes · 26.9s');
    assert.equal(sheetAudit.runInline, true, 'single Re-run CTA sits inline beside suite metadata');
    assert.ok(sheetAudit.maxCheckH <= 48, `check row <= 48px, got ${sheetAudit.maxCheckH}`);
    assert.equal(sheetAudit.checkTopBorder, '0px', 'check rows use hairline dividers, not nested cards');
    assert.ok(sheetAudit.maxRunH <= 32, `run row <= 32px, got ${sheetAudit.maxRunH}`);
    assert.equal(sheetAudit.runTopBorder, '0px', 'run rows use hairline dividers, not nested cards');
    assert.deepEqual(sheetAudit.overlaps, [], 'zero overlapping hit boxes in mobile suite sheet');
    assert.deepEqual(sheetAudit.undersized, [], 'all mobile suite sheet controls >= 44x44px');
    assert.equal(sheetAudit.effTab, 'findings', 'suite with open findings opens on Findings');
    assert.match(sheetAudit.effSub, /run @50\b/, 'stale suite keeps run @50 when behind @500');
    assert.equal(sheetAudit.effLocInTop, true, 'non-interactive finding location sits inline in .fw-finding-top');
    assert.ok(sheetAudit.effMinMetricNameW >= 120, `above_goal metric name stays readable, got ${sheetAudit.effMinMetricNameW}px`);
    assert.equal(sheetAudit.effBodyOv320, 0, '320px suite checks sheet has 0px horizontal overflow');
    assert.equal(sheetAudit.taskIdInStrip, true, 'task drawer preserves taskId inline in .fw-drawer-strip');

    // 3. Desktop docked drawer budget + --imp-text-scale: 1.5 / --imp-density: 1.15 proportional scaling without vertical clip.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
    const scaled = await evalJs<{ rowH: number; docOv: number; vClip: string[] }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      v.closeDrawer?.({ emit: false, restoreFocus: false });
      document.documentElement.style.setProperty('--imp-text-scale', '1.5');
      document.documentElement.style.setProperty('--imp-density', '1.15');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const vClip = [];
      let rowH = 0;
      for (const r of v.querySelectorAll('.fw-suite-row')) {
        rowH = Math.max(rowH, Math.round(r.getBoundingClientRect().height));
        const t = r.querySelector('.fw-suite-title');
        const s = r.querySelector('.fw-suite-summary');
        const rg = (el) => { const g = document.createRange(); g.selectNodeContents(el); return g.getBoundingClientRect(); };
        if (rg(t).bottom > rg(s).top + 1) vClip.push(r.dataset.suiteId + ':overlap');
      }
      const docOv = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);
      document.documentElement.style.removeProperty('--imp-text-scale');
      document.documentElement.style.removeProperty('--imp-density');
      return { rowH, docOv, vClip };
    `);
    assert.equal(scaled.docOv, 0, '0px overflow at text-scale 1.5 & density 1.15');
    assert.deepEqual(scaled.vClip, [], 'title and summary never collide at text-scale 1.5');
    assert.ok(scaled.rowH > 48 && scaled.rowH <= Math.ceil(56 * 1.5 * 1.15), `scaled row height proportional: ${scaled.rowH}`);

    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    const dDrawer = await evalJs<{ chromeToPanel: number; contentShare: number; runIconDisplay: string }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      window.dispatchEvent(new Event('resize'));
      v.openDrawer({ kind: 'suite', id: 'arch-semantic' }, null, { emit: false });
      await new Promise((r) => setTimeout(r, 120));
      const dr = v.querySelector('imp-drawer[open]');
      const hr = dr.getBoundingClientRect();
      const visH = Math.min(hr.bottom, window.innerHeight) - Math.max(hr.top, 0);
      const pr = dr.querySelector('.fw-drawer-tabpanel').getBoundingClientRect();
      const ri = v.querySelector('.fw-suite-run-icon');
      return {
        chromeToPanel: Math.round(pr.top - hr.top),
        contentShare: Number(((visH - (pr.top - hr.top)) / visH).toFixed(2)),
        runIconDisplay: ri ? getComputedStyle(ri).display : 'missing',
      };
    `);
    assert.ok(dDrawer.chromeToPanel <= 140, `d1440 suite drawer chrome <= 140px, got ${dDrawer.chromeToPanel}`);
    assert.ok(dDrawer.contentShare >= 0.8, `d1440 suite drawer content share >= 0.8, got ${dDrawer.contentShare}`);
    assert.equal(dDrawer.runIconDisplay, 'none', 'd1440 keeps text-only Run button without duplicate play icon');

    await evalJs(cdp!, `document.documentElement.removeAttribute('data-theme');`);
    assert.deepEqual(cdp!.consoleErrors, []);
    resetNet();
  });

  it('keeps mobile triage sheet and desktop docked drawer scrollable to the last item, touch-expandable, and stable across SSE refreshes', async () => {
    const touchDrag = async (x: number, y0: number, y1: number, steps = 10, stepMs = 14): Promise<void> => {
      await cdp!.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y: y0, id: 1 }] });
      for (let i = 1; i <= steps; i++) {
        const y = Math.round(y0 + ((y1 - y0) * i) / steps);
        await new Promise((r) => setTimeout(r, stepMs));
        await cdp!.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x, y, id: 1 }] });
      }
      await cdp!.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 80));
    };

    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;

    const mkTallHealth = (rev: string, firstSummary: string) => {
      const h = buildHealth(sim) as { suites: Array<Record<string, unknown>> } & Record<string, unknown>;
      h.suites = h.suites.map((s) => {
        if (s['suite_id'] !== 'arch-oss') return s;
        return {
          ...s,
          label: 'Runtime Efficiency (KV-Cache, Landing Time, Quota)',
          metrics: Array.from({ length: 16 }, (_, i) => ({
            id: `eff_m_${i}`,
            label: `Efficiency metric ${i + 1}`,
            value: 10 + i,
            unit: 'ms',
            direction: 'down',
            baseline: 50,
            target: 5,
          })),
          open_violations: Array.from({ length: 14 }, (_, i) => ({
            fingerprint: `fp-eff-${i + 1}`,
            gate_id: `EFF-PROV-${String(i + 1).padStart(2, '0')}`,
            severity: 'warning',
            summary: i === 0 ? firstSummary : `Throttle/retry or TTFT sample ${i + 1} exceeded advisory threshold in window`,
            location: 'telemetry.db:usage_events',
            resolution: {
              binding_id: i === 0 ? 'bind-g10' : `bind-eff-${i + 1}`,
              triage_status: 'pending',
              expected_revision: rev,
            },
          })),
        };
      });
      return h;
    };

    const baseDash = buildDashboard(sim, '6h', 'all', 'all') as { items: Array<Record<string, unknown>>; now_ms: number } & Record<string, unknown>;
    const tallDash = {
      ...baseDash,
      items: [
        ...baseDash.items,
        ...Array.from({ length: 8 }, (_, i) => ({
          id: `task-landed-${i + 1}`,
          title: `Landed change ${i + 1} with extended verification summary line`,
          executor_id: 'impromptu',
          executor_label: 'Impromptu',
          source_id: 'store',
          source_label: 'Store',
          stage: 'landed',
          stage_label: 'Landed',
          is_active: false,
          raw_status: 'done',
          priority: 1,
          stage_age_ms: 60_000 * (i + 1),
          total_age_ms: 600_000,
          batch_tier: 'ui',
          change_ref: `#${600 + i}`,
          url: `/?view=tasks&task=task-landed-${i + 1}`,
        })),
      ],
    };

    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    try {
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-suite-row[data-suite-id="arch-oss"]'))`);
      await evalJs(cdp!, `
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        window.__fwCdp.themeMod.setTheme({ theme: 'terminal-one-dark' }, { persist: false });
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ data: ${JSON.stringify(tallDash)}, health: ${JSON.stringify(mkTallHealth('rv-1', 'Initial finding 1'))} });
        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
      `);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open]')?.dataset.state === 'open'`);
      await evalJs(cdp!, `await new Promise((r) => setTimeout(r, 250));`);

      // 1. Cascade layer & single bounded scroller at 0.55 detent.
      const cascade = await evalJs<Record<string, unknown>>(cdp!, `
        const sh = document.querySelector('imp-flywheel-view imp-sheet[open]');
        const body = sh.querySelector('.fw-drawer-body');
        const scs = getComputedStyle(sh);
        const bcs = getComputedStyle(body);
        const br = body.getBoundingClientRect();
        return {
          detent: sh.activeDetent,
          shOvY: scs.overflowY,
          shObY: scs.overscrollBehaviorY,
          shTa: scs.touchAction,
          bOvX: bcs.overflowX,
          bOvY: bcs.overflowY,
          bTa: bcs.touchAction,
          bTop: Math.round(br.top),
          bBot: Math.round(br.bottom),
          ch: body.clientHeight,
          shH: body.scrollHeight,
          handleTa: getComputedStyle(sh.querySelector('.imp-sheet-handle')).touchAction,
        };
      `);
      assert.equal(cascade['detent'], 0.55);
      assert.equal(cascade['shOvY'], 'clip', `sheet must not be a nested scroller: ${JSON.stringify(cascade)}`);
      assert.equal(cascade['shObY'], 'auto');
      assert.equal(cascade['shTa'], 'auto');
      assert.equal(cascade['bOvX'], 'hidden');
      assert.equal(cascade['bOvY'], 'auto');
      assert.equal(cascade['bTa'], 'pan-y');
      assert.equal(cascade['handleTa'], 'none');
      assert.ok(Number(cascade['bBot']) <= 862, `sheet body bottom must stay <= 862, got ${cascade['bBot']}`);

      // 2. Real touch drags reach the very bottom (Show more CTA) at 0.55 detent.
      const dragY0 = Math.min(820, Number(cascade['bBot']) - 24);
      const dragY1 = Math.max(Number(cascade['bTop']) + 20, dragY0 - 260);
      for (let k = 0; k < 10; k++) {
        await touchDrag(220, dragY0, dragY1, 8, 10);
        const atEnd = await evalJs<boolean>(cdp!, `
          const b = document.querySelector('imp-flywheel-view imp-sheet[open] .fw-drawer-body');
          return b.scrollTop >= b.scrollHeight - b.clientHeight - 2;
        `);
        if (atEnd) break;
      }
      const atBottom = await evalJs<{ st: number; maxSt: number; lastBot: number; moreBot: number }>(cdp!, `
        const b = document.querySelector('imp-flywheel-view imp-sheet[open] .fw-drawer-body');
        const more = b.querySelector('[data-health-action="more-findings"]');
        return {
          st: Math.round(b.scrollTop),
          maxSt: Math.round(b.scrollHeight - b.clientHeight),
          lastBot: Math.round(b.lastElementChild.getBoundingClientRect().bottom),
          moreBot: more ? Math.round(more.getBoundingClientRect().bottom) : -1,
        };
      `);
      assert.ok(atBottom.st > 200 && atBottom.st >= atBottom.maxSt - 2, `touch drag reaches maxScrollTop: ${JSON.stringify(atBottom)}`);
      assert.ok(atBottom.lastBot <= 862 && atBottom.moreBot > 0 && atBottom.moreBot <= 862, `last item & Show more visible at 0.55: ${JSON.stringify(atBottom)}`);

      // Show more preserves scrollTop and lets finding 14 scroll fully into view.
      const afterMore = await evalJs<{ stAfter: number; rows: number; last14Bot: number }>(cdp!, `
        const b = document.querySelector('imp-flywheel-view imp-sheet[open] .fw-drawer-body');
        b.querySelector('[data-health-action="more-findings"]').click();
        const stAfter = Math.round(b.scrollTop);
        b.scrollTop = b.scrollHeight;
        const rows = b.querySelectorAll('.fw-finding-row');
        return {
          stAfter,
          rows: rows.length,
          last14Bot: Math.round(rows[rows.length - 1].getBoundingClientRect().bottom),
        };
      `);
      assert.equal(afterMore.rows, 14);
      assert.ok(Math.abs(afterMore.stAfter - atBottom.st) <= 2, `Show more preserves scrollTop (${atBottom.st} -> ${afterMore.stAfter})`);
      assert.ok(afterMore.last14Bot <= 862, `14th finding visible <= 862, got ${afterMore.last14Bot}`);

      // 3. SSE revalidation is 0 mutations & keeps focused button; hidden rev bump swaps; mid-touch defers; offline keeps scrollTop.
      const stability = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const b = v.querySelector('imp-sheet[open] .fw-drawer-body');
        b.scrollTop = 300;
        const snooze = b.querySelector('.fw-finding-row button[data-finding-action="defer"]');
        snooze.focus({ preventScroll: true });
        let muts = 0;
        const mo = new MutationObserver((rs) => { muts += rs.length; });
        mo.observe(b, { childList: true, subtree: true });
        v.setState({ revalidating: true });
        v.setState({ revalidating: false, data: ${JSON.stringify({ ...tallDash, now_ms: tallDash.now_ms + 2_000 })} });
        await Promise.resolve();
        const idle = { muts, connected: snooze.isConnected, focused: document.activeElement === snooze, st: Math.round(b.scrollTop) };

        // Hidden expected_revision bump swaps with scrollTop preserved.
        v.setState({ health: ${JSON.stringify(mkTallHealth('rv-2', 'Initial finding 1'))} });
        await Promise.resolve();
        const afterRev = { swapped: !snooze.isConnected, st: Math.round(b.scrollTop) };

        // Mid-touch update defers until touchend.
        const row0 = b.querySelector('.fw-finding-row');
        row0.dispatchEvent(new TouchEvent('touchstart', { bubbles: true, touches: [] }));
        v.setState({ health: ${JSON.stringify(mkTallHealth('rv-2', 'Updated mid-touch finding 1'))} });
        const duringTouch = b.textContent.includes('Updated mid-touch finding 1');
        b.scrollTop = 360;
        document.dispatchEvent(new TouchEvent('touchend', { bubbles: true, touches: [] }));
        await new Promise((r) => setTimeout(r, 30));
        const afterTouch = { updated: b.textContent.includes('Updated mid-touch finding 1'), st: Math.round(b.scrollTop) };

        // Offline toggle preserves scrollTop.
        v.setState({ offline: true });
        const offSt = Math.round(b.scrollTop);
        const offDisabled = b.querySelector('[data-drawer-action="run-suite"]')?.disabled === true;
        v.setState({ offline: false });
        const onSt = Math.round(b.scrollTop);
        mo.disconnect();
        return { idle, afterRev, duringTouch, afterTouch, offSt, offDisabled, onSt };
      `);
      assert.deepEqual(stability['idle'], { muts: 0, connected: true, focused: true, st: 300 });
      assert.deepEqual(stability['afterRev'], { swapped: true, st: 300 });
      assert.equal(stability['duringTouch'], false, 'same-key update defers during active touch');
      assert.deepEqual(stability['afterTouch'], { updated: true, st: 360 });
      assert.equal(stability['offSt'], 360);
      assert.equal(stability['offDisabled'], true);
      assert.equal(stability['onSt'], 360);

      // 4. Tab switch, ArrowRight keyboard focus, target switch, close/reopen scroll reset, and un-trapped .fw-drawer-prose.
      const resets = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const b = v.querySelector('imp-sheet[open] .fw-drawer-body');
        b.scrollTop = 400;
        b.querySelector('button[data-suite-tab="checks"]').click();
        const checksSt = Math.round(b.scrollTop);
        const checksScrollable = b.scrollHeight > b.clientHeight;
        const checksTab = b.querySelector('button[data-suite-tab="checks"]');
        checksTab.focus({ preventScroll: true });
        checksTab.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
        const arrowFocused = document.activeElement?.getAttribute('data-suite-tab') ?? '';

        b.querySelector('button[data-suite-tab="findings"]').click();
        b.scrollTop = 420;
        const mkTriage = (bodyText, findingCount = 0) => ({
          bindingId: 'bind-prose', loading: false, error: null, title: 'Tall triage item',
          body: bodyText, sourceName: 'arch-oss', itemKind: 'finding', author: null, url: null,
          labels: [], fileScopes: [], priority: 1, revisionFingerprint: 'rev-1',
          triageStatus: 'pending', decisionReason: null, deferredUntilMs: null,
          executorName: null, externalExecutor: false,
          context: findingCount > 0 ? {
            headline: null, summary: 'Triage summary', whyItMatters: 'Prevents drift',
            findings: Array.from({ length: findingCount }, (_, i) => ({ summary: 'Finding ' + i, location: 'src/f' + i + '.ts', detail: 'Extra detail line ' + i })),
            findingCount, detail: bodyText, scopeLabel: null, recommendation: 'Keep guard',
            downsides: null, caveat: null, acceptHint: null, relatedTaskIds: [],
          } : null,
        });
        v.setState({ triageDetail: mkTriage('line of detail '.repeat(120), 10) });
        v.openDrawer({ kind: 'triage', id: 'bind-prose' }, null, { emit: false });
        const taskSt = Math.round(b.scrollTop);
        const taskScrollable = b.scrollHeight > b.clientHeight;

        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
        b.scrollTop = 380;
        v.closeDrawer({ emit: false, restoreFocus: false });
        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
        const reopenSt = Math.round(b.scrollTop);

        // Triage prose is not a nested scroll trap inside mobile sheet.
        v.setState({ triageDetail: mkTriage('line of detail '.repeat(40)) });
        v.openDrawer({ kind: 'triage', id: 'bind-prose' }, null, { emit: false });
        const prose = b.querySelector('.fw-drawer-prose');
        const pcs = prose ? getComputedStyle(prose) : null;
        const proseSnap = pcs ? { ovY: pcs.overflowY, obY: pcs.overscrollBehaviorY, maxH: pcs.maxBlockSize } : null;
        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
        await new Promise((r) => setTimeout(r, 450));
        const pr = v.querySelector('imp-sheet[open] .imp-sheet-pill').getBoundingClientRect();
        return {
          checksSt, checksScrollable, arrowFocused, taskSt, taskScrollable, reopenSt,
          prose: proseSnap,
          pillPt: { x: Math.round(pr.left + pr.width / 2), y: Math.round(pr.top + pr.height / 2) },
        };
      `);
      assert.equal(resets['checksScrollable'], true);
      assert.equal(resets['checksSt'], 0, 'switching Findings -> Checks resets scrollTop');
      assert.equal(resets['arrowFocused'], 'runs', 'ArrowRight focuses live Runs tab');
      assert.equal(resets['taskScrollable'], true);
      assert.equal(resets['taskSt'], 0, 'switching to tall task drawer resets scrollTop');
      assert.equal(resets['reopenSt'], 0, 'closing and reopening resets scrollTop');
      assert.deepEqual(resets['prose'], { ovY: 'visible', obY: 'auto', maxH: 'none' });

      // 5. Real touch drag on handle pill expands 0.55 -> 0.92.
      const pillPt = resets['pillPt'] as { x: number; y: number };
      await touchDrag(pillPt.x, pillPt.y, pillPt.y - 240, 10, 16);
      const expanded = await evalJs<{ detent: number; bBot: number; lastBot: number }>(cdp!, `
        await new Promise((r) => setTimeout(r, 500));
        const sh = document.querySelector('imp-flywheel-view imp-sheet[open]');
        const b = sh.querySelector('.fw-drawer-body');
        b.scrollTop = b.scrollHeight;
        return {
          detent: sh.activeDetent,
          bBot: Math.round(b.getBoundingClientRect().bottom),
          lastBot: Math.round(b.lastElementChild.getBoundingClientRect().bottom),
        };
      `);
      assert.equal(expanded.detent, 0.92, 'real touch drag expands Flywheel sheet to 0.92');
      assert.ok(expanded.bBot <= 862 && expanded.lastBot <= expanded.bBot);

      // 6. Desktop 1440x900 docked drawer stays bounded to pane height and clears bottombar; closed .fw-scroll is full-bleed.
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(cdp!, `
        window.dispatchEvent(new Event('resize'));
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ section: 'sources' });
      `);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open][pin="docked"]'))`);
      const desk = await evalJs<Record<string, unknown>>(cdp!, `
        await new Promise((r) => setTimeout(r, 350));
        const pane = document.querySelector('#flywheel') ?? document.querySelector('imp-flywheel-view');
        const v = document.querySelector('imp-flywheel-view');
        const dr = v.querySelector('imp-drawer[open][pin="docked"]');
        const sc = v.querySelector('.fw-scroll');
        const bb = document.querySelector('#pane-bottombar');
        dr.scrollTop = dr.scrollHeight;
        const pr = pane.getBoundingClientRect();
        const drr = dr.getBoundingClientRect();
        const last = dr.querySelector('.fw-drawer-body').lastElementChild.getBoundingClientRect();
        const padB = parseFloat(getComputedStyle(dr).paddingBottom);
        const openSnap = {
          pane: [Math.round(pr.top), Math.round(pr.bottom), Math.round(pr.left), Math.round(pr.right)],
          dr: [Math.round(drr.top), Math.round(drr.bottom)],
          drCh: dr.clientHeight,
          drSh: dr.scrollHeight,
          scTall: sc.scrollHeight > sc.clientHeight,
          padB,
          lastBot: Math.round(last.bottom),
          bbTop: bb ? Math.round(bb.getBoundingClientRect().top) : 900,
        };
        v.closeDrawer({ emit: false, restoreFocus: false });
        await new Promise((r) => setTimeout(r, 500));
        const sr = sc.getBoundingClientRect();
        const cpr = pane.getBoundingClientRect();
        const closedSnap = [Math.round(sr.top), Math.round(sr.bottom), Math.round(sr.left), Math.round(sr.right)];
        const closedPane = [Math.round(cpr.top), Math.round(cpr.bottom), Math.round(cpr.left), Math.round(cpr.right)];
        return { openSnap, closedSnap, closedPane };
      `);
      const os = desk['openSnap'] as { pane: number[]; dr: number[]; drCh: number; drSh: number; padB: number; lastBot: number; bbTop: number };
      assert.ok(os.dr[0]! >= os.pane[0]! - 1 && os.dr[1]! <= os.pane[1]! + 1 && os.dr[1]! <= 900, `docked drawer bounded to pane: ${JSON.stringify(os)}`);
      assert.ok(os.drSh > os.drCh, `docked drawer scrolls internally: ${JSON.stringify(os)}`);
      assert.ok(os.padB > 16, `docked drawer padding-block-end wins cascade: ${os.padB}`);
      assert.ok(os.lastBot <= os.bbTop + 1, `docked drawer last child clears bottombar: ${JSON.stringify(os)}`);
      assert.ok((desk['closedPane'] as number[])[1]! >= os.pane[1]!, 'pane expands or stays level once docked drawer closes');
      assert.deepEqual(desk['closedSnap'], desk['closedPane'], 'closed .fw-scroll remains full-bleed inside pane');

      // 7. Docked drawer wheel/touch + short .fw-drawer-prose vertical chaining, and tablet 1024x640 overlay drawer scroll.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 520, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      const proseProbe = await evalJs<{ obX: string; obY: string; nonOv: boolean; drSh: number; drCh: number; stBefore: number; pt: { x: number; y: number } }>(cdp!, `
        window.dispatchEvent(new Event('resize'));
        const v = document.querySelector('imp-flywheel-view');
        v.setState({
          triageDetail: {
            bindingId: 'bind-prose', loading: false, error: null, title: 'Short prose triage',
            body: 'Concise two-line summary that does not overflow prose cap.',
            sourceName: 'arch-oss', itemKind: 'finding', author: null, url: null,
            labels: [], fileScopes: [], priority: 1, revisionFingerprint: 'rev-2',
            triageStatus: 'pending', decisionReason: null, deferredUntilMs: null,
            executorName: null, externalExecutor: false,
            context: {
              headline: null, summary: 'Short prose triage', whyItMatters: 'Keeps vertical scroll chaining intact',
              findings: Array.from({ length: 12 }, (_, i) => ({ summary: 'Finding ' + i, location: 'src/f' + i + '.ts', detail: 'Extra detail text ' + i })),
              findingCount: 12, detail: 'Concise two-line summary that does not overflow prose cap.',
              scopeLabel: null, recommendation: 'Keep guard', downsides: null, caveat: null,
              acceptHint: null, relatedTaskIds: [],
            },
          },
        });
        v.openDrawer({ kind: 'triage', id: 'bind-prose' }, null, { emit: false });
        await new Promise((r) => setTimeout(r, 350));
        const dr = v.querySelector('imp-drawer[open][pin="docked"]');
        const prose = dr.querySelector('.fw-drawer-prose');
        prose.scrollIntoView({ block: 'center' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const pcs = getComputedStyle(prose);
        const pr = prose.getBoundingClientRect();
        return {
          obX: pcs.overscrollBehaviorX,
          obY: pcs.overscrollBehaviorY,
          nonOv: prose.scrollHeight <= prose.clientHeight,
          drSh: dr.scrollHeight,
          drCh: dr.clientHeight,
          stBefore: dr.scrollTop,
          pt: { x: Math.round(pr.left + pr.width / 2), y: Math.round(pr.top + pr.height / 2) },
        };
      `);
      assert.equal(proseProbe.obX, 'contain');
      assert.equal(proseProbe.obY, 'auto', 'desktop .fw-drawer-prose must chain vertical scroll');
      assert.equal(proseProbe.nonOv, true);
      assert.ok(proseProbe.drSh > proseProbe.drCh + 40, `docked task drawer must overflow at 520px: ${JSON.stringify(proseProbe)}`);
      const proseDelta = proseProbe.stBefore + proseProbe.drCh + 40 < proseProbe.drSh ? 200 : -200;
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: proseProbe.pt.x, y: proseProbe.pt.y, deltaX: 0, deltaY: proseDelta });
      await new Promise((r) => setTimeout(r, 140));
      const proseWheelSt = await evalJs<number>(cdp!, `return document.querySelector('imp-flywheel-view imp-drawer[open][pin="docked"]').scrollTop;`);
      assert.ok(
        proseDelta > 0 ? proseWheelSt > proseProbe.stBefore + 20 : proseWheelSt < proseProbe.stBefore - 20,
        `wheel over non-overflowing .fw-drawer-prose must scroll docked drawer: ${proseProbe.stBefore} -> ${proseWheelSt} (delta=${proseDelta})`,
      );

      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 640, deviceScaleFactor: 1, mobile: false });
      await evalJs(cdp!, `
        window.dispatchEvent(new Event('resize'));
        const v = document.querySelector('imp-flywheel-view');
        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
      `);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]:not([pin="docked"])[data-state="open"]'))`);
      const ovGeom = await evalJs<{ ch: number; sh: number; edgeTa: string; pt: { x: number; y: number } }>(cdp!, `
        await new Promise((r) => setTimeout(r, 300));
        const dr = document.querySelector('imp-flywheel-view imp-drawer[open]:not([pin="docked"])');
        dr.scrollTop = 0;
        const r = dr.getBoundingClientRect();
        return {
          ch: dr.clientHeight,
          sh: dr.scrollHeight,
          edgeTa: getComputedStyle(dr.querySelector('.imp-drawer-edge')).touchAction,
          pt: { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height * 0.65) },
        };
      `);
      assert.equal(ovGeom.edgeTa, 'pan-y', 'overlay .fw-detail-drawer edge keeps touch-action: pan-y');
      assert.ok(ovGeom.sh > ovGeom.ch + 100, `overlay drawer must overflow: ${JSON.stringify(ovGeom)}`);
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: ovGeom.pt.x, y: ovGeom.pt.y, deltaX: 0, deltaY: 240 });
      await new Promise((r) => setTimeout(r, 140));
      const ovWheelSt = await evalJs<number>(cdp!, `return document.querySelector('imp-flywheel-view imp-drawer[open]:not([pin="docked"])').scrollTop;`);
      assert.ok(ovWheelSt > 40, `wheel must scroll overlay .fw-detail-drawer, got ${ovWheelSt}`);
      await evalJs(cdp!, `
        document.querySelector('imp-flywheel-view imp-drawer[open]:not([pin="docked"])').scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await touchDrag(ovGeom.pt.x, ovGeom.pt.y, ovGeom.pt.y - 200, 8, 14);
      const ovTouch = await evalJs<{ st: number; lastBot: number }>(cdp!, `
        const dr = document.querySelector('imp-flywheel-view imp-drawer[open]:not([pin="docked"])');
        const st = dr.scrollTop;
        dr.scrollTop = dr.scrollHeight;
        const lastBot = Math.round(dr.querySelector('.fw-drawer-body').lastElementChild.getBoundingClientRect().bottom);
        return { st, lastBot };
      `);
      assert.ok(ovTouch.st > 40, `touch must scroll overlay .fw-detail-drawer, got ${ovTouch.st}`);
      assert.ok(ovTouch.lastBot <= 640, `overlay drawer last child reachable at maxScrollTop: ${ovTouch.lastBot}`);
      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      resetNet();
    }
  });

  it('renders structured shift-left triage context, untrusted escaping, and legacy fallback in drawer at 375/443/1440 LTR & RTL', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    const shotsDir = process.env['IMP_SHOTS_DIR'] || '';
    if (shotsDir) mkdirSync(shotsDir, { recursive: true });
    triageItemsOverride = [
      {
        binding_id: 'bind-sl-1',
        title: '[shift-left:boundary] legacy title',
        body_preview: 'Problem: fallback',
        source_name: 'shift_left',
        source_label: 'Shift-left',
        item_kind: 'shift_left_ratchet',
        kind_label: 'Recurring defect',
        trusted_author: true,
        priority: 1,
        triage_status: 'pending',
        revision_fingerprint: 'shift_left:rev-1',
        file_scopes: ['tools/verify/doctor.sh', 'tools/eval/'],
        context: {
          headline: '2 review rejections tagged "boundary"',
          summary: 'task-159 (Plugin scaffold) · task-496 (Runtime audit)',
          why_it_matters: '2 occurrences hit the threshold of 2 in a 14-day window.',
          recommendation: 'Check for one shared contract or close with resolution="no_code" or resolution="already_shipped".',
          downsides: 'Broad boundary regexes trigger false positives and add verifier bloat, runtime, and merge friction.',
          caveat: 'No concrete guard is drafted yet. Sampled tasks span disjoint areas and may be unrelated bugs.',
          scope_label: 'Candidate targets: tools/verify/doctor.sh, tools/eval/',
          finding_count: 2,
          findings: [
            { summary: 'task-159 · Plugin scaffold', location: 'docs, verifiers · done', detail: '(1) widget.toml.tmpl:3 emits dotted kind' },
            { summary: 'task-496 · Runtime audit', location: 'agent, packages/acp · done', detail: '(P1-1) bare binary_path bypasses probe\n(P1-2) stop races teardown' },
          ],
          related_task_ids: ['task-159', 'task-496'],
          accept_hint: 'Creates a P1 task in imp::flywheel to check for a shared root cause first.',
        },
      },
      {
        binding_id: 'bind-ext-1',
        title: 'External <img src=x onerror=alert(1)>',
        body_preview: 'References task-159',
        source_name: 'github',
        item_kind: 'issue',
        trusted_author: false,
        priority: 2,
        triage_status: 'pending',
        revision_fingerprint: 'ext-1',
        context: {
          downsides: '<img src=x onerror=alert(1)> \u202E',
          related_task_ids: ['task-159'],
        },
      },
      {
        binding_id: 'bind-legacy-1',
        title: 'Legacy item without context',
        body_preview: 'Plain legacy evidence referencing task-221',
        source_name: 'health:arch-oss',
        item_kind: 'health_finding',
        trusted_author: true,
        priority: 2,
        triage_status: 'pending',
        revision_fingerprint: 'leg-1',
      },
    ];
    try {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-suite-row[data-suite-id="arch-oss"]'))`);
      await evalJs(cdp!, `
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        window.__fwCdp.themeMod.setTheme({ theme: 'terminal-one-dark' }, { persist: false });
        document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-sl-1' });
      `);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view [data-part="fw-triage-downsides"]'))`);

      const snap = await evalJs<{
        prob: string; rec: string; down: string; findings: number; chips: string[];
      }>(cdp!, `
        const host = document.querySelector('imp-flywheel-view imp-sheet[open], imp-flywheel-view imp-drawer[open]');
        return {
          prob: host.querySelector('[data-part="fw-triage-problem"]')?.textContent ?? '',
          rec: host.querySelector('[data-part="fw-triage-recommendation"]')?.textContent ?? '',
          down: host.querySelector('[data-part="fw-triage-downsides"]')?.textContent ?? '',
          findings: host.querySelectorAll('[data-part="fw-triage-findings"] .fw-finding-row').length,
          chips: [...host.querySelectorAll('.fw-link-chip')].map((b) => b.textContent),
        };
      `);
      assert.ok(snap.prob.includes('Plugin scaffold') && snap.prob.includes('stop races teardown'));
      assert.ok(snap.rec.includes('Proposed guard') && snap.rec.includes('no_code'));
      assert.ok(snap.down.includes('Downsides & trade-offs') && snap.down.includes('false positives') && snap.down.includes('disjoint areas'));
      assert.equal(snap.findings, 2);
      assert.deepEqual(snap.chips, ['task-159', 'task-496']);

      for (const vp of [
        { w: 443, h: 862, dpr: 2, mobile: true },
        { w: 375, h: 812, dpr: 2, mobile: true },
        { w: 1440, h: 900, dpr: 1, mobile: false },
      ]) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: vp.dpr, mobile: vp.mobile });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: vp.mobile });
        for (const dir of ['ltr', 'rtl'] as const) {
          await evalJs(cdp!, `
            document.documentElement.dir = '${dir}';
            await new Promise((r) => setTimeout(r, 120));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          `);
          await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open] [data-part="fw-triage-downsides"], imp-flywheel-view imp-drawer[open] [data-part="fw-triage-downsides"]'))`);
          const g = await evalJs<{ docOv: number; bodyOv: number; small: string[] }>(cdp!, `
            const host = document.querySelector('imp-flywheel-view imp-sheet[open], imp-flywheel-view imp-drawer[open]');
            const body = host.querySelector('.fw-drawer-body');
            const small = [];
            if (${vp.mobile}) {
              for (const b of body.querySelectorAll('button[data-triage-action], .fw-link-chip')) {
                const r = b.getBoundingClientRect();
                if (r.width === 0 && r.height === 0) continue;
                if (r.height < 43.5 || r.width < 43.5) small.push((b.className || 'btn') + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
              }
            }
            return {
              docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
              bodyOv: body.scrollWidth - body.clientWidth,
              small,
            };
          `);
          const tag = `fw-sl-${vp.w}-${dir}`;
          assert.ok(g.docOv <= 0, `${tag} docOv=${g.docOv}`);
          assert.ok(g.bodyOv <= 0, `${tag} bodyOv=${g.bodyOv}`);
          assert.deepEqual(g.small, [], `${tag} small=${g.small.join(',')}`);
          if (shotsDir && dir === 'ltr' && (vp.w === 443 || vp.w === 1440)) {
            const { data } = await cdp!.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
            writeFileSync(resolve(shotsDir, `${tag}.png`), Buffer.from(data, 'base64'));
          }
        }
      }

      // Untrusted item escapes HTML/bidi and renders zero task-link chips.
      await evalJs(cdp!, `
        document.documentElement.dir = 'ltr';
        document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-ext-1' });
      `);
      await waitFor(cdp!, `(document.querySelector('imp-flywheel-view imp-drawer[open] [data-part="fw-triage-downsides"]')?.textContent ?? '').includes('202E')`);
      const ext = await evalJs<{ text: string; imgs: number; chips: number }>(cdp!, `
        const host = document.querySelector('imp-flywheel-view imp-drawer[open]');
        return {
          text: host.querySelector('[data-part="fw-triage-downsides"]')?.textContent ?? '',
          imgs: host.querySelectorAll('img').length,
          chips: host.querySelectorAll('.fw-link-chip').length,
        };
      `);
      assert.ok(ext.text.includes('<img src=x onerror=alert(1)>') && ext.text.includes('\\u{202E}'));
      assert.equal(ext.imgs, 0);
      assert.equal(ext.chips, 0);

      // Legacy item without context falls back to body_preview + task chip.
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-legacy-1' });`);
      await waitFor(cdp!, `(document.querySelector('imp-flywheel-view imp-drawer[open] .fw-drawer-prose')?.textContent ?? '').includes('Plain legacy evidence')`);
      const leg = await evalJs<{ hasRec: boolean; hasDown: boolean; chips: string[] }>(cdp!, `
        const host = document.querySelector('imp-flywheel-view imp-drawer[open]');
        return {
          hasRec: Boolean(host.querySelector('[data-part="fw-triage-recommendation"]')),
          hasDown: Boolean(host.querySelector('[data-part="fw-triage-downsides"]')),
          chips: [...host.querySelectorAll('.fw-link-chip')].map((b) => b.textContent),
        };
      `);
      assert.equal(leg.hasRec, false);
      assert.equal(leg.hasDown, false);
      assert.deepEqual(leg.chips, ['task-221']);
      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await evalJs(cdp!, `document.documentElement.dir = 'ltr';`);
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      resetNet();
    }
  });

  it('task-512: pins Flywheel bands, nested Sources/Executors & detail drawer headers across 1440/443/375, LTR/RTL, light/dark & iOS without clipping .fw-band0', async () => {
    resetNet();
    cdp!.consoleErrors.length = 0;
    try {
      for (const vp of [
        { w: 1440, h: 900, mobile: false, dir: 'ltr', scheme: 'dark', ios: false },
        { w: 443, h: 862, mobile: true, dir: 'ltr', scheme: 'light', ios: true },
        { w: 375, h: 812, mobile: true, dir: 'rtl', scheme: 'dark', ios: false },
      ] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: 1, mobile: vp.mobile });
        await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&section=sources` });
        await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-health-head'))`);
        const probe = await evalJs<{
          inMain: boolean; srcStuck: string; srcFolded: string; grpStuck: string; grpTrail: string;
          grpBeforeContent: string; grpBeforePos: string; srcBg: string; srcBorder: string;
          b0Z: number; l1Z: number; b0Bot: number; srcTop: number;
          anchored: boolean; scrollTop: number; maxSt: number;
          docOv: number; scrOv: number;
        }>(cdp!, `
          const r = document.documentElement;
          r.dir = ${JSON.stringify(vp.dir)};
          r.dataset.scheme = ${JSON.stringify(vp.scheme)};
          r.style.colorScheme = ${JSON.stringify(vp.scheme)};
          if (${vp.ios}) { r.dataset.impHost = 'ios'; r.style.setProperty('--imp-reserve-top', '24px'); }
          else { delete r.dataset.impHost; r.style.removeProperty('--imp-reserve-top'); }
          window.dispatchEvent(new Event('resize'));
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

          const v = document.querySelector('imp-flywheel-view');
          const sc = v.querySelector('.fw-scroll');
          const b0 = v.querySelector('.fw-band0');
          const srcCard = v.querySelector('.fw-sources-card');
          const srcToggle = srcCard.querySelector('.fw-fold-toggle');
          if (srcToggle.getAttribute('aria-expanded') !== 'true') {
            srcToggle.click();
            await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          } else {
            srcToggle.click();
            srcToggle.click();
            await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          }
          // Ensure enough vertical height inside the first stack group to scroll past & fold Sources.
          const srcGrp = srcCard.querySelector('.fw-stack-group');
          const pad = document.createElement('div');
          pad.style.blockSize = '1200px';
          (srcGrp || srcCard.querySelector('.fw-sources-body')).append(pad);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

          const relTop = (el) => el.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop;
          sc.scrollTop = Math.max(120, relTop(srcGrp || srcCard) + 60);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const srcStuck = srcToggle.dataset.impStickyStuck || '';
          const srcFolded = srcToggle.dataset.impStickyFolded || '';
          const srcGrpHead = srcCard.querySelector('.fw-stack-heading');
          const grpStuck = srcGrpHead?.dataset.impStickyStuck || '';
          const grpTrail = srcGrpHead?.dataset.impStickyTrail || '';
          const grpBefore = srcGrpHead ? getComputedStyle(srcGrpHead, '::before') : null;
          const grpBeforeContent = grpBefore?.content ?? '';
          const grpBeforePos = grpBefore?.position ?? '';
          const activeHead = srcFolded === 'true' && srcGrpHead ? srcGrpHead : srcToggle;
          const sCs = getComputedStyle(activeHead);
          const srcBg = sCs.backgroundColor;
          const srcBorder = sCs.borderBottomWidth;
          const b0Cs = getComputedStyle(b0);
          const b0Z = Number.parseInt(b0Cs.zIndex, 10) || 0;
          const l1Z = Number.parseInt(sCs.zIndex, 10) || 0;
          const b0Bot = Math.round(b0.getBoundingClientRect().bottom);
          const activeTop = Math.round(activeHead.getBoundingClientRect().top);

          const beforeSt = sc.scrollTop;
          srcToggle.click();
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const anchored = sc.scrollTop < beforeSt;
          pad.remove();

          return {
            inMain: Boolean(v.closest('[data-slot="main"]')),
            srcStuck, srcFolded, grpStuck, grpTrail, grpBeforeContent, grpBeforePos, srcBg, srcBorder,
            b0Z, l1Z, b0Bot, srcTop: activeTop, anchored,
            scrollTop: beforeSt, maxSt: sc.scrollHeight - sc.clientHeight,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scrOv: sc.scrollWidth - sc.clientWidth,
          };
        `);
        if (vp.mobile) {
          assert.equal(probe.srcFolded, 'true', `${vp.w}x${vp.h}: parent Sources & Executors folds under nested group (${JSON.stringify(probe)})`);
          assert.equal(probe.grpStuck, 'true', `${vp.w}x${vp.h}: nested Sources heading pins on scroll (${JSON.stringify(probe)})`);
          assert.equal(probe.grpTrail, 'Sources & Executors', `${vp.w}x${vp.h}: folded breadcrumb trail is clean`);
          assert.ok(probe.grpBeforeContent.includes('\u203a'), `${vp.w}x${vp.h}: folded ::before breadcrumb preserved (got ${probe.grpBeforeContent})`);
          assert.equal(probe.grpBeforePos, 'static', `${vp.w}x${vp.h}: iOS mask must not override folded ::before position`);
          if (vp.ios) assert.equal(probe.inMain, true, 'iOS probe runs inside [data-slot="main"]');
          assert.ok(probe.b0Z > probe.l1Z, `${vp.w}x${vp.h}: .fw-band0 z-index (${probe.b0Z}) > stuck header (${probe.l1Z})`);
          assert.ok(probe.srcTop >= probe.b0Bot - 2, `${vp.w}x${vp.h}: stuck header (${probe.srcTop}) sits below .fw-band0 (${probe.b0Bot}) | ${JSON.stringify(probe)}`);
        } else {
          assert.equal(probe.srcStuck, 'true', `${vp.w}x${vp.h}: Sources & Executors pins on scroll (${JSON.stringify(probe)})`);
        }
        assert.notEqual(probe.srcBg, 'rgba(0, 0, 0, 0)', `${vp.w}x${vp.h}: opaque sticky bg`);
        assert.notEqual(probe.srcBorder, '0px', `${vp.w}x${vp.h}: stuck divider present`);
        assert.equal(probe.anchored, true, `${vp.w}x${vp.h}: collapse-while-stuck anchors scroll`);
        assert.equal(probe.docOv, 0, `${vp.w}x${vp.h}: 0px doc overflow`);
        assert.equal(probe.scrOv, 0, `${vp.w}x${vp.h}: 0px scroller overflow`);

        // Suite detail .fw-suite-head must be tracked & stick on both desktop drawer and mobile <imp-sheet>,
        // and fold cleanly when scrolling into an open .fw-baseline-wrap disclosure.
        if (vp.w === 1440 || vp.w === 443) {
          const hostSel = vp.mobile ? 'imp-flywheel-view imp-sheet[open]' : 'imp-flywheel-view imp-drawer[open]';
          await evalJs(cdp!, `document.querySelector('imp-flywheel-view').openDrawer({ kind: 'suite', id: 'arch-vendor' }, null, { emit: false });`);
          await waitFor(cdp!, `Boolean(document.querySelector('${hostSel}[data-state="open"] .fw-suite-head'))`);
          const suiteProbe = await evalJs<{
            bodyMarked: boolean; parentMarked: boolean; suiteStuck: string; suiteZ: string;
            suiteTopDelta: number; suiteBg: string; hostBg: string;
            baseStuck: string; suiteFolded: string; baseTrail: string;
            hasBtn: boolean;
          }>(cdp!, `
            const raf2 = () => new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
            const host = document.querySelector(${JSON.stringify(hostSel)});
            const body = host.querySelector('.fw-drawer-body');
            const fTab = body.querySelector('button[data-suite-tab="findings"]');
            if (fTab && fTab.getAttribute('aria-selected') !== 'true') { fTab.click(); await raf2(); }
            const bBtn0 = body.querySelector('button[data-health-action="toggle-baseline"]');
            if (bBtn0 && bBtn0.getAttribute('aria-expanded') !== 'true') { bBtn0.click(); await raf2(); }
            const sc = ${vp.mobile} ? body : host;
            const head = body.querySelector('.fw-suite-head');
            const bWrap = body.querySelector('.fw-baseline-wrap');
            const bBtn = bWrap?.querySelector(':scope > .fw-disclosure-btn');
            const prePad = document.createElement('div');
            prePad.style.blockSize = '300px';
            bWrap.before(prePad);
            const inPad = document.createElement('div');
            inPad.style.blockSize = '1000px';
            bWrap.append(inPad);
            await raf2();

            const relTop = (el) => el.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop;
            sc.scrollTop = Math.max(40, relTop(head.parentElement) + 80);
            await raf2();
            const hCs = getComputedStyle(head);
            const suiteStuck = head.dataset.impStickyStuck || '';
            const suiteZ = head.style.getPropertyValue('--_sticky-z');
            const suiteTopDelta = Math.round(head.getBoundingClientRect().top - sc.getBoundingClientRect().top);
            const suiteBg = hCs.backgroundColor;
            const hostBg = getComputedStyle(host).backgroundColor;

            sc.scrollTop = Math.max(0, relTop(bWrap) + 80);
            await raf2();
            const baseStuck = bBtn?.dataset.impStickyStuck || '';
            const suiteFolded = head.dataset.impStickyFolded || '';
            const baseTrail = bBtn?.dataset.impStickyTrail || '';

            sc.scrollTop = Math.max(40, relTop(head.parentElement) + 80);
            await raf2();
            const btn = head.querySelector('button:not([disabled])');
            if (btn) {
              const s = document.createElement('button');
              s.id = '__fw-fv-s';
              s.style.cssText = 'position:fixed;inset-inline-start:0;inset-block-start:0;inline-size:1px;block-size:1px;opacity:0;';
              btn.before(s);
              s.focus({ preventScroll: true });
            }
            return {
              bodyMarked: body.hasAttribute('data-imp-sticky-section'),
              parentMarked: Boolean(head.parentElement && head.parentElement !== body && head.parentElement.hasAttribute('data-imp-sticky-section')),
              suiteStuck, suiteZ, suiteTopDelta, suiteBg, hostBg,
              baseStuck, suiteFolded, baseTrail, hasBtn: Boolean(btn),
            };
          `);
          if (suiteProbe.hasBtn) {
            await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
            await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
            const fv = await evalJs<{ matches: boolean; oo: number }>(cdp!, `
              const s = document.getElementById('__fw-fv-s');
              const btn = s?.nextElementSibling;
              s?.remove();
              return { matches: Boolean(btn?.matches(':focus-visible')), oo: btn ? Number.parseFloat(getComputedStyle(btn).outlineOffset) : 99 };
            `);
            assert.equal(fv.matches, true, `${vp.w}x${vp.h}: suite head button matches :focus-visible`);
            assert.ok(fv.oo <= 0, `${vp.w}x${vp.h}: suite head button outline-offset <= 0 (got ${fv.oo})`);
          }
          await evalJs(cdp!, `document.querySelector('imp-flywheel-view').closeDrawer({ emit: false, restoreFocus: false });`);
          assert.equal(suiteProbe.bodyMarked, false, `${vp.w}x${vp.h}: .fw-drawer-body itself must not carry data-imp-sticky-section`);
          assert.equal(suiteProbe.parentMarked, true, `${vp.w}x${vp.h}: .fw-suite-head wrapped in child sticky section`);
          assert.equal(suiteProbe.suiteStuck, 'true', `${vp.w}x${vp.h}: .fw-suite-head pins on scroll (${JSON.stringify(suiteProbe)})`);
          assert.ok(suiteProbe.suiteZ.length > 0, `${vp.w}x${vp.h}: .fw-suite-head receives --_sticky-z`);
          assert.ok(Math.abs(suiteProbe.suiteTopDelta) <= 2, `${vp.w}x${vp.h}: .fw-suite-head pinned at scroller top (delta=${suiteProbe.suiteTopDelta})`);
          assert.equal(suiteProbe.suiteBg, suiteProbe.hostBg, `${vp.w}x${vp.h}: .fw-suite-head bg matches drawer/sheet surface`);
          assert.equal(suiteProbe.baseStuck, 'true', `${vp.w}x${vp.h}: open .fw-baseline-wrap button pins (${JSON.stringify(suiteProbe)})`);
          assert.equal(suiteProbe.suiteFolded, 'true', `${vp.w}x${vp.h}: .fw-suite-head folds behind open baseline-wrap instead of overlapping`);
          assert.equal(suiteProbe.baseTrail, 'Vendor Architecture', `${vp.w}x${vp.h}: baseline-wrap shows suite title trail`);
        }
      }
      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await evalJs(cdp!, `const r = document.documentElement; r.dir = 'ltr'; delete r.dataset.impHost; r.style.removeProperty('--imp-reserve-top');`).catch(() => {});
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }).catch(() => {});
      resetNet();
    }
  });

  it('S5b: 5 primary nav items, standalone ?view=flywheel (nav=none), enriched suites/retired/detail/linked_open_tasks -> Tasks WorkDrawer, 2-tab Tasks & stale tab=health cleanup (1440x900, 851x785, 443x862 dark/light)', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    const longDetail = 'Measured from /var/lib/imp/store.db:tasks — p95 queue wait climbed from 14s to 68s across 42 consecutive dispatches while two workers waited on shared build artifacts. Full diagnostic detail must stay unclipped and readable inside the Project Health suite drawer.';
    healthTransform = (payload, u) => {
      const inc = u.searchParams.get('include_retired') === '1';
      const suites = (payload['suites'] as Array<Record<string, unknown>>) ?? [];
      const active = suites.filter((s) => s['configured'] !== false && s['retired'] !== true);
      const retired = suites.filter((s) => s['configured'] === false || s['retired'] === true);
      for (const s of active) {
        if (s['suite_id'] === 'arch-oss') {
          const ov = (s['open_violations'] as Array<Record<string, unknown>>) ?? [];
          if (ov[0]) {
            ov[0]['summary'] = 'Slow queue in /var/lib/imp/store.db';
            ov[0]['detail'] = longDetail;
            ov[0]['linked_task_ids'] = ['task-6714', 'task-6720'];
            ov[0]['linked_open_tasks'] = [
              { id: 'task-6714', title: 'Wire docked detail drawer & sync DAG edges', status: 'blocked', priority: 1, owner: 'worker4', change_ref: 'pr/418' },
              { id: 'task-6720', title: 'Trim Store queue latency', status: 'in_progress', priority: 2, owner: 'worker2', change_ref: null },
            ];
          }
          s['linked_open_tasks'] = [
            { id: 'task-6714', title: 'Wire docked detail drawer & sync DAG edges', status: 'blocked', priority: 1, owner: 'worker4', change_ref: 'pr/418' },
          ];
        }
      }
      payload['include_retired'] = inc;
      payload['retired_count'] = Math.max(1, retired.length);
      payload['retired_suite_ids'] = retired.length ? retired.map((s) => s['suite_id']) : ['ux-audit-retired'];
      payload['suites'] = inc
        ? [...active, ...(retired.length ? retired : [{ suite_id: 'ux-audit-retired', label: 'Legacy UX Audit', retired: true, configured: false, enabled: false, metrics: [], open_violations: [], history: [] }])]
        : active;
    };
    dashTransform = (payload) => {
      const srcs = (payload['sources'] as Array<Record<string, unknown>>) ?? [];
      if (srcs[0]) srcs[0]['label'] = 'Store · feedback';
    };
    const applyTheme = async (mode: 'dark' | 'light'): Promise<void> => {
      await evalJs(cdp!, `
        if (!document.querySelector('link[href*="terminal-one-dark.css"]')) {
          const lk = document.createElement('link');
          lk.rel = 'stylesheet';
          lk.href = '/theme/themes/terminal-one-dark.css';
          await new Promise((ok, fail) => { lk.onload = ok; lk.onerror = fail; document.head.append(lk); });
        }
        if (${mode === 'dark'}) {
          window.__fwCdp.themeMod.setTheme({ theme: 'terminal-one-dark' }, { persist: false });
          window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        } else {
          window.__fwCdp.themeMod.setTheme({ theme: 'default' }, { persist: false });
          window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'light' });
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
    };
    try {
      // 1. ?view=flywheel&focus=suite:arch-oss renders standalone #flywheel directly
      //    with strictly 1 <imp-flywheel-view>, 5 primary nav items, full detail, linked_open_tasks, & 0 store.db leaks.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/s5b?view=flywheel&focus=suite:arch-oss` });
      await waitFor(cdp!, `(() => {
        const sp = new URL(location.href).searchParams;
        return sp.get('view') === 'flywheel' && !sp.get('tab') && sp.get('focus') === 'suite:arch-oss'
          && Boolean(document.querySelector('#flywheel imp-flywheel-view .fw-linked-task-btn[data-task-id="task-6714"]'));
      })()`);
      await applyTheme('dark');
      await evalJs(cdp!, `
        const st = document.querySelector('[data-action="toggle-sources"]');
        if (st && st.getAttribute('aria-expanded') !== 'true') st.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const d1440 = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('#flywheel imp-flywheel-view');
        const slots = [...document.querySelectorAll('#imp-wb-nav button[data-slot-id]')].map((b) => b.dataset.slotId);
        const rt = v.querySelector('[data-health-action="toggle-retired"]');
        const dr = v.querySelector('imp-drawer[open]');
        const txt = v.textContent ?? '';
        return {
          slots,
          fwCount: document.querySelectorAll('imp-flywheel-view').length,
          hasEmbeddedAttr: v.hasAttribute('data-embedded'),
          hasNeedsYou: Boolean(v.querySelector('[data-band="needs-you"], .fw-attention-row')),
          hasAutoFix: Boolean(v.querySelector('[data-band="auto-fixing"], .fw-autofix-row')),
          retiredBtnText: rt && !rt.hidden ? rt.textContent?.trim() : '',
          retiredPressed: rt?.getAttribute('aria-pressed') ?? '',
          inactiveVisible: v.querySelectorAll('.fw-inactive-row').length,
          hasFullDetail: (dr?.textContent ?? '').includes('Full diagnostic detail must stay unclipped'),
          hasFriendlyStore: (dr?.textContent ?? '').includes('Store · tasks'),
          hasRawStoreDb: txt.includes('store.db'),
          linkedTasks: [...(dr?.querySelectorAll('.fw-linked-task-btn') ?? [])].map((b) => b.dataset.taskId),
          hasBreaker: Boolean(v.querySelector('[data-part="circuit-breaker"]:not([hidden])')),
          overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
        };
      `);
      assert.deepEqual((d1440['slots'] as string[]).slice(0, 5), ['chat', 'brief', 'tasks', 'agents', 'quota']);
      assert.equal((d1440['slots'] as string[]).includes('flywheel'), false, 'zero Flywheel primary-nav item');
      assert.equal(d1440['fwCount'], 1, 'standalone Flywheel mounts strictly 1 <imp-flywheel-view>');
      assert.equal(d1440['hasEmbeddedAttr'], false, 'standalone Flywheel carries no data-embedded attribute');
      assert.equal(d1440['hasNeedsYou'], false);
      assert.equal(d1440['hasAutoFix'], false);
      assert.match(String(d1440['retiredBtnText']), /^Show retired \(\d+\)$/);
      assert.equal(d1440['retiredPressed'], 'false');
      assert.equal(d1440['inactiveVisible'], 0, 'retired suites hidden by default');
      assert.equal(d1440['hasFullDetail'], true, 'finding full detail rendered');
      assert.equal(d1440['hasFriendlyStore'], true, 'friendly Store · tasks label rendered');
      assert.equal(d1440['hasRawStoreDb'], false, 'zero raw store.db paths');
      assert.ok((d1440['linkedTasks'] as string[]).includes('task-6714'));
      assert.ok((d1440['linkedTasks'] as string[]).includes('task-6720'));
      assert.equal(d1440['hasBreaker'], true, 'circuit breaker control present in Sources & Executors');
      assert.equal(d1440['overflow'], 0);
      await saveShot(cdp!, 's5b_1440x900_dark_health_drawer');

      // 2. Clicking linked_open_tasks navigates to /?view=tasks&task=<id> (no tab=health, strictly 2 Tasks tabs).
      await evalJs(cdp!, `document.querySelector('#flywheel imp-flywheel-view .fw-linked-task-btn[data-task-id="task-6714"]').click();`);
      await waitFor(cdp!, `(() => {
        const sp = new URL(location.href).searchParams;
        return sp.get('view') === 'tasks' && sp.get('tab') !== 'health' && sp.get('task') === 'task-6714'
          && !document.querySelector('#pane-tasks imp-flywheel-view')
          && (document.querySelector('#pane-tasks-detail')?.textContent ?? '').includes('Wire docked detail drawer');
      })()`);
      await evalJs(cdp!, `await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      // Topbar hides view tabs at breadcrumb depth > 1 (task detail open); step 2c verifies depth-1 topbar tabs.
      const tasksTabs = await evalJs<{ hasHealthTopTab: boolean; soloIds: string[] }>(cdp!, `
        const top = [...document.querySelectorAll('#pane-topbar [role="tab"]')];
        const solo = [...document.querySelectorAll('#pane-tasks .imp-tasks-solo-tab')].map((b) => b.dataset.tabId || '');
        return { hasHealthTopTab: top.some((b) => b.dataset.tabId === 'health' || (b.textContent ?? '').trim() === 'Health'), soloIds: solo };
      `);
      assert.deepEqual(tasksTabs, { hasHealthTopTab: false, soloIds: ['pipeline', 'explore'] });
      await saveShot(cdp!, 's5b_1440x900_dark_workdrawer');

      // 2b. Stale ?view=tasks&tab=health&task=task-6714 replace-normalizes to pipeline even with Flywheel enabled,
      //     clearing focus/executor/source/section while preserving task=task-6714 and not prefilling New Task.
      await evalJs(cdp!, `await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'tasks', tab: 'health', window: '24h', focus: 'suite:arch-oss', executor: 'local', source: 'feedback', section: 'sources', task: 'task-6714' });`);
      await waitFor(cdp!, `(() => {
        const sh = document.querySelector('#pane-tasks .imp-tasks-shell');
        const sp = new URL(location.href).searchParams;
        return Boolean(sh) && sh.dataset.tab === 'pipeline' && sp.get('view') === 'tasks'
          && sp.get('tab') === 'pipeline' && sp.get('task') === 'task-6714'
          && !sp.get('focus') && !sp.get('executor') && !sp.get('source') && !sp.get('section')
          && !document.querySelector('#pane-tasks [data-tab-id="health"]');
      })()`);
      const createPrefill = await evalJs<{ parent: string; area: string }>(cdp!, `
        const btn = document.querySelector('#pane-tasks .imp-tasks-new-btn');
        btn.click();
        await new Promise((r) => requestAnimationFrame(r));
        const p = document.querySelector('input[placeholder="Optional parent task ID"]');
        const a = document.querySelector('input[placeholder="e.g. ui, store, tasks"]');
        const out = { parent: p ? p.value : 'MISSING', area: a ? a.value : 'MISSING' };
        p?.closest('imp-dialog')?.close?.();
        return out;
      `);
      assert.deepEqual(createPrefill, { parent: '', area: '' }, 'New Task after stale tab=health must not prefill suite focus');

      // 2c. Capture & verify 2-tab Tasks top bar (Pipeline | Explore) at 1440x900, 443x862, and 375x812 with Flywheel enabled.
      await evalJs(cdp!, `await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'tasks', tab: 'pipeline', task: '' });`);
      await waitFor(cdp!, `!new URL(location.href).searchParams.get('task')`);
      for (const [w, h, mobile, dpr] of [
        [1440, 900, false, 1],
        [443, 862, true, 2],
        [375, 812, true, 2],
      ] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: dpr, mobile });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
        for (const mode of ['dark', 'light'] as const) {
          await applyTheme(mode);
          const tb = await evalJs<{ labels: string[]; overflow: number; minH: number }>(cdp!, `
            window.dispatchEvent(new Event('resize'));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const tabs = [...document.querySelectorAll('#pane-topbar [role="tab"]')].filter((b) => !b.hidden && b.getBoundingClientRect().width > 0);
            const heights = tabs.map((b) => {
              const r = b.getBoundingClientRect();
              const af = getComputedStyle(b, '::after');
              const ah = af.content !== 'none' ? parseFloat(af.height) || 0 : 0;
              return Math.max(r.height, ah);
            });
            return {
              labels: tabs.map((b) => (b.textContent ?? '').trim()),
              overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
              minH: heights.length ? Math.min(...heights) : 0,
            };
          `);
          assert.deepEqual(tb.labels, ['Pipeline', 'Explore'], `Tasks ${w}x${h} ${mode} strictly 2 tabs`);
          assert.equal(tb.overflow, 0, `Tasks ${w}x${h} ${mode} 0px overflow`);
          if (mobile) assert.ok(tb.minH >= 44, `Tasks ${w}x${h} ${mode} coarse tab hit height ${tb.minH} >= 44`);
          if (w !== 375) await saveShot(cdp!, `tasks_${w}x${h}_${mode}`);
        }
      }

      // 3. Return to standalone ?view=flywheel (incl. Brief ?view=flywheel&tab=health&focus=rt-eff), toggle Show retired.
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(cdp!, `await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'flywheel', tab: 'health', focus: 'rt-eff' });`);
      await waitFor(cdp!, `(() => { const sp = new URL(location.href).searchParams; return sp.get('view') === 'flywheel' && sp.get('focus') === 'rt-eff' && Boolean(document.querySelector('#flywheel:not([hidden]) imp-flywheel-view')); })()`);
      await evalJs(cdp!, `await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'flywheel', tab: '', focus: '', scope: '' });`);
      await waitFor(cdp!, `(() => {
        const sp = new URL(location.href).searchParams;
        const dr = document.querySelector('#flywheel imp-flywheel-view imp-drawer');
        return sp.get('view') === 'flywheel' && !sp.get('focus') && !sp.get('scope')
          && (!dr || (!dr.hasAttribute('open') && dr.dataset.state === 'closed'));
      })()`);
      await applyTheme('light');
      await evalJs(cdp!, `document.querySelector('#flywheel imp-flywheel-view [data-health-action="toggle-retired"]').click();`);
      await waitFor(cdp!, `document.querySelector('#flywheel imp-flywheel-view [data-health-action="toggle-retired"]')?.getAttribute('aria-pressed') === 'true' && document.querySelectorAll('#flywheel imp-flywheel-view .fw-inactive-row').length >= 1`);
      await evalJs(cdp!, `await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      assert.ok(fwGets.some((g) => g.url.includes('/api/flywheel/health') && g.url.includes('include_retired=1')), 'toggling retired fetches ?include_retired=1');
      await saveShot(cdp!, 's5b_1440x900_light_retired');

      // 4. Foldable 851x785 & Mobile 443x862 across terminal-one-dark + light (0px overflow).
      for (const [w, h, mobile, dpr] of [
        [851, 785, false, 2],
        [443, 862, true, 2],
      ] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: dpr, mobile });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
        for (const mode of ['dark', 'light'] as const) {
          await applyTheme(mode);
          const ov = await evalJs<{ doc: number; sc: number; rawDb: boolean }>(cdp!, `
            window.dispatchEvent(new Event('resize'));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const v = document.querySelector('#flywheel imp-flywheel-view');
            const sc = v.querySelector('.fw-scroll');
            return {
              doc: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
              sc: Math.max(0, sc.scrollWidth - sc.clientWidth),
              rawDb: (v.textContent ?? '').includes('store.db'),
            };
          `);
          assert.equal(ov.doc, 0, `${w}x${h} ${mode} 0px doc overflow`);
          assert.equal(ov.sc, 0, `${w}x${h} ${mode} 0px scroll overflow`);
          assert.equal(ov.rawDb, false, `${w}x${h} ${mode} zero raw store.db`);
          await saveShot(cdp!, `s5b_${w}x${h}_${mode}`);
        }
      }

      // 5. Cold stale ?view=tasks&tab=health (with Flywheel enabled and disabled) normalizes to Pipeline
      //    and never loads or mounts flywheel.
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      for (const routePath of ['/s5b', '/no-flywheel'] as const) {
        await cdp!.send('Page.navigate', { url: `${baseUrl}${routePath}?view=tasks&tab=health&window=24h&focus=suite:arch-oss&executor=local&source=feedback&section=sources` });
        await waitFor(cdp!, `(() => {
          const sh = document.querySelector('#pane-tasks .imp-tasks-shell');
          const sp = new URL(location.href).searchParams;
          return Boolean(sh) && sh.dataset.tab === 'pipeline' && sp.get('tab') === 'pipeline'
            && !sp.get('focus') && !sp.get('executor') && !sp.get('source') && !sp.get('section');
        })()`);
        const audit = await evalJs<{ healthTabPresent: boolean; fwMounted: boolean; fwLoaded: boolean; navHasFw: boolean }>(cdp!, `
          const btns = [...document.querySelectorAll('#pane-topbar button, #pane-topbar [role="tab"], #pane-tasks [role="tab"]')];
          const healthTabPresent = btns.some((b) => (b.textContent ?? '').trim() === 'Health' || b.dataset.tabId === 'health');
          const fwLoaded = performance.getEntriesByType('resource').some((e) => e.name.includes('/plugin-assets/flywheel/'));
          return {
            healthTabPresent,
            fwMounted: Boolean(document.querySelector('imp-flywheel-view')),
            fwLoaded,
            navHasFw: Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="flywheel"]')),
          };
        `);
        assert.deepEqual(audit, { healthTabPresent: false, fwMounted: false, fwLoaded: false, navHasFw: false }, `${routePath} stale tab=health`);
      }
      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      healthTransform = null;
      forceDisableFlywheel = false;
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }).catch(() => {});
      resetNet();
    }
  });

  it('renders feature_map source row, filter, badge, and provenance drawer metadata', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    dashTransform = (p) => {
      p['configured_sources'] = [
        { id: 'feedback', label: 'Feedback', kind: 'store_channel', triage: 'trusted_owners', executor: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
        { id: 'repo_feature_map', label: 'Feature Map', kind: 'feature_map', triage: 'manual', executor: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
      ];
      p['sources'] = [
        { id: 'feedback', label: 'Feedback', kind: 'store_channel', triage: 'trusted_owners', executor: 'impromptu', enabled: true, pending_count: 0, active_count: 0, landed_count: 1 },
        { id: 'repo_feature_map', label: 'Feature Map', kind: 'feature_map', triage: 'manual', executor: 'impromptu', enabled: true, pending_count: 1, active_count: 0, landed_count: 2 },
      ];
    };
    triageItemsOverride = [
      {
        binding_id: 'bind-fm-1',
        title: 'Feature map missing test layer (l2_ui): ui.route.pair (Standalone /pair)',
        body: 'Feature ui.route.pair is missing verified test coverage for l2_ui.',
        source_name: 'repo_feature_map',
        source_label: 'Feature Map',
        item_kind: { custom: 'feature_map_gap' },
        trusted_author: true,
        author: 'system:feature_map',
        priority: 1,
        triage_status: 'pending',
        revision_fingerprint: 'sha256:fmrev1',
        file_scopes: ['clients/web/src/static_host.rs', 'specs/feature-map.toml'],
        metadata: {
          source_kind: 'feature_map',
          feature_id: 'ui.route.pair',
          surface: 'web',
          gap_kind: 'missing_test_layer',
          feature_status: 'implemented',
          manifest_ref: 'specs/feature-map.toml#ui.route.pair',
          paths: ['clients/web/src/static_host.rs'],
          missing_layers: ['l2_ui'],
          route: '/pair',
        },
      },
    ];
    try {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&section=sources` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view [data-stack-group="sources"] .fw-stack-row[data-source-kind="feature_map"]'))`);

      const row = await evalJs<{ id: string; kind: string; meta: string; counts: string; policy: string }>(cdp!, `
        const r = document.querySelector('imp-flywheel-view [data-stack-group="sources"] .fw-stack-row[data-source-kind="feature_map"]');
        return {
          id: r.dataset.sourceId ?? '',
          kind: r.dataset.sourceKind ?? '',
          meta: r.querySelector('.fw-stack-meta')?.textContent?.trim() ?? '',
          counts: r.querySelector('.fw-stack-counts')?.textContent?.trim() ?? '',
          policy: r.querySelector('[data-part="policy"]')?.textContent?.trim() ?? '',
        };
      `);
      assert.equal(row.id, 'repo_feature_map');
      assert.equal(row.kind, 'feature_map');
      assert.equal(row.policy, 'manual');
      assert.ok(row.meta.includes('feature map'), row.meta);
      assert.ok(row.counts.includes('1 pending'), row.counts);

      await evalJs(cdp!, `document.querySelector('imp-flywheel-view').openDrawer({ kind: 'triage', id: 'bind-fm-1' });`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view [data-part="fw-feature-map-provenance"]'))`);

      const drawer = await evalJs<{
        badge: string;
        badgeTitle: string;
        dupChip: boolean;
        prov: string;
        paths: string[];
        routeHref: string | null;
        hasFilterBtn: boolean;
      }>(cdp!, `
        const host = document.querySelector('imp-flywheel-view imp-drawer[open], imp-flywheel-view imp-sheet[open]');
        const b = host.querySelector('imp-badge[data-part="feature-map-badge"]');
        const chips = [...host.querySelectorAll('.fw-drawer-strip .fw-chip')].map((c) => (c.textContent ?? '').trim().toLowerCase());
        return {
          badge: b?.textContent?.trim() ?? '',
          badgeTitle: b?.getAttribute('title') ?? '',
          dupChip: chips.includes('feature map'),
          prov: host.querySelector('[data-part="fw-feature-map-provenance"]')?.textContent ?? '',
          paths: [...host.querySelectorAll('[data-part="fw-feature-map-paths"] .fw-code-ref')].map((c) => c.textContent ?? ''),
          routeHref: host.querySelector('[data-triage-action="open-feature-route"]')?.getAttribute('href') ?? null,
          hasFilterBtn: Boolean(host.querySelector('[data-triage-action="filter-feature-map"]')),
        };
      `);
      assert.equal(drawer.badge, 'Feature Map');
      assert.equal(drawer.badgeTitle, 'specs/feature-map.toml#ui.route.pair');
      assert.equal(drawer.dupChip, false);
      assert.ok(drawer.prov.includes('ui.route.pair') && drawer.prov.includes('web') && drawer.prov.includes('missing_test_layer') && drawer.prov.includes('l2_ui'), drawer.prov);
      assert.ok(drawer.prov.includes('specs/feature-map.toml#ui.route.pair'), drawer.prov);
      assert.deepEqual(drawer.paths, ['clients/web/src/static_host.rs']);
      assert.equal(drawer.routeHref, '/pair');
      assert.equal(drawer.hasFilterBtn, true);

      await evalJs(cdp!, `document.querySelector('imp-flywheel-view [data-triage-action="filter-feature-map"]').click();`);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view [data-stack-group="sources"] .fw-stack-row[data-source-kind="feature_map"]')?.getAttribute('aria-pressed') === 'true'`);
      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      dashTransform = null;
      triageItemsOverride = null;
      resetNet();
    }
  });
});
