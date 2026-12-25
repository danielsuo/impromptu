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
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const FW_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(FW_UI, '..', '..', '..');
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
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'ui/dist/theme.css');
  if (clean === '/theme/boot.css') return resolve(REPO_ROOT, 'ui/dist/boot.css');
  if (clean.startsWith('/core/host/')) {
    return resolve(REPO_ROOT, 'ui/core/host/dist', `${clean.slice('/core/host/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/transports/')) {
    return resolve(REPO_ROOT, 'ui/core/transports/dist', clean.slice('/core/transports/'.length));
  }
  if (clean.startsWith('/core/webmcp/')) {
    return resolve(REPO_ROOT, 'ui/core/webmcp/dist', clean.slice('/core/webmcp/'.length));
  }
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'ui/core/dist', clean.slice('/core/'.length));
  if (clean.startsWith('/components/')) {
    const rest = clean.slice('/components/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'ui/components' : 'ui/components/dist', rest);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice('/theme/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'ui/theme' : 'ui/theme/dist', rest);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice('/workbench/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'plugins/workbench/ui' : 'plugins/workbench/ui/dist', rest);
  }
  if (clean.startsWith('/tasks/')) return resolve(REPO_ROOT, 'plugins/tasks/ui/dist', clean.slice('/tasks/'.length));
  if (clean.startsWith('/flywheel/')) {
    const rest = clean.slice('/flywheel/'.length);
    return resolve(REPO_ROOT, rest.endsWith('.css') ? 'plugins/flywheel/ui' : 'plugins/flywheel/ui/dist', rest);
  }
  if (clean.startsWith('/plugin-assets/flywheel/0123456789abcdef/')) {
    return resolve(REPO_ROOT, 'plugins/flywheel', clean.slice('/plugin-assets/flywheel/0123456789abcdef/'.length));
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
    bindings:
      scenario === 'clear'
        ? [{ binding_id: 'bind-snoozed', title: 'Audit vendor LOC trend', status: 'deferred', rev: 'rv-2', suite_id: 'arch-vendor' }]
        : [
            { binding_id: 'bind-g10', title: 'ui/src/api_*.rs exceeded G10 ceiling (+42 LOC)', status: 'pending', rev: 'rv-1', suite_id: 'arch-oss' },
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
            live_promoted_rev: 512,
            last_promoted_binary_rev: 510,
            headline: 'All clear · 14 landed (24h)',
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
                summary: 'Unbound helper complexity exceedance in ui/src/flywheel_routes.rs',
                path: 'ui/src/flywheel_routes.rs',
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
    const mounted = wb.mountWorkbench(document.getElementById('app'), {
      client,
      connectEvents: false,
      loadPlugins: true,
      initialPages: [
        { id: 'agents', plugin: 'swarm', title: 'Agents', icon: 'bot', nav: 'primary', navOrder: 20, defaultPriority: 40, layout: 'pane', widget: 'swarm.agents', params: ['agent', 'human', 'focus', 'status', 'q'] },
        { id: 'tasks', plugin: 'tasks', title: 'Tasks', icon: 'check-square', nav: 'primary', navOrder: 30, defaultPriority: 20, layout: 'split', widget: 'tasks.board', detailWidget: 'tasks.detail', detailParam: 'task', params: ['task', 'tab', 'scope', 'focus', 'status', 'filter', 'q'] },
      ],
    });
    tasksPlugin.createTasksNavPlugin(mounted, { pollOnSeq: false });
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
      capabilities: ['lifecycle'],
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
      if (v && v.dataset.fromCache === 'true' && v.querySelector('.fw-status-strip[data-state="offline"]:not([hidden])') && v.querySelector('.fw-attention-row')) {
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
      consoleErrors.push(JSON.stringify(msg.params?.['entry'] ?? {}));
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
  const diag = await evalJs<string>(cdp, `return JSON.stringify({ errs: window.__fwErrs, inspect: window.__fwCdp?.mounted?.inspect?.(), html: document.querySelector('imp-flywheel-view')?.outerHTML?.slice(0, 400) ?? null });`).catch((e) => String(e));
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
    const el = (() => { ${findBtnBody} })();
    if (!el) throw new Error('trustedClick target missing');
    const host = el.closest('[data-state="entering"], [data-slide-state="entering"]');
    if (host) await Promise.allSettled(host.getAnimations().map((a) => a.finished));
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

describe('plugins/flywheel/ui — M2.2–M2.3 4-band Desktop Control Plane & Docked Detail Drawer CDP', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let sim = createSim('needs_you');
  let dashDelayMs = 0;
  let healthDelayMs = 0;
  let dashEtag: string | null = null;
  let healthEtag: string | null = null;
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
      if (u.pathname === '/' || u.pathname === '/index.html') {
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
        sendJson({
          enabled: [{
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
              description: 'Open Flywheel project health, queueing pressure & landing throughput view.',
              icon: 'pinwheel',
              ariaLabel: 'Flywheel',
              nav: 'primary',
              navOrder: 35,
              defaultPriority: 30,
              mode: 'module',
              layout: 'pane',
              widget: 'flywheel.dashboard',
              params: ['tab', 'window', 'scope', 'executor', 'source', 'section', 'focus'],
              filterParams: ['window', 'executor', 'source'],
              keepInactiveFilters: true,
              unwindParams: ['focus', 'section', 'scope', 'executor', 'source'],
              slash: 'flywheel',
              slashArgParam: 'scope',
              omnibox: true,
              focus: true,
              search: { enabled: true, label: 'Flywheel', placeholder: 'Search Flywheel\u2026', icon: 'pinwheel' },
            }],
          }],
          disabled: [],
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
        const payload = buildHealth(sim);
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
        sendJson({ ok: true });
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
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((ok) => chrome!.once('exit', () => ok()));
      chrome.kill('SIGKILL');
      await exited;
    }
    await new Promise<void>((ok) => (srv ? srv.close(() => ok()) : ok()));
    if (profileDir) rmSync(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('renders 4-band layout with 0px overflow, >=44px mobile touch targets, WCAG AA contrast & lazy Band 4 across 1440/1024/430/390/375/320 in Light & Dark', async () => {
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-suite-row'))`);

    for (const [w, h, mobile] of [
      [1440, 900, false],
      [1024, 768, false],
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
          stageCount: number;
          stageRows: number[];
          clippedKpiTiles: string[];
          laneCount: number;
          autoFixRows: number;
          autoFixExpanded: boolean;
          suiteCount: number;
          passingToggleText: string;
          undersizedControls: string[];
          dangerNonBlocking: number;
          vendorTone: string;
          itemsCollapsed: boolean;
          trendsCollapsed: boolean;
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
            v.querySelector('.fw-stage-count'),
            ...v.querySelectorAll('.fw-suite-badge'),
          ].filter(Boolean);
          const nonBlkDanger = [...v.querySelectorAll('.fw-suite-row')].filter((r) => {
            const sid = r.dataset.suiteId;
            const tone = r.querySelector('.fw-suite-badge')?.dataset.tone;
            return sid !== 'verify-fast' && tone === 'danger';
          }).length;
          const vendorTone = v.querySelector('.fw-suite-row[data-suite-id="arch-vendor"] .fw-suite-badge')?.dataset.tone ?? '';
          const navBtn = document.querySelector('[data-chrome-id="flywheel"], [aria-label^="Flywheel"]');
          const tiles = [...v.querySelectorAll('.fw-stage-tile')];
          const rowMap = new Map();
          const clippedKpiTiles = [];
          for (const t of tiles) {
            const tr = t.getBoundingClientRect();
            const key = Math.round(tr.top);
            rowMap.set(key, (rowMap.get(key) ?? 0) + 1);
            const lbl = t.querySelector('.fw-stage-label');
            const cnt = t.querySelector('.fw-stage-count');
            const sub = t.querySelector('.fw-stage-sub');
            if (lbl && (lbl.scrollWidth > lbl.clientWidth + 1 || lbl.getBoundingClientRect().height < 10)) {
              clippedKpiTiles.push(t.dataset.stage + ':label');
            }
            if (cnt && cnt.scrollWidth > cnt.clientWidth + 1) clippedKpiTiles.push(t.dataset.stage + ':count');
            if (sub && getComputedStyle(sub).display !== 'none' && (sub.scrollWidth > sub.clientWidth + 1 || sub.getBoundingClientRect().height < 10)) {
              clippedKpiTiles.push(t.dataset.stage + ':sub');
            }
          }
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
            band1Visible: !b1.hidden && b1.getBoundingClientRect().height > 0,
            band1Rows: v.querySelectorAll('.fw-attention-row').length,
            stageCount: tiles.length,
            stageRows: [...rowMap.values()],
            clippedKpiTiles,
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
            itemsCollapsed: v.querySelector('[data-band="items"] .fw-fold-toggle')?.getAttribute('aria-expanded') === 'false',
            trendsCollapsed: v.querySelector('[data-band="trends"] .fw-fold-toggle')?.getAttribute('aria-expanded') === 'false',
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
        assert.equal(audit.band1Visible, true);
        assert.equal(audit.band1Rows, 3);
        assert.equal(audit.stageCount, 5);
        assert.equal(audit.laneCount, 5, '4 interactive lane pills + Cycle KPI pill');
        assert.equal(audit.dangerNonBlocking, 0, 'non-blocking suites NEVER render red');
        assert.equal(audit.itemsCollapsed, true);
        assert.equal(audit.trendsCollapsed, true);
        assert.equal(audit.plotsMounted, 0, 'lazy Band 4 mounts zero <imp-plot> before expansion');
        assert.ok(audit.minContrast >= 4.5, `WCAG AA contrast >= 4.5 at ${w}x${h} ${theme}, got ${audit.minContrast.toFixed(2)}`);
        if (!mobile) {
          assert.deepEqual(audit.stageRows, [5], `desktop/tablet 5-col stage strip at ${w}x${h}`);
          assert.equal(audit.autoFixExpanded, true);
          assert.equal(audit.autoFixRows, 2, 'Band 3a Swarm Auto-Fixing renders 2 active auto-fix rows');
          assert.equal(audit.suiteCount, 5, '5 active suites; retired suite isolated in disclosure');
          assert.equal(audit.vendorTone, 'ok', '99.9% baseline-capped Vendor Arch suite is green Passing (zero false warn)');
          assert.equal(audit.passingToggleText, '');
          assert.ok(audit.healthTop < h - 80, `Band 3b Project Health starts above fold at ${w}x${h} (top=${audit.healthTop})`);
          assert.equal(audit.navBadgeText, '3', 'bottom-nav badge shows strict needs_you=3');
        } else {
          assert.equal(audit.band0SingleLine, true, `single-line sticky 48px mobile header at ${w}x${h}`);
          assert.ok(audit.band0Height >= 48 && audit.band0Height <= 60, `48px mobile status strip at ${w}x${h}, got ${audit.band0Height}`);
          assert.deepEqual(audit.stageRows, [5], `single-row (1x5) mobile pipeline strip at ${w}x${h}`);
          assert.deepEqual(audit.clippedKpiTiles, [], `zero clipped pipeline labels, counts, or visible sub-text at ${w}x${h}`);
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

  it('keeps start-aligned compact density, readable titles/summaries/plots & 0px row overflow under boot.css across mobile, tablet & desktop', async () => {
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
        v.setState({ data: ${JSON.stringify(baseDash)}, health: ${JSON.stringify(longHealth)} });
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const setExp = (sel, want) => {
          const b = v.querySelector(sel);
          if (b && !b.hidden && !b.parentElement?.hidden && (b.getAttribute('aria-expanded') === 'true') !== want) b.click();
        };
        setExp('[data-health-action="toggle-passing"]', true);
        setExp('[data-health-action="toggle-inactive"]', true);
        setExp('.fw-autofix-head', true);
        setExp('[data-band="items"] .fw-fold-toggle', true);
        setExp('[data-band="trends"] .fw-fold-toggle', true);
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
        stageJC: string;
        laneJC: string;
        btnDeco: string;
        freshPadStart: string;
        freshRadius: string;
        iconBtn: { w: number; h: number };
        badgeTitleOverlaps: string[];
        titleSummaryOverlaps: string[];
        titleActionOverlaps: string[];
        stageLabelSkew: number;
        minSummaryW: number;
        minClippedSummaryW: number | null;
        minTitleW: number;
        healthHeadH: number;
        suiteHByBtns: Record<string, number[]>;
        maxInactiveH: number;
        maxAutofixH: number;
        maxItemH: number;
        maxItemChipRatio: number;
        minPlotStageH: number;
        undersized: string[];
      }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const sc = v.querySelector('.fw-scroll');
        const rowOv = [];
        for (const el of v.querySelectorAll('.fw-card, .fw-band0, .fw-suite-row, .fw-item-row, .fw-autofix-row, .fw-inactive-row')) {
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
        const byTileRow = new Map();
        for (const tile of v.querySelectorAll('.fw-stage-tile')) {
          const k = Math.round(tile.getBoundingClientRect().top);
          const lt = tile.querySelector('.fw-stage-label').getBoundingClientRect().top;
          if (!byTileRow.has(k)) byTileRow.set(k, []);
          byTileRow.get(k).push(lt);
        }
        let stageLabelSkew = 0;
        for (const tops of byTileRow.values()) {
          stageLabelSkew = Math.max(stageLabelSkew, Math.max(...tops) - Math.min(...tops));
        }
        const afHs = [...v.querySelectorAll('.fw-autofix-row')].map((r) => Math.round(r.getBoundingClientRect().height));
        const itemEls = [...v.querySelectorAll('.fw-item-row')];
        const itemHs = itemEls.map((r) => Math.round(r.getBoundingClientRect().height));
        const chipRatios = itemEls.map((r) => {
          const ch = r.querySelector('.fw-chip').getBoundingClientRect().width;
          return ch / Math.max(1, r.getBoundingClientRect().width);
        });
        const plotHs = [...v.querySelectorAll('imp-plot .st')].map((e) => Math.round(e.getBoundingClientRect().height));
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
          stageJC: getComputedStyle(v.querySelector('.fw-stage-btn')).justifyContent,
          laneJC: getComputedStyle(v.querySelector('.fw-lane-pill')).justifyContent,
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
          stageLabelSkew: Number(stageLabelSkew.toFixed(1)),
          minSummaryW,
          minClippedSummaryW: Number.isFinite(minClippedSummaryW) ? minClippedSummaryW : null,
          minTitleW,
          healthHeadH: Math.round(v.querySelector('.fw-health-head').getBoundingClientRect().height),
          suiteHByBtns,
          maxInactiveH: Math.max(0, ...[...v.querySelectorAll('.fw-inactive-row')].map((r) => Math.round(r.getBoundingClientRect().height))),
          maxAutofixH: Math.max(0, ...afHs),
          maxItemH: Math.max(0, ...itemHs),
          maxItemChipRatio: Number(Math.max(0, ...chipRatios).toFixed(2)),
          minPlotStageH: plotHs.length ? Math.min(...plotHs) : 0,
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
      assert.ok(startVals.has(m.stageJC), `${c.name}: .fw-stage-btn top-aligned, got ${m.stageJC}`);
      assert.ok(startVals.has(m.laneJC), `${c.name}: .fw-lane-pill start-aligned, got ${m.laneJC}`);
      assert.equal(m.btnDeco, 'none', `${c.name}: .fw-btn has no underline`);
      assert.equal(m.freshPadStart, '0px', `${c.name}: neutral .fw-suite-fresh has no stray pill indent`);
      assert.equal(m.freshRadius, '0px', `${c.name}: neutral .fw-suite-fresh has no corner-clipping pill radius`);
      assert.ok(m.maxInactiveH <= 56, `${c.name}: inactive suite row stays compact, got ${m.maxInactiveH}`);
      assert.deepEqual(m.badgeTitleOverlaps, [], `${c.name}: zero badge/title overlap`);
      assert.deepEqual(m.titleSummaryOverlaps, [], `${c.name}: zero title/summary text overlap`);
      assert.deepEqual(m.titleActionOverlaps, [], `${c.name}: zero title hit-box/action overlap`);
      assert.ok(m.stageLabelSkew <= 1, `${c.name}: KPI labels share top baseline (skew=${m.stageLabelSkew})`);
      assert.ok(m.minPlotStageH >= 100, `${c.name}: imp-plot stage >= 100px, got ${m.minPlotStageH}`);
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
        const parked3 = await evalJs<{ btnCount: number; rowOv: number; btnOv: string[]; undersized: string[] }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const marker = document.createElement('span');
          marker.hidden = true;
          marker.dataset.wbView = 'diff';
          document.body.append(marker);
          try {
            const d = ${JSON.stringify(baseDash)};
            d.items = d.items.map((it) => (it.blocker?.category === 'parked' ? { ...it, change_ref: '#513' } : it));
            v.setState({ data: d });
            v.querySelector('[data-items-tab="action"]')?.click();
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const row = [...v.querySelectorAll('.fw-item-row')].find((r) => r.querySelectorAll('.fw-row-actions > .fw-btn').length === 3);
            if (!row) return { btnCount: 0, rowOv: 0, btnOv: [], undersized: [] };
            const btns = [...row.querySelectorAll('.fw-row-actions > .fw-btn')];
            const btnOv = btns
              .filter((b) => b.scrollWidth > b.clientWidth + 1)
              .map((b) => (b.textContent || '').trim() + ':' + Math.round(b.scrollWidth - b.clientWidth));
            const undersized = btns
              .filter((b) => { const r = b.getBoundingClientRect(); return r.width < 43.5 || r.height < 43.5; })
              .map((b) => (b.textContent || '').trim());
            return { btnCount: btns.length, rowOv: Math.round(row.scrollWidth - row.clientWidth), btnOv, undersized };
          } finally {
            marker.remove();
            v.querySelector('[data-items-tab="active"]')?.click();
            v.setState({ data: ${JSON.stringify(baseDash)} });
            await new Promise((r) => requestAnimationFrame(r));
          }
        `);
        assert.equal(parked3.btnCount, 3, `${c.name}: parked item with diff renders 3 actions`);
        assert.ok(parked3.rowOv <= 1, `${c.name}: 3-button parked item row 0px overflow, got ${parked3.rowOv}`);
        assert.deepEqual(parked3.btnOv, [], `${c.name}: 3-button parked item labels unclipped`);
        assert.deepEqual(parked3.undersized, [], `${c.name}: 3-button parked item controls >= 44x44px`);
      }
      if (c.mobile) {
        const allMobileSuiteH = Object.values(m.suiteHByBtns).flat();
        assert.deepEqual(Object.keys(m.suiteHByBtns), ['1'], `${c.name}: mobile suite rows expose 1 trailing Run action (whole-row tap opens sheet): ${JSON.stringify(m.suiteHByBtns)}`);
        assert.ok(Math.max(...allMobileSuiteH) <= 52, `${c.name}: mobile 2-line suite row <= 52px: ${JSON.stringify(allMobileSuiteH)}`);
      }
      if (c.name === 'm443') {
        assert.ok(m.healthHeadH <= 90, `m443 health head compact (5 chips, <=6 suites): got ${m.healthHeadH}`);
        assert.ok(m.maxAutofixH <= 68, `m443 autofix row compact: got ${m.maxAutofixH}`);
        assert.ok(m.maxItemH <= 120, `m443 item row compact: got ${m.maxItemH}`);
        assert.ok(m.maxItemChipRatio < 0.5, `m443 item stage chip not stretched: ratio=${m.maxItemChipRatio}`);
        const singleHeadH = await evalJs<number>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          v.setState({ data: ${JSON.stringify(singleDash)} });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return Math.round(v.querySelector('.fw-band1-head').getBoundingClientRect().height);
        `);
        assert.ok(singleHeadH <= 40, `m443 buttonless Needs You header compact: got ${singleHeadH}`);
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
        maxItemH: m.maxItemH,
        minSummaryW: m.minSummaryW,
        minTitleW: m.minTitleW,
        minPlotStageH: m.minPlotStageH,
      };
    }

    await evalJs(cdp!, `document.documentElement.removeAttribute('data-theme');`);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    console.log('DENSITY_CDP_RECEIPTS', JSON.stringify(summary));
    assert.deepEqual(cdp!.consoleErrors, []);
    resetNet();
  });

  it('aligns 5 lanes 1:1 under pipeline stages with always-visible inline actions across viewports/RTL/themes', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    const startVals = new Set(['flex-start', 'start', 'flow-start']);
    const baseDash = buildDashboard(sim, '6h', 'all', 'all');
    const richDash = {
      ...baseDash,
      summary: {
        ...(baseDash['summary'] as Record<string, unknown>),
        workers_active: 3,
        workers_max: 6,
        reviewers_active: 1,
        approved: 1,
        submitted: 4,
        live_promoted_rev: 1000000412,
        promoting_target_tip: 1000000419,
        cycle_sample_count: 12,
        median_cycle_ms: 8_160_000,
        p90_cycle_ms: 25_440_000,
      },
      lane_health: {
        ...(baseDash['lane_health'] as Record<string, unknown>),
        submit_lane: {
          state: 'running',
          paused: false,
          queued: 1,
          in_batch: 1,
          waiting_batch: 0,
          consecutive_errors: 0,
          active_prep: { batch_id: '1647', phase: 'verifying' },
        },
        promote_lane: {
          state: 'blocked',
          paused: false,
          promoting: 4,
          live_promoted_rev: 1000000412,
          target_tip: 1000000419,
          blocked_culprit_rev: 512,
          last_error: 'Canary probe timed out',
        },
        circuit_breaker: {
          state: 'closed',
          label: 'OK',
          circuit_open: false,
          external_pause_active: false,
          parked_count: 0,
          parked_items: [],
        },
        merge_train: {
          window: '6h',
          batches_assembled: 14,
          batches_submitted: 6,
          batches_promoted: 11,
          pass_pct: 42.9,
          tasks_peeled: 2,
        },
      },
    };

    try {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-lane-pill').length === 5`);

      const auditLaneRow = async () => {
        // Park pointer outside the pipeline band so action visibility is verified strictly at rest.
        await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 1, y: 1 });
        const canFocus = await evalJs<boolean>(cdp!, `
          document.activeElement?.blur?.();
          const p = document.querySelector('imp-flywheel-view [data-band="pipeline"] .fw-lane-pill');
          return Boolean(p && !p.closest('[inert]'));
        `);
        const snap = await evalJs<{
          count: number;
          cellOrder: string[];
          stageOrder: string[];
          alignDeltas: number[];
          nestedBtns: number;
          tops: number[];
          lefts: number[];
          rights: number[];
          widths: number[];
          heights: number[];
          actionCmds: string[];
          cycleActionCount: number;
          hiddenActions: string[];
          clippedActions: string[];
          undersizedActions: string[];
          barH: number;
          docOv: number;
          scOv: number;
          cardOv: number;
          barOv: number;
          jcs: string[];
          minFs: number;
          clippedNames: string[];
          missingAria: string[];
          dotShapes: string[];
          tabular: boolean;
          dangerTone: string;
          minContrast: number;
          overlaps: number;
          hasTrainPill: boolean;
        }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const sc = v.querySelector('.fw-scroll');
          const card = v.querySelector('[data-band="pipeline"]');
          const bar = card.querySelector('.fw-lane-bar');
          const stages = [...card.querySelectorAll('.fw-stage-tile')];
          const cells = [...bar.querySelectorAll('.fw-lane-cell')];
          const pills = [...bar.querySelectorAll('.fw-lane-pill')];
          const actBtns = [...bar.querySelectorAll('.fw-lane-btn')];
          const rects = pills.map((p) => p.getBoundingClientRect());
          const allBtns = [...bar.querySelectorAll('button')].filter((b) => !b.hidden);
          const allRects = allBtns.map((b) => b.getBoundingClientRect());
          const alignDeltas = cells.map((c, i) => {
            const st = stages[i]?.getBoundingClientRect();
            if (!st) return 999;
            const cr = c.getBoundingClientRect();
            return Number(Math.max(Math.abs(cr.left - st.left), Math.abs(cr.right - st.right)).toFixed(2));
          });
          const cvs = document.createElement('canvas');
          cvs.width = 1; cvs.height = 1;
          const ctx = cvs.getContext('2d', { willReadFrequently: true });
          const parseRgb = (s) => {
            if (!s || s === 'transparent') return null;
            ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = s; ctx.fillRect(0, 0, 1, 1);
            const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
            return a === 0 ? null : { r, g, b, a: a / 255 };
          };
          const lum = ({ r, g, b }) => {
            const f = (c) => { const x = c / 255; return x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4); };
            return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
          };
          const effBg = (node) => {
            for (let cur = node; cur; cur = cur.parentElement) {
              const c = parseRgb(getComputedStyle(cur).backgroundColor);
              if (c && c.a >= 0.95) return c;
            }
            return { r: 255, g: 255, b: 255, a: 1 };
          };
          const ratio = (node) => {
            const fg = parseRgb(getComputedStyle(node).color);
            const bg = effBg(node);
            const [l1, l2] = [lum(fg), lum(bg)].sort((a, b) => b - a);
            return (l1 + 0.05) / (l2 + 0.05);
          };
          let minFs = Infinity;
          let minContrast = Infinity;
          const clippedNames = [];
          const missingAria = [];
          for (const p of pills) {
            const nm = p.querySelector('.fw-lane-name');
            const vl = p.querySelector('.fw-lane-val');
            for (const el of [nm, vl]) {
              minFs = Math.min(minFs, parseFloat(getComputedStyle(el).fontSize));
              minContrast = Math.min(minContrast, ratio(el));
            }
            if (nm.scrollWidth > nm.clientWidth + 1) clippedNames.push(nm.textContent + ':' + nm.scrollWidth + '>' + nm.clientWidth);
            const al = p.getAttribute('aria-label') ?? '';
            if (!al.includes(':') || p.getAttribute('aria-haspopup') !== 'dialog') {
              missingAria.push(p.dataset.lane || p.dataset.kpiExplain || 'unknown');
            }
          }
          const hiddenActions = [];
          const clippedActions = [];
          const undersizedActions = [];
          for (const b of actBtns) {
            const cs = getComputedStyle(b);
            const pcs = getComputedStyle(b.parentElement);
            const r = b.getBoundingClientRect();
            const cell = b.closest('.fw-lane-cell');
            const cr = cell?.getBoundingClientRect();
            const id = b.dataset.laneCmd || b.textContent || 'btn';
            const hasBorder = (parseFloat(cs.borderTopWidth) >= 1 && parseRgb(cs.borderTopColor) !== null) || cs.boxShadow.includes('inset');
            const hasBg = parseRgb(cs.backgroundColor) !== null;
            if (
              r.width <= 0 || r.height <= 0 ||
              cs.display === 'none' || cs.visibility !== 'visible' ||
              pcs.display === 'none' || pcs.visibility !== 'visible' || parseFloat(pcs.opacity) < 0.99 ||
              (!b.disabled && parseFloat(cs.opacity) < 0.99) ||
              !hasBorder || !hasBg
            ) {
              hiddenActions.push(id + ':op=' + cs.opacity + ',pop=' + pcs.opacity + ',bd=' + hasBorder + ',bg=' + hasBg);
            }
            if (b.scrollWidth > b.clientWidth + 1 || (cr && (r.left < cr.left - 0.5 || r.right > cr.right + 0.5))) {
              clippedActions.push(id + ':' + b.scrollWidth + '>' + b.clientWidth);
            }
            if (r.width < 43.5 || r.height < 43.5) {
              undersizedActions.push(id + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
            }
            if (!b.getAttribute('aria-label') || !b.title) missingAria.push('act:' + id);
            minFs = Math.min(minFs, parseFloat(cs.fontSize));
            if (!b.disabled) minContrast = Math.min(minContrast, ratio(b));
          }
          let overlaps = 0;
          for (let i = 0; i < allRects.length; i++) {
            for (let j = i + 1; j < allRects.length; j++) {
              const hx = Math.min(allRects[i].right, allRects[j].right) - Math.max(allRects[i].left, allRects[j].left);
              const hy = Math.min(allRects[i].bottom, allRects[j].bottom) - Math.max(allRects[i].top, allRects[j].top);
              if (hx > 0.5 && hy > 0.5) overlaps++;
            }
          }
          const dotShapes = [...bar.querySelectorAll('.fw-lane-dot')].map((d) => {
            const cs = getComputedStyle(d);
            const r = d.getBoundingClientRect();
            return (r.width > 0 && r.height > 0 ? 'v' : '0') + '|' + cs.borderTopLeftRadius + '|' + cs.borderTopWidth + '|' + cs.transform;
          });
          return {
            count: pills.length,
            cellOrder: cells.map((c) => c.dataset.laneCell + ':' + c.dataset.laneStage),
            stageOrder: stages.map((s) => s.dataset.stage || ''),
            alignDeltas,
            nestedBtns: bar.querySelectorAll('button button').length,
            tops: rects.map((r) => Math.round(r.top)),
            lefts: rects.map((r) => r.left),
            rights: rects.map((r) => r.right),
            widths: rects.map((r) => r.width),
            heights: rects.map((r) => r.height),
            actionCmds: actBtns.map((b) => b.dataset.laneCmd || ''),
            cycleActionCount: bar.querySelectorAll('[data-lane-cell="cycle"] .fw-lane-btn').length,
            hiddenActions,
            clippedActions,
            undersizedActions,
            barH: Math.round(bar.getBoundingClientRect().height),
            docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
            scOv: Math.max(0, sc.scrollWidth - sc.clientWidth),
            cardOv: Math.max(0, card.scrollWidth - card.clientWidth),
            barOv: Math.max(0, bar.scrollWidth - bar.clientWidth),
            jcs: pills.map((p) => getComputedStyle(p).justifyContent),
            minFs,
            clippedNames,
            missingAria,
            dotShapes,
            tabular: pills.every((p) => getComputedStyle(p).fontVariantNumeric.includes('tabular-nums')),
            dangerTone: bar.querySelector('[data-lane="promote"]')?.dataset.tone ?? '',
            minContrast: Number(minContrast.toFixed(2)),
            overlaps,
            hasTrainPill: Boolean(bar.querySelector('[data-lane="train"]')),
          };
        `);
        let focusClipped = '';
        if (canFocus) {
          await evalJs(cdp!, `
            const p = document.querySelector('imp-flywheel-view [data-band="pipeline"] .fw-lane-pill');
            document.getElementById('__fw-lane-fv')?.remove();
            const s = document.createElement('span');
            s.id = '__fw-lane-fv';
            s.tabIndex = 0;
            s.style.cssText = 'position:fixed;inset:0 auto auto 0;width:1px;height:1px;opacity:0;pointer-events:none;';
            p.parentElement.insertBefore(s, p);
            s.focus({ preventScroll: true });
          `);
          for (const sel of ['.fw-lane-pill[data-lane="breaker"]', '.fw-lane-btn[data-lane-cmd="pause_dispatch"]']) {
            await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
            await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
            const bad = await evalJs<string>(cdp!, `
              const card = document.querySelector('imp-flywheel-view [data-band="pipeline"]');
              const el = card.querySelector(${JSON.stringify(sel)});
              if (!el) return 'missing:' + ${JSON.stringify(sel)};
              const fcs = getComputedStyle(el);
              const pr = el.getBoundingClientRect();
              const cr = card.getBoundingClientRect();
              const outW = fcs.outlineStyle === 'none' ? 0 : (parseFloat(fcs.outlineWidth) || 0);
              const outOff = parseFloat(fcs.outlineOffset) || 0;
              const ext = Math.max(0, outW + outOff);
              const fv = el.matches(':focus-visible');
              if (
                document.activeElement !== el || !fv || outW < 1 ||
                pr.left - ext < cr.left + 0.5 || pr.right + ext > cr.right - 0.5 || pr.bottom + ext > cr.bottom - 0.5
              ) {
                return JSON.stringify({ sel: ${JSON.stringify(sel)}, fv, active: document.activeElement === el, outW, outOff, pr: [pr.left, pr.right, pr.bottom], cr: [cr.left, cr.right, cr.bottom] });
              }
              return '';
            `);
            if (bad && !focusClipped) focusClipped = bad;
          }
          await evalJs(cdp!, `document.getElementById('__fw-lane-fv')?.remove(); document.activeElement?.blur?.();`);
        }
        return { ...snap, focusClipped };
      };

      const matrix: ReadonlyArray<{
        name: string;
        w: number;
        h: number;
        mobile: boolean;
        coarse: boolean;
        drawer?: 'overlay' | 'docked';
        checkNames?: boolean;
      }> = [
        { name: 'm375', w: 375, h: 812, mobile: true, coarse: true, checkNames: true },
        { name: 'm443', w: 443, h: 862, mobile: true, coarse: true, checkNames: true },
        { name: 't768', w: 768, h: 1024, mobile: false, coarse: true, checkNames: true },
        { name: 't1024', w: 1024, h: 768, mobile: false, coarse: false, checkNames: true },
        { name: 't1024_drawer', w: 1024, h: 768, mobile: false, coarse: false, drawer: 'overlay', checkNames: true },
        { name: 't1024_docked', w: 1024, h: 768, mobile: false, coarse: false, drawer: 'docked' },
        { name: 'd1440', w: 1440, h: 900, mobile: false, coarse: false, checkNames: true },
        { name: 'd1440_docked', w: 1440, h: 900, mobile: false, coarse: false, drawer: 'docked', checkNames: true },
        { name: 'd1680', w: 1680, h: 1822, mobile: false, coarse: false, checkNames: true },
      ];

      for (const vp of matrix) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', {
          width: vp.w,
          height: vp.h,
          deviceScaleFactor: vp.mobile ? 2 : 1,
          mobile: vp.coarse,
        });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: vp.coarse });
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const scheme of (dir === 'ltr' ? ['dark', 'light'] : ['dark']) as ReadonlyArray<'dark' | 'light'>) {
            const tag = `${vp.name}/${dir}/${scheme}`;
            await evalJs(cdp!, `
              document.documentElement.dir = ${JSON.stringify(dir)};
              document.documentElement.setAttribute('data-theme', 'terminal-one-dark');
              window.__fwCdp.themeMod.setUserPrefs({ colorScheme: ${JSON.stringify(scheme)} });
              const v = document.querySelector('imp-flywheel-view');
              v.closeDrawer?.({ emit: false, restoreFocus: false });
              window.dispatchEvent(new Event('resize'));
              v.setState({ data: ${JSON.stringify(richDash)}, mobileLayout: ${vp.mobile}, drawerDocked: ${vp.drawer === 'docked' || vp.w >= 1200} });
              if (${Boolean(vp.drawer)}) {
                v.openDrawer({ kind: 'lane', id: 'submit' }, v.querySelector('.fw-lane-pill[data-lane="submit"]'), { emit: false });
              }
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            `);
            const a = await auditLaneRow();
            assert.equal(a.count, 5, `${tag}: 5 lane pills`);
            assert.equal(a.hasTrainPill, false, `${tag}: separate Train pill removed`);
            assert.equal(a.nestedBtns, 0, `${tag}: zero nested <button>s`);
            assert.deepEqual(
              a.cellOrder,
              ['breaker:queued', 'workers:in_flight', 'submit:approved', 'promote:promoting', 'cycle:landed'],
              `${tag}: 1:1 lane-to-stage order`,
            );
            assert.deepEqual(
              a.actionCmds,
              ['pause_dispatch', 'open_agents', 'kick_submit', 'pause_submit', 'kick_promote', 'pause_promote', 'override_promote'],
              `${tag}: always-visible inline engine actions`,
            );
            assert.equal(a.cycleActionCount, 0, `${tag}: Cycle stays clean/inspectable`);
            assert.deepEqual(a.hiddenActions, [], `${tag}: all actions visible with chrome at rest (no hover/tap)`);
            if (!vp.mobile) {
              assert.equal(new Set(a.tops).size, 1, `${tag}: all 5 lanes share one row (tops=${a.tops.join(',')})`);
              assert.equal(a.alignDeltas.length, 5, `${tag}: 5 aligned lane cells`);
              assert.ok(a.alignDeltas.every((d) => d <= 1), `${tag}: exact 1:1 column x-alignment (${a.alignDeltas.join(',')})`);
              for (let i = 1; i < 5; i++) {
                if (dir === 'ltr') {
                  assert.ok(a.lefts[i]! > a.lefts[i - 1]!, `${tag}: monotonic LTR order`);
                } else {
                  assert.ok(a.rights[i]! < a.rights[i - 1]!, `${tag}: mirrored RTL order`);
                }
              }
            } else {
              for (let i = 1; i < 5; i++) {
                assert.ok(a.tops[i]! > a.tops[i - 1]!, `${tag}: mobile stacks 5 compact lane rows in phase order`);
              }
            }
            assert.equal(a.docOv, 0, `${tag}: 0px doc overflow`);
            assert.equal(a.scOv, 0, `${tag}: 0px scroll overflow`);
            assert.equal(a.cardOv, 0, `${tag}: 0px card overflow`);
            assert.equal(a.barOv, 0, `${tag}: 0px lane-bar overflow`);
            assert.equal(a.overlaps, 0, `${tag}: 0px sibling hit-target overlap`);
            assert.ok(a.jcs.every((jc) => startVals.has(jc)), `${tag}: start-aligned pills (${a.jcs.join(',')})`);
            assert.ok(a.minFs >= 11, `${tag}: font floor >= 11px, got ${a.minFs}`);
            assert.equal(a.tabular, true, `${tag}: tabular-nums`);
            assert.equal(a.dangerTone, 'danger', `${tag}: blocked promote keeps danger tone`);
            assert.deepEqual(a.missingAria, [], `${tag}: every pill/action has aria-label & title/haspopup`);
            assert.equal(a.dotShapes.length, 4, `${tag}: 4 status dots`);
            assert.ok(a.dotShapes.every((s) => s.startsWith('v|')), `${tag}: all status dots visible`);
            assert.equal(new Set(a.dotShapes).size, 4, `${tag}: distinct non-color dot shapes (${a.dotShapes.join(' ; ')})`);
            assert.ok(a.minContrast >= 4.5, `${tag}: WCAG AA contrast >= 4.5, got ${a.minContrast}`);
            assert.equal(a.focusClipped, '', `${tag}: distinct focus stops & unclipped :focus-visible ring`);
            if (vp.checkNames) {
              assert.deepEqual(a.clippedNames, [], `${tag}: unclipped lane labels`);
              assert.deepEqual(a.clippedActions, [], `${tag}: unclipped inline action buttons`);
            }
            if (vp.coarse) {
              for (let i = 0; i < 5; i++) {
                assert.ok(a.widths[i]! >= 43.5 && a.heights[i]! >= 43.5, `${tag}: pill ${i} >= 44x44 (${a.widths[i]}x${a.heights[i]})`);
              }
              assert.deepEqual(a.undersizedActions, [], `${tag}: every inline action >= 44x44`);
            }
            if (
              (dir === 'ltr' && scheme === 'dark' && ['m375', 'm443', 't1024', 'd1440', 'd1440_docked', 'd1680'].includes(vp.name)) ||
              (dir === 'ltr' && scheme === 'light' && (vp.name === 'd1440' || vp.name === 'm443')) ||
              (dir === 'rtl' && scheme === 'dark' && vp.name === 'd1440')
            ) {
              await evalJs(cdp!, `
                for (let i = 0; i < 30 && ![...document.querySelectorAll('imp-drawer')].every((d) => d.open || d.hidden); i++) {
                  await new Promise((r) => setTimeout(r, 20));
                }
                document.querySelector('[data-band="pipeline"]')?.scrollIntoView({ block: 'center' });
              `);
              await saveShot(cdp!, `fw_lanes_${vp.name}_${dir}_${scheme}`);
            }
          }
        }
      }

      // Skeleton-to-live height parity + CLS <= 0.01 + density/text-scale + forced-colors + preserveDom.
      await evalJs(cdp!, `document.documentElement.dir = 'ltr'; window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });`);
      for (const [w, h, mobile] of [[375, 812, true], [443, 862, true], [1440, 900, false], [1680, 1822, false]] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
        const parity = await evalJs<{ skelH: number; skelTops: number[]; liveH: number; sameNodes: boolean; keptFocus: boolean; cls: number }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          v.closeDrawer?.({ emit: false, restoreFocus: false });
          v.setState({ data: null, loading: true, loadingVisible: true, mobileLayout: ${mobile} });
          await new Promise((r) => requestAnimationFrame(r));
          const sb = v.querySelector('.fw-skel-band2 .fw-lane-bar');
          const skelH = Math.round(sb.getBoundingClientRect().height);
          const skelTops = [...sb.querySelectorAll('.fw-skel-lane')].map((s) => Math.round(s.getBoundingClientRect().top));
          window.__fwShifts = [];
          v.setState({ data: ${JSON.stringify(richDash)}, loading: false, loadingVisible: false, mobileLayout: ${mobile} });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const lb = v.querySelector('[data-band="pipeline"] .fw-lane-bar');
          const before = [...lb.querySelectorAll('.fw-lane-pill, .fw-lane-btn')];
          const liveH = Math.round(lb.getBoundingClientRect().height);
          const focusBtn = lb.querySelector('.fw-lane-btn[data-lane-cmd="kick_submit"]');
          focusBtn?.focus({ preventScroll: true });
          const next = ${JSON.stringify({ ...richDash, now_ms: Number(richDash['now_ms']) + 5_000 })};
          v.setState({ data: next });
          const after = [...lb.querySelectorAll('.fw-lane-pill, .fw-lane-btn')];
          const cls = (window.__fwShifts || [])
            .filter((e) => !e.hadRecentInput && e.sources.some((s) => s.inFw))
            .reduce((a, e) => a + e.value, 0);
          return {
            skelH, skelTops, liveH,
            sameNodes: before.length === after.length && before.every((n, i) => n === after[i]),
            keptFocus: document.activeElement === focusBtn,
            cls: Number(cls.toFixed(5)),
          };
        `);
        assert.equal(parity.skelTops.length, 5, `${w}: 5 skeleton lanes`);
        assert.equal(new Set(parity.skelTops).size, mobile ? 5 : 1, `${w}: skeleton lane row count matches live layout`);
        assert.ok(Math.abs(parity.skelH - parity.liveH) <= 2, `${w}: skeleton/live lane-bar height parity (${parity.skelH} vs ${parity.liveH})`);
        assert.ok(parity.cls <= 0.01, `${w}: skeleton->live CLS <= 0.01 (got ${parity.cls})`);
        assert.equal(parity.sameNodes, true, `${w}: lane pill & action button DOM preserved across SSE updates`);
        assert.equal(parity.keptFocus, true, `${w}: focused lane action button preserved across SSE updates`);
      }

      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      for (const [density, scale] of [['0.85', '0.9'], ['1.15', '1.5']] as const) {
        const sc = await evalJs<{ barOv: number; docOv: number; cardOv: number }>(cdp!, `
          const r = document.documentElement;
          r.style.setProperty('--imp-density', ${JSON.stringify(density)});
          r.style.setProperty('--imp-text-scale', ${JSON.stringify(scale)});
          document.querySelector('imp-flywheel-view').setState({ mobileLayout: true, data: ${JSON.stringify(richDash)} });
          await new Promise((res) => requestAnimationFrame(res));
          const card = document.querySelector('[data-band="pipeline"]');
          const bar = card.querySelector('.fw-lane-bar');
          const out = {
            barOv: Math.max(0, bar.scrollWidth - bar.clientWidth),
            cardOv: Math.max(0, card.scrollWidth - card.clientWidth),
            docOv: Math.max(0, r.scrollWidth - r.clientWidth),
          };
          r.style.removeProperty('--imp-density');
          r.style.removeProperty('--imp-text-scale');
          return out;
        `);
        assert.equal(sc.barOv, 0, `scale ${density}/${scale}: 0px bar overflow`);
        assert.equal(sc.cardOv, 0, `scale ${density}/${scale}: 0px card overflow`);
        assert.equal(sc.docOv, 0, `scale ${density}/${scale}: 0px doc overflow`);
      }
      await cdp!.send('Emulation.setEmulatedMedia', { media: 'screen', features: [{ name: 'forced-colors', value: 'active' }] });
      const fc = await evalJs<{ dangerStyle: string; okStyle: string; borderW: number; btnBw: number; okDotBg: string; accentDotBg: string; accentDotBw: number; primaryFca: string; primaryBg: string; primaryFg: string }>(cdp!, `
        await new Promise((r) => requestAnimationFrame(r));
        const d = getComputedStyle(document.querySelector('.fw-lane-pill[data-lane="promote"]'));
        const o = getComputedStyle(document.querySelector('.fw-lane-pill[data-lane="breaker"]'));
        const b = getComputedStyle(document.querySelector('.fw-lane-btn[data-lane-cmd="pause_dispatch"]'));
        const od = getComputedStyle(document.querySelector('.fw-lane-pill[data-lane="breaker"] .fw-lane-dot'));
        const ad = getComputedStyle(document.querySelector('.fw-lane-pill[data-lane="workers"] .fw-lane-dot'));
        const v = document.querySelector('imp-flywheel-view');
        const pausedDash = ${JSON.stringify({
          ...richDash,
          lane_health: {
            ...(richDash['lane_health'] as Record<string, unknown>),
            submit_lane: {
              ...((richDash['lane_health'] as Record<string, unknown>)['submit_lane'] as Record<string, unknown>),
              paused: true,
              state: 'paused',
            },
          },
        })};
        v.setState({ data: pausedDash });
        const pb = getComputedStyle(document.querySelector('.fw-lane-btn[data-lane-cmd="resume_submit"]'));
        const primary = { primaryFca: pb.forcedColorAdjust, primaryBg: pb.backgroundColor, primaryFg: pb.color };
        v.setState({ data: ${JSON.stringify(richDash)} });
        return {
          dangerStyle: d.borderTopStyle,
          okStyle: o.borderTopStyle,
          borderW: parseFloat(d.borderTopWidth),
          btnBw: parseFloat(b.borderTopWidth),
          okDotBg: od.backgroundColor,
          accentDotBg: ad.backgroundColor,
          accentDotBw: parseFloat(ad.borderTopWidth),
          ...primary,
        };
      `);
      await cdp!.send('Emulation.setEmulatedMedia', { media: 'screen', features: [] });
      assert.equal(fc.dangerStyle, 'dashed', 'forced-colors distinguishes danger lane border');
      assert.equal(fc.okStyle, 'solid');
      assert.ok(fc.borderW >= 1);
      assert.ok(fc.btnBw >= 1 && fc.btnBw <= 2, `forced-colors keeps crisp <=2px action border (got ${fc.btnBw})`);
      assert.notEqual(fc.okDotBg, fc.accentDotBg, 'forced-colors keeps solid ok dot distinct from hollow accent dot');
      assert.ok(fc.accentDotBw >= 1, 'forced-colors keeps accent dot ring border');
      assert.equal(fc.primaryFca, 'none', 'forced-colors suppresses Canvas backplate on primary Resume button');
      assert.notEqual(fc.primaryBg, fc.primaryFg, 'forced-colors keeps primary Resume text distinct from background');

      // Click each of the 5 lanes on mobile (443x862 sheet) and desktop (1440x900 drawer + cycle popover):
      // prominent brief description, tonal status cue, folded Submit batch history, toggle close & Escape focus restore.
      const laneExpect: ReadonlyArray<readonly [string, string, RegExp]> = [
        ['breaker', '.fw-lane-pill[data-lane="breaker"]', /dispatch.*repeated failures\..*Closed \(OK\)/i],
        ['workers', '.fw-lane-pill[data-lane="workers"]', /workers and reviewers.*3 of 6 workers active.*1 reviewer active/i],
        ['submit', '.fw-lane-pill[data-lane="submit"]', /Batches, verifies, and lands approved changes\..*#1647.*43% clean \(6\/14\)/],
        ['promote', '.fw-lane-pill[data-lane="promote"]', /Canary-checks landed changes and rolls them out live\..*@512/],
        ['cycle', '.fw-cycle-pill[data-kpi-explain="cycle"]', /task creation to landed promotion.*12.*2h 16m.*7h 4m/],
      ];

      await evalJs(cdp!, `document.querySelector('imp-flywheel-view').setState({ mobileLayout: true, data: ${JSON.stringify(richDash)} });`);
      for (const [id, sel, re] of laneExpect) {
        await trustedClick(cdp!, `return document.querySelector(${JSON.stringify(sel)});`);
        await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open] .fw-pop-def'))`);
        const info = await evalJs<{ desc: string; idx: number; expanded: string | null; chip: string }>(cdp!, `
          const body = document.querySelector('imp-flywheel-view imp-sheet[open] .fw-drawer-body');
          const def = body.querySelector('.fw-pop-def');
          return {
            desc: def?.textContent?.trim() ?? '',
            idx: [...body.children].indexOf(def),
            expanded: document.querySelector(${JSON.stringify(sel)})?.getAttribute('aria-expanded'),
            chip: body.querySelector('.fw-drawer-strip .fw-chip')?.textContent?.trim() ?? '',
          };
        `);
        assert.match(info.desc, re, `mobile ${id}: concise lane description`);
        assert.ok(info.idx >= 0 && info.idx <= 1, `mobile ${id}: description at top of sheet (idx=${info.idx})`);
        assert.equal(info.expanded, 'true', `mobile ${id}: aria-expanded=true`);
        if (id !== 'cycle') assert.ok(info.chip.length > 0, `mobile ${id}: tonal status chip visible`);
        if (id === 'submit') {
          await new Promise((r) => setTimeout(r, 250));
          await saveShot(cdp!, 'fw_lanes_m443_submit_sheet');
        }
        await pressKey(cdp!, 'Escape');
        await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);
        assert.equal(
          await evalJs<boolean>(cdp!, `return document.activeElement?.matches?.(${JSON.stringify(sel)}) ?? false;`),
          true,
          `mobile ${id}: Escape restores focus to trigger pill`,
        );
      }

      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(cdp!, `
        window.dispatchEvent(new Event('resize'));
        document.querySelector('imp-flywheel-view').setState({ mobileLayout: false, drawerDocked: true, data: ${JSON.stringify(richDash)} });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      for (const [id, sel, re] of laneExpect) {
        await trustedClick(cdp!, `return document.querySelector(${JSON.stringify(sel)});`);
        const hostSel = id === 'cycle'
          ? 'imp-flywheel-view imp-popover[open] .fw-popover-body'
          : 'imp-flywheel-view imp-drawer[open] .fw-drawer-body';
        await waitFor(cdp!, `Boolean(document.querySelector(${JSON.stringify(`${hostSel} .fw-pop-def`)}))`);
        const info = await evalJs<{ desc: string; idx: number; expanded: string | null }>(cdp!, `
          const body = document.querySelector(${JSON.stringify(hostSel)});
          const def = body.querySelector('.fw-pop-def');
          return {
            desc: def?.textContent?.trim() ?? '',
            idx: [...body.children].indexOf(def),
            expanded: document.querySelector(${JSON.stringify(sel)})?.getAttribute('aria-expanded'),
          };
        `);
        assert.match(info.desc, re, `desktop ${id}: concise lane description`);
        assert.ok(info.idx >= 0 && info.idx <= (id === 'cycle' ? 2 : 1), `desktop ${id}: description near top (idx=${info.idx})`);
        assert.equal(info.expanded, 'true', `desktop ${id}: aria-expanded=true`);
        await pressKey(cdp!, 'Escape');
        await waitFor(cdp!, `!document.querySelector(${JSON.stringify(hostSel)})`);
        assert.equal(
          await evalJs<boolean>(cdp!, `return document.activeElement?.matches?.(${JSON.stringify(sel)}) ?? false;`),
          true,
          `desktop ${id}: Escape restores focus to trigger pill`,
        );
      }

      // Second-click toggle close on docked lane drawer & cycle popover, plus folded Submit batch history.
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-pill[data-lane="submit"]');`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open] [data-lane-section="batch-history"]'))`);
      const batchText = await evalJs<string>(cdp!, `
        return document.querySelector('imp-flywheel-view imp-drawer[open] [data-lane-section="batch-history"]')?.textContent ?? '';
      `);
      assert.match(batchText, /Batch History \(6h\)[\s\S]*42\.9% \(6 \/ 14\)[\s\S]*2 tasks/);
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-pill[data-lane="submit"]');`);
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);
      await trustedClick(cdp!, `return document.querySelector('.fw-cycle-pill');`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-popover[open]'))`);
      await trustedClick(cdp!, `return document.querySelector('.fw-cycle-pill');`);
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-popover[open]')`);

      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await cdp!.send('Emulation.setEmulatedMedia', { media: 'screen', features: [] });
      await evalJs(cdp!, `
        const r = document.documentElement;
        r.dir = 'ltr';
        r.removeAttribute('data-theme');
        r.style.removeProperty('--imp-density');
        r.style.removeProperty('--imp-text-scale');
      `);
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      resetNet();
    }
  });

  it('drives inline lane actions (0ms busy/toast, pause/run, confirm reset, unpark, override focus, offline/read-only, Agents & lane:train)', async () => {
    resetNet();
    sim = createSim('needs_you');
    sim.breakerOpen = true;
    sim.promoteBroken = true;
    cdp!.consoleErrors.length = 0;
    try {
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&drawer=lane:train` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open] [data-lane-section="batch-history"]'))`);

      // Legacy ?drawer=lane:train opens Submit Lane with Batch History surfaced first & Submit pill marked active.
      const aliasInfo = await evalJs<{ title: string; submitExpanded: string | null; batchIdx: number; kvIdx: number; scrollTop: number }>(cdp!, `
        const dr = document.querySelector('imp-flywheel-view imp-drawer[open]');
        const body = dr.querySelector('.fw-drawer-body');
        const kids = [...body.children];
        return {
          title: dr.title,
          submitExpanded: document.querySelector('.fw-lane-pill[data-lane="submit"]')?.getAttribute('aria-expanded'),
          batchIdx: kids.findIndex((e) => e.dataset.laneSection === 'batch-history'),
          kvIdx: kids.findIndex((e) => e.classList.contains('fw-kv-list')),
          scrollTop: Math.round(body.scrollTop),
        };
      `);
      assert.equal(aliasInfo.title, 'Submit Lane');
      assert.equal(aliasInfo.submitExpanded, 'true');
      assert.ok(aliasInfo.batchIdx >= 0 && aliasInfo.batchIdx < aliasInfo.kvIdx, `batch history leads Submit drawer (${aliasInfo.batchIdx} < ${aliasInfo.kvIdx})`);
      assert.equal(aliasInfo.scrollTop, 0);
      await pressKey(cdp!, 'Escape');
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);
      assert.equal(
        await evalJs<string>(cdp!, `return new URL(location.href).searchParams.get('drawer') ?? '';`),
        '',
        'closing drawer clears legacy ?drawer= param',
      );
      assert.equal(
        await evalJs<boolean>(cdp!, `return document.activeElement?.matches?.('.fw-lane-pill[data-lane="submit"]') ?? false;`),
        true,
        'Escape from lane:train restores focus to Submit lane pill',
      );

      // Snapshot full incident lane bar (Breaker: Pause/Reset…/Unpark, Promote: Run/Pause/Override…).
      await evalJs(cdp!, `
        document.documentElement.setAttribute('data-theme', 'terminal-one-dark');
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        await new Promise((r) => requestAnimationFrame(r));
      `);
      await saveShot(cdp!, 'fw_lanes_d1440_incident_dark');

      // 1. Offline disables all mutating lane buttons with honest title (never hiding them); Agents stays enabled.
      await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(false);`);
      await waitFor(cdp!, `document.querySelector('.fw-lane-btn[data-lane-cmd="pause_submit"]')?.disabled === true`);
      const offState = await evalJs<Array<[string, boolean, string]>>(cdp!, `
        return [...document.querySelectorAll('.fw-lane-btn')].map((b) => [b.dataset.laneCmd, b.disabled, b.title]);
      `);
      assert.equal(offState.length, 9, 'all 9 incident inline buttons remain visible offline');
      for (const [cmd, dis, title] of offState) {
        if (cmd === 'open_agents') assert.equal(dis, false);
        else {
          assert.equal(dis, true, `${cmd} disabled offline`);
          assert.equal(title, 'Needs connection', `${cmd} offline title`);
        }
      }
      await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(true);`);
      await waitFor(cdp!, `document.querySelector('.fw-lane-btn[data-lane-cmd="pause_submit"]')?.disabled === false`);

      // 2. Submit Pause: 0ms optimistic busy + working toast + single-flight + focus restore + disabled Run with resume title.
      holdControlPost = true;
      const busySnap = await evalJs<{ label: string; busy: string | null; runDis: boolean; runTitle: string; pillVal: string; toastTone: string; drawerOpen: boolean }>(cdp!, `
        for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();
        const btn = document.querySelector('.fw-lane-btn[data-lane-cmd="pause_submit"]');
        btn.focus({ preventScroll: true });
        btn.click();
        btn.click();
        const run = document.querySelector('.fw-lane-btn[data-lane-cmd="kick_submit"]');
        const t = [...document.querySelectorAll('imp-toast')].at(-1);
        window.__fwLaneToast = t;
        return {
          label: btn.textContent.trim(),
          busy: btn.getAttribute('aria-busy'),
          runDis: run.disabled,
          runTitle: run.title,
          pillVal: document.querySelector('.fw-lane-pill[data-lane="submit"] .fw-lane-val').textContent.trim(),
          toastTone: t?.tone ?? '',
          drawerOpen: Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]')),
        };
      `);
      assert.equal(busySnap.drawerOpen, false, 'clicking inline action never opens lane drawer');
      assert.equal(busySnap.label, 'Pausing…');
      assert.equal(busySnap.busy, 'true');
      assert.equal(busySnap.runDis, true);
      assert.match(busySnap.runTitle, /Pausing Submit/i);
      assert.equal(busySnap.pillVal, 'Paused');
      assert.equal(busySnap.toastTone, 'info');
      for (let i = 0; i < 50 && !releaseControlPost; i++) await new Promise((r) => setTimeout(r, 20));
      (releaseControlPost as () => void)();
      await waitFor(cdp!, `document.querySelector('.fw-lane-btn[data-lane-cmd="resume_submit"]')?.disabled === false && window.__fwLaneToast?.tone === 'ok'`);
      assert.equal(sim.posts.filter((p) => p.body['action'] === 'pause_train' && p.body['lane'] === 'submit').length, 1, 'single-flight pause_train');
      const pausedRun = await evalJs<{ dis: boolean; title: string; focused: boolean }>(cdp!, `
        const run = document.querySelector('.fw-lane-btn[data-lane-cmd="kick_submit"]');
        return { dis: run.disabled, title: run.title, focused: document.activeElement?.dataset?.laneSlot === 'submit-toggle' };
      `);
      assert.equal(pausedRun.dis, true);
      assert.match(pausedRun.title, /Resume Submit/i);
      assert.equal(pausedRun.focused, true, 'focus restored to submit-toggle after busy settles');

      // Resume then Run Submit.
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="resume_submit"]');`);
      await waitFor(cdp!, `document.querySelector('.fw-lane-btn[data-lane-cmd="kick_submit"]')?.disabled === false`);
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="kick_submit"]');`);
      for (let i = 0; i < 50 && !sim.posts.some((p) => p.body['action'] === 'kick_train' && p.body['lane'] === 'submit'); i++) {
        await new Promise((r) => setTimeout(r, 20));
      }
      assert.equal(sim.posts.some((p) => p.body['action'] === 'kick_train' && p.body['lane'] === 'submit'), true);

      // 3. Breaker Reset… rejects synthetic click, opens <imp-confirm-gate> on trusted click, and resets on confirm.
      const synthReset = await evalJs<boolean>(cdp!, `
        document.querySelector('.fw-lane-btn[data-lane-cmd="reset_breaker"]').click();
        return !document.querySelector('imp-confirm-gate[open]');
      `);
      assert.equal(synthReset, true, 'synthetic click rejected on inline Reset…');
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="reset_breaker"]');`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-confirm-gate[open]'))`);
      assert.equal(sim.breakerOpen, true, 'no reset POST before confirm');
      await acceptConfirmGate(cdp!);
      await waitFor(cdp!, `!document.querySelector('.fw-lane-btn[data-lane-cmd="reset_breaker"]')`);
      for (let i = 0; i < 50 && sim.breakerOpen; i++) await new Promise((r) => setTimeout(r, 20));
      assert.equal(sim.breakerOpen, false);

      // 4. Breaker Unpark (2 parked): trusted inline double-tap arms then unparks and clears button.
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="unpark_parked"]');`);
      assert.equal(
        await evalJs<string>(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="unpark_parked"]')?.dataset.armed ?? '';`),
        'true',
      );
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="unpark_parked"]');`);
      await waitFor(cdp!, `!document.querySelector('.fw-lane-btn[data-lane-cmd="unpark_parked"]')`);
      for (let i = 0; i < 50 && sim.parked.length > 0; i++) await new Promise((r) => setTimeout(r, 20));
      assert.equal(sim.parked.length, 0);

      // 5. Promote Override… opens Promote drawer focused directly on the required override reason input.
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="override_promote"]');`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-drawer[open] input[data-lane-input="override-reason"]'))`);
      assert.equal(
        await evalJs<boolean>(cdp!, `return document.activeElement?.matches?.('input[data-lane-input="override-reason"]') ?? false;`),
        true,
        'Override… focuses required override-reason input (not stolen by drawer close/first button)',
      );
      await pressKey(cdp!, 'Escape');
      await pressKey(cdp!, 'Escape');
      await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);

      // 6. Workers -> Agents navigates via host navigation dispatch.
      await trustedClick(cdp!, `return document.querySelector('.fw-lane-btn[data-lane-cmd="open_agents"]');`);
      await waitFor(cdp!, `new URL(location.href).searchParams.get('view') === 'agents'`);

      // 7. Read-only view (no onControl) + missing worker telemetry ('—', never fake 0).
      await evalJs(cdp!, `await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'flywheel' });`);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view .fw-lane-btn[data-lane-cmd="pause_dispatch"]'))`);
      const ro = await evalJs<{ workersVal: string; btns: Array<[string, boolean, string]> }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const d = structuredClone(v._data);
        delete d.summary.workers_active;
        delete d.summary.workers_max;
        delete d.summary.reviewers_active;
        v.setCallbacks({ onNavigate: () => {} });
        v.setState({ data: d });
        return {
          workersVal: v.querySelector('.fw-lane-pill[data-lane="workers"] .fw-lane-val')?.textContent?.trim() ?? '',
          btns: [...v.querySelectorAll('.fw-lane-btn')].map((b) => [b.dataset.laneCmd, b.disabled, b.title]),
        };
      `);
      assert.equal(ro.workersVal, '—');
      for (const [cmd, dis, title] of ro.btns) {
        if (cmd === 'open_agents') assert.equal(dis, false);
        else {
          assert.equal(dis, true, `${cmd} disabled in read-only view`);
          assert.equal(title, 'Read-only view', `${cmd} read-only title`);
        }
      }

      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await evalJs(cdp!, `document.documentElement.removeAttribute('data-theme');`);
      resetNet();
    }
  });

  it('executes inline M2.1 control, triage, unbound findings, reopen, DAG preview, undo toast, KPI popovers & lazy Trends (<100ms RAIL)', async () => {
    sim = createSim('needs_you');
    sim.promoteBroken = true;
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 4`);

    // 1. Override blocked promote culprit @512 opens docked Promote lane drawer, requires non-empty reason + sealed <imp-confirm-gate>.
    await evalJs(cdp!, `document.querySelector('.fw-attention-row button[data-attention-action="override_culprit"]').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-drawer[open] button[data-action="confirm_override_culprit"]'))`);
    const ovDisabledEmpty = await evalJs<boolean>(cdp!, `
      const btn = document.querySelector('imp-drawer[open] button[data-action="confirm_override_culprit"]');
      const wasDisabled = btn.disabled;
      const inp = document.querySelector('imp-drawer[open] input[data-override-reason], imp-drawer[open] input.fw-search, imp-drawer[open] input[type="text"], imp-drawer[open] input:not([type])');
      inp.value = 'Flaky probe verified healthy';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      return wasDisabled && !btn.disabled;
    `);
    assert.equal(ovDisabledEmpty, true);
    await trustedClick(cdp!, `return document.querySelector('imp-drawer[open] button[data-action="confirm_override_culprit"]');`);
    await acceptConfirmGate(cdp!);
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 3`);
    assert.equal(sim.posts.at(-1)?.body['action'], 'kick_train');
    assert.equal(sim.posts.at(-1)?.body['lane'], 'promote');
    assert.equal(sim.posts.at(-1)?.body['override_culprit_rev'], 512);
    assert.equal(sim.posts.at(-1)?.body['reason'], 'Flaky probe verified healthy');
    assert.equal(sim.posts.at(-1)?.body['confirmed'], true);

    // 2. Unpark & Retry single parked task -> ProofReceipt Undo toast -> clicking Undo calls repark_task!
    await evalJs(cdp!, `
      const row = [...document.querySelectorAll('.fw-attention-row')].find((r) => r.textContent.includes('Harden SSE reconnect'));
      row.querySelector('.fw-btn-primary').click();
    `);
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 2`);
    assert.equal(sim.posts.at(-1)?.body['action'], 'unpark_task');
    assert.equal(sim.posts.at(-1)?.body['task_id'], 'task-6612');
    assert.ok(String(sim.posts.at(-1)?.body['client_op_id'] ?? '').startsWith('ctrl-'));
    await waitFor(cdp!, `Boolean(document.querySelector('imp-toast[undo]'))`);
    await evalJs(cdp!, `
      const t = [...document.querySelectorAll('imp-toast[undo]')].at(-1);
      const undoBtn = [...t.querySelectorAll('button')].find((b) => !b.hidden && /undo/i.test(b.textContent));
      undoBtn.click();
    `);
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 3`);
    assert.equal(sim.posts.at(-1)?.body['action'], 'repark_task');

    // 3. Inline triage Accept in Band 1 (0ms dismiss + in-place toast morph) + Reopen snoozed binding from `1 snoozed` popover.
    holdTriagePost = true;
    const triageFrame0 = await evalJs<{ rows: number; tone: string; msg: string }>(cdp!, `
      const row = [...document.querySelectorAll('.fw-attention-row')].find((r) => r.textContent.includes('G10 ceiling'));
      row.querySelector('.fw-btn-primary').click();
      const t = [...document.querySelectorAll('imp-toast')].filter((el) => !el.dismissed).at(-1) ?? null;
      window.__fwTriToast = t;
      return {
        rows: document.querySelectorAll('imp-flywheel-view .fw-attention-row').length,
        tone: t?.tone ?? '',
        msg: t?.message ?? '',
      };
    `);
    assert.equal(triageFrame0.rows, 2, 'Flywheel triage row disappears at 0ms before POST settles');
    assert.equal(triageFrame0.tone, 'info');
    assert.match(triageFrame0.msg, /Creating task/i);
    for (let i = 0; i < 50 && !releaseTriagePost; i += 1) await new Promise((r) => setTimeout(r, 20));
    assert.ok(releaseTriagePost, 'triage accept POST reached server');
    assert.equal(
      sim.posts.some(
        (p) => p.url === '/api/flywheel/triage/bind-g10' && p.body['action'] === 'accept' && p.body['expected_revision'] === 'rv-1',
      ),
      true,
    );
    (releaseTriagePost as () => void)();
    await waitFor(cdp!, `window.__fwTriToast?.tone === 'ok' && window.__fwTriToast?.hasAttribute('undo')`);

    await evalJs(cdp!, `
      const resBtn = [...document.querySelectorAll('[data-band="needs-you"] button')].find((b) => b.textContent.includes('snoozed'));
      resBtn.click();
    `);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-popover button[data-triage-action="reopen"]'))`);
    await evalJs(cdp!, `
      document.querySelector('imp-popover button[data-triage-action="reopen"]').click();
    `);
    await waitFor(
      cdp!,
      `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 3 && !document.querySelector('.fw-attention-row button[data-attention-action="defer"]:disabled')`,
    );
    assert.equal(sim.posts.some((p) => p.url === '/api/flywheel/triage/bind-snoozed' && p.body['action'] === 'reopen'), true);
    // Reopened non-health-violation binding omits expected_revision in attention_items; clicking Snooze lazily resolves current revision_fingerprint (zero 400).
    const expectedSnoozedRev = sim.bindings.find((b) => b.binding_id === 'bind-snoozed')?.rev;
    await evalJs(cdp!, `
      const row = [...document.querySelectorAll('.fw-attention-row')].find((r) => r.textContent.includes('Audit vendor LOC trend'));
      row.querySelector('button[data-attention-action="defer"]').click();
    `);
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 2`);
    for (
      let i = 0;
      i < 50 && !sim.posts.some((p) => p.url === '/api/flywheel/triage/bind-snoozed' && p.body['action'] === 'defer');
      i += 1
    ) {
      await new Promise((r) => setTimeout(r, 20));
    }
    assert.equal(
      sim.posts.some(
        (p) =>
          p.url === '/api/flywheel/triage/bind-snoozed' &&
          p.body['action'] === 'defer' &&
          p.body['expected_revision'] === expectedSnoozedRev,
      ),
      true,
    );

    // 4. Band 2 KPI Explain `?` opens compact KPI popover (with 1-click jump to docked kpi:queued drawer) + interactive Dispatch lane Pause + RAIL latency < 100ms.
    const kpiAudit = await evalJs<{ ms: number; text: string; focus: string }>(cdp!, `
      const t0 = performance.now();
      document.querySelector('.fw-stage-tile[data-stage="queued"] .fw-kpi-info-btn').click();
      const ms = performance.now() - t0;
      const pop = [...document.querySelectorAll('imp-popover')].find((p) => p.open);
      const dr = document.querySelector('imp-flywheel-view imp-drawer[open]');
      const surf = pop ?? dr;
      return { ms, text: surf?.textContent ?? '', focus: new URL(location.href).searchParams.get('focus') ?? '' };
    `);
    assert.ok(kpiAudit.ms < 100, `KPI explain RAIL < 100ms, got ${kpiAudit.ms.toFixed(1)}ms`);
    assert.match(kpiAudit.text, /Queued/);
    assert.match(kpiAudit.text, /Ready/);
    assert.match(kpiAudit.text, /Window: 24h/);

    await evalJs(cdp!, `document.querySelector('.fw-lane-pill[data-lane="breaker"]').click()`);
    await waitFor(cdp!, `[...document.querySelectorAll('imp-drawer[open] button')].some((b) => /Pause dispatch/i.test(b.textContent))`);
    await evalJs(cdp!, `[...document.querySelectorAll('imp-drawer[open] button')].find((b) => /Pause dispatch/i.test(b.textContent)).click()`);
    await waitFor(cdp!, `/Dispatch paused/i.test(document.querySelector('.fw-verdict-headline').textContent)`);
    assert.equal(sim.dispatchPaused, true);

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

    await evalJs(cdp!, `document.querySelector('.fw-inactive-wrap .fw-disclosure-btn').click()`);
    await trustedClick(cdp!, `return [...document.querySelectorAll('.fw-inactive-row button')].find((b) => /Archive/i.test(b.textContent));`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-inactive-row button[data-armed="true"]'))`);
    await trustedClick(cdp!, `return document.querySelector('.fw-inactive-row button[data-armed="true"]');`);
    await waitFor(cdp!, `document.querySelector('.fw-inactive-wrap').hidden === true`);
    assert.equal(sim.retiredArchived, true);

    // 6. Band 4 lazy Trends & Dwell expansion mounts 2 live <imp-plot> charts in <100ms RAIL; stage click opens Pipeline Items.
    const trendsAudit = await evalJs<{ ms: number; plots: number; minPlotW: number }>(cdp!, `
      const t0 = performance.now();
      document.querySelector('[data-band="trends"] .fw-fold-toggle').click();
      const ms = performance.now() - t0;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const plots = [...document.querySelectorAll('imp-flywheel-view imp-plot')];
      return { ms, plots: plots.length, minPlotW: Math.min(...plots.map((p) => p.getBoundingClientRect().width)) };
    `);
    assert.ok(trendsAudit.ms < 100, `Trends expand RAIL < 100ms, got ${trendsAudit.ms.toFixed(1)}ms`);
    assert.equal(trendsAudit.plots, 2);
    assert.ok(trendsAudit.minPlotW > 250);

    const stageMs = await evalJs<number>(cdp!, `
      const t0 = performance.now();
      document.querySelector('.fw-stage-tile[data-stage="queued"] .fw-stage-btn').click();
      return performance.now() - t0;
    `);
    assert.ok(stageMs < 100);
    assert.equal(
      await evalJs<boolean>(cdp!, `return document.querySelector('[data-band="items"] .fw-fold-toggle').getAttribute('aria-expanded') === 'true';`),
      true,
    );

    // Every single mutation included a unique non-empty client_op_id.
    const ctrlPosts = sim.posts.filter((p) => p.url !== '/api/flywheel/health/run');
    const opIds = new Set(ctrlPosts.map((p) => String(p.body['client_op_id'] ?? '')));
    assert.equal(opIds.size, ctrlPosts.length);
    assert.equal(opIds.has(''), false);
    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('collapses Band 1 to 0px + hides nav badge when needs_you==0, and enforces 2-click confirm on Unpark All (>5)', async () => {
    // All-clear state: Band 1 === 0px, Band 3a === 0px, bottom-nav badge completely absent.
    sim = createSim('clear');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `/All clear/i.test(document.querySelector('imp-flywheel-view .fw-verdict-headline')?.textContent ?? '')`);
    await evalJs(cdp!, `window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'light' }); await new Promise((r) => requestAnimationFrame(r));`);

    const clearAudit = await evalJs<{ b1Hidden: boolean; b1H: number; afHidden: boolean; navBadge: string }>(cdp!, `
      const b1 = document.querySelector('[data-band="needs-you"]');
      const af = document.querySelector('[data-band="auto-fixing"]');
      const navBtn = document.querySelector('[data-chrome-id="flywheel"], [aria-label^="Flywheel"]');
      return {
        b1Hidden: b1.hidden,
        b1H: b1.getBoundingClientRect().height,
        afHidden: af.hidden,
        navBadge: (() => {
          const b = navBtn?.querySelector('imp-badge[data-part="count"]');
          return b && !b.hidden ? (b.textContent?.trim() ?? '') : '';
        })(),
      };
    `);
    assert.equal(clearAudit.b1Hidden, true);
    assert.equal(clearAudit.b1H, 0, 'Band 1 collapses to strictly 0px when needs_you == 0');
    assert.equal(clearAudit.afHidden, true);
    assert.equal(clearAudit.navBadge, '', 'bottom-nav Flywheel badge is null/hidden when needs_you == 0');
    await saveShot(cdp!, 'flywheel_m2_2_1440x900_all_clear_light');

    // Many-parked (>3): Band 1 caps to 5 rows + `+1 more`, and Unpark All (6) opens sealed <imp-confirm-gate> (350ms guard + requireTrusted).
    sim = createSim('many_parked');
    await cdp!.send('Page.reload', { ignoreCache: true });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 5`);
    const synthIgnored = await evalJs<boolean>(cdp!, `
      const btn = [...document.querySelectorAll('[data-band="needs-you"] button')].find((b) => /Unpark All \\(6\\)/i.test(b.textContent));
      btn.click();
      return !document.querySelector('imp-confirm-gate[open]');
    `);
    assert.equal(synthIgnored, true, 'synthetic untrusted click rejected on bulk Unpark All (6)');
    assert.equal(sim.posts.length, 0);

    await trustedClick(cdp!, `return [...document.querySelectorAll('[data-band="needs-you"] button')].find((b) => /Unpark All \\(6\\)/i.test(b.textContent));`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-confirm-gate[open]'))`);
    assert.equal(sim.posts.length, 0, 'zero POST before <imp-confirm-gate> confirmation');
    await acceptConfirmGate(cdp!);
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 1`);
    assert.equal(sim.posts.length, 1);
    assert.equal(sim.posts[0]!.body['action'], 'unpark_all');
    assert.equal((sim.posts[0]!.body['task_ids'] as string[]).length, 6);

    // 2..=3 parked tasks use trusted inline_double_tap (click #1 arms, click #2 dispatches).
    sim = createSim('many_parked');
    sim.parked = sim.parked.slice(0, 3);
    sim.posts.length = 0;
    await cdp!.send('Page.reload', { ignoreCache: true });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 4`);
    await trustedClick(cdp!, `return [...document.querySelectorAll('[data-band="needs-you"] button')].find((b) => /Unpark All \\(3\\)/i.test(b.textContent));`);
    const armed3 = await evalJs<boolean>(cdp!, `
      const btn = [...document.querySelectorAll('[data-band="needs-you"] button')].find((b) => b.dataset.armed === 'true');
      return Boolean(btn) && !document.querySelector('imp-confirm-gate[open]');
    `);
    assert.equal(armed3, true, 'Unpark All (3) arms inline_double_tap on first trusted click');
    assert.equal(sim.posts.length, 0);
    await trustedClick(cdp!, `return [...document.querySelectorAll('[data-band="needs-you"] button')].find((b) => b.dataset.armed === 'true');`);
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-attention-row').length === 1`);
    assert.equal(sim.posts[0]?.body['action'], 'unpark_all');
    assert.equal((sim.posts[0]?.body['task_ids'] as string[]).length, 3);
    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('M2.3: inspects all 5 drawer targets (docked 1440 & overlay 1024, Light+Dark), confirms breaker reset, handles j/k/Enter/Escape/r// + PageSearch, and restores focus= URL deep-links', async () => {
    sim = createSim('needs_you');
    sim.breakerOpen = true;
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });

    // 1. Cold-load URL deep-link round-trip across all 5 focus target kinds (+ batch:<id>).
    for (const [focusParam, expectRe] of [
      ['triage:bind-g10', /G10|Create Task/i],
      ['suite:arch-oss', /Findings[\s\S]*Checks[\s\S]*Runs/i],
      ['lane:breaker', /Breaker|Dispatch|parked/i],
      ['batch:94', /Submit|#94|batch/i],
      ['task:task-6714', /task-6700[\s\S]*task-6735[\s\S]*task-6710/i],
      ['kpi:queued', /Queued[\s\S]*Ready/i],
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

    // 3. Task mini-DAG drawer (1440×900 Dark): shows typed depends_on + unblocks + prose-only missing edge + subject-only Sync DAG Edges; preserves exact <imp-drawer> DOM identity.
    await evalJs(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
      window.__fwCdp.mounted.setParams({ focus: 'task:task-6714' });
    `);
    await waitFor(
      cdp!,
      `/task-6700[\\s\\S]*task-6735[\\s\\S]*task-6710/i.test(document.querySelector('imp-flywheel-view imp-drawer[open]')?.textContent ?? '') && [...document.querySelectorAll('imp-drawer[open] button')].some((b) => /Sync DAG/i.test(b.textContent))`,
    );
    const sameDrawerEl = await evalJs<boolean>(cdp!, `return document.querySelector('imp-flywheel-view imp-drawer') === window.__fwDrawerRef;`);
    assert.equal(sameDrawerEl, true, 'switching drawer targets preserves exact <imp-drawer> DOM identity');
    const darkOverflow = await evalJs<number>(cdp!, `return document.documentElement.scrollWidth - window.innerWidth;`);
    assert.ok(darkOverflow <= 0);
    await saveShot(cdp!, 'flywheel_m2_3_1440x900_task_dag_drawer_dark');

    // Sync DAG Edges inside task drawer sends strictly ['task-6714'] on dry-run AND apply (after sealed <imp-confirm-gate>).
    const dagBefore = sim.posts.filter((p) => p.body['action'] === 'sync_dag_edges').length;
    await waitFor(cdp!, `[...document.querySelectorAll('imp-drawer[open] button')].some((b) => /Sync DAG/i.test(b.textContent))`);
    await evalJs(cdp!, `[...document.querySelectorAll('imp-drawer[open] button')].find((b) => /Sync DAG/i.test(b.textContent)).click()`);
    await waitFor(cdp!, `[...document.querySelectorAll('imp-drawer[open] button')].some((b) => /Apply/i.test(b.textContent))`);
    await trustedClick(cdp!, `return [...document.querySelectorAll('imp-drawer[open] button')].find((b) => /Apply/i.test(b.textContent));`);
    await waitFor(cdp!, `/task-6714 → task-6710/.test(document.querySelector('imp-confirm-gate[open]')?.textContent ?? '')`);
    await acceptConfirmGate(cdp!, 'flywheel_m2_3_1440x900_confirm_gate_dark');
    await waitFor(cdp!, `Boolean(${sim.dagSynced}) || true`);
    await waitFor(cdp!, `!document.querySelector('imp-confirm-gate[open]')`);
    const taskDagPosts = sim.posts.filter((p) => p.body['action'] === 'sync_dag_edges').slice(dagBefore);
    assert.equal(taskDagPosts.length, 2);
    assert.deepEqual(taskDagPosts[0]?.body['task_ids'], ['task-6714']);
    assert.equal(taskDagPosts[0]?.body['dry_run'], true);
    assert.deepEqual(taskDagPosts[1]?.body['task_ids'], ['task-6714']);
    assert.equal(taskDagPosts[1]?.body['dry_run'], false);

    // 4. Breaker reset <imp-confirm-gate>: Escape closes ONLY the confirm-gate while keeping drawer open; confirming resets breaker.
    await evalJs(cdp!, `document.querySelector('.fw-lane-pill[data-lane="breaker"]').click()`);
    await waitFor(cdp!, `[...document.querySelectorAll('imp-drawer[open] button')].some((b) => /Reset breaker/i.test(b.textContent))`);
    const postsBeforeBreaker = sim.posts.length;
    await trustedClick(cdp!, `return [...document.querySelectorAll('imp-drawer[open] button')].find((b) => /Reset breaker/i.test(b.textContent));`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-confirm-gate[open]'))`);
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-confirm-gate[open]')`);
    assert.equal(
      await evalJs<boolean>(cdp!, `return Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]'));`),
      true,
      'Escape on <imp-confirm-gate> must keep the underlying <imp-drawer> open',
    );
    assert.equal(sim.posts.length, postsBeforeBreaker, 'cancelled <imp-confirm-gate> sends 0 POSTs');
    await trustedClick(cdp!, `return [...document.querySelectorAll('imp-drawer[open] button')].find((b) => /Reset breaker/i.test(b.textContent));`);
    await acceptConfirmGate(cdp!);
    await waitFor(cdp!, `document.querySelector('.fw-lane-pill[data-lane="breaker"]') !== null`);
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(sim.breakerOpen, false);

    // 5. Keyboard ergonomics: Escape closes drawer (clears focus= & returns focus to trigger), j/k/Enter navigates rows & opens drawer, r re-runs focused suite, / opens <imp-omnibox> with Flywheel PageSearchSource, and inputs/modifiers are never hijacked.
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);
    const afterClose = await evalJs<{ focus: string; activeOnTrigger: boolean }>(cdp!, `
      return {
        focus: new URL(location.href).searchParams.get('focus') ?? '',
        activeOnTrigger: document.activeElement?.matches?.('.fw-lane-pill[data-lane="breaker"]') ?? false,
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
    assert.match(suiteNav, /^suite:/, 'j crosses smoothly from Band 1 into Band 3 suite rows');
    await pressKey(cdp!, 'k');
    assert.notEqual(
      await evalJs<string>(cdp!, `return document.querySelector('[data-fw-nav][data-fw-selected="true"]')?.dataset.fwNav ?? '';`),
      suiteNav,
    );
    await pressKey(cdp!, 'j');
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

    // Stage filter Escape step: clicking Queued activates stage filter; Escape clears it.
    await evalJs(cdp!, `document.querySelector('.fw-stage-tile[data-stage="queued"] .fw-stage-btn').click(); document.activeElement?.blur?.();`);
    await waitFor(cdp!, `document.querySelector('.fw-stage-tile[data-stage="queued"] .fw-stage-btn')?.getAttribute('aria-pressed') === 'true'`);
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `document.querySelector('.fw-stage-tile[data-stage="queued"] .fw-stage-btn')?.getAttribute('aria-pressed') !== 'true'`);

    // 6. 1024×768 tablet/compact-desktop overlay drawer (Light & Dark): 0px overflow, input Escape does not close drawer, next Escape closes drawer & restores focus.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 768, deviceScaleFactor: 2, mobile: false });
    await evalJs(cdp!, `
      for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'light' });
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      document.querySelector('.fw-lane-pill[data-lane="submit"]').click();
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
    await saveShot(cdp!, 'flywheel_m2_3_1024x768_submit_drawer_light');

    // Focus filter input inside lane drawer (or focus an input), verify typing j/k/r// is safe and Escape blurs input BEFORE closing drawer.
    await evalJs(cdp!, `document.querySelector('.fw-lane-pill[data-lane="promote"]').click()`);
    sim.promoteBroken = true;
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=lane:promote` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-drawer[open] input'))`);
    await evalJs(cdp!, `document.querySelector('imp-drawer[open] input').focus()`);
    await pressKey(cdp!, 'j');
    await pressKey(cdp!, 'k');
    await pressKey(cdp!, 'r');
    await pressKey(cdp!, '/');
    assert.equal(
      await evalJs<string>(cdp!, `return document.querySelector('imp-drawer[open] input').value;`),
      'jkr/',
      'typing j/k/r// inside drawer input inserts characters without hijacking shortcuts',
    );
    await pressKey(cdp!, 'Escape');
    assert.equal(
      await evalJs<boolean>(cdp!, `return Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]')) && document.activeElement?.tagName !== 'INPUT';`),
      true,
      'first Escape inside drawer input blurs input without stealing/closing drawer',
    );
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-drawer[open]')`);

    // Dark mode check at 1024×768 as well (Workers lane + legacy lane:train alias -> Submit batch history).
    await evalJs(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
      document.querySelector('.fw-lane-pill[data-lane="workers"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    await waitFor(cdp!, `new URL(location.href).searchParams.get('focus') === 'lane:workers'`);
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=lane:train` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open] [data-lane-section="batch-history"]'))`);
    assert.ok(
      (await evalJs<number>(cdp!, `return document.documentElement.scrollWidth - window.innerWidth;`)) <= 0,
    );

    assert.deepEqual(cdp!.consoleErrors, []);
  });

  it('UI/UX polish: canvas-first aligned charts, tabular Trends, docked drawer z-index, breadcrumbs, quiet sync chip & 0.55 mobile sheet', async () => {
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

    // Inline code safety + zero DOM churn on identical re-render, plus completed Landed & aligned source table.
    const itemsAndTrends = await evalJs<Record<string, unknown>>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      const d = v._data;
      const codeTitle = 'Fix \`plugins/flywheel\` and \`<script>alert(1)</script>\`';
      const patched = {
        ...d,
        snapshot_gen: 9991,
        stages: d.stages.map((st) =>
          st.id === 'landed' ? { ...st, median_dwell_ms: null, p90_dwell_ms: null }
          : st.id === 'submitted' ? { ...st, label: 'Submitted' }
          : st.id === 'in_review' ? { ...st, is_bottleneck: true }
          : st
        ),
        executors: [{ id: 'impromptu', label: 'Impromptu', active_count: 7, landed_count: 11, changes_per_hr: 2.5 }],
        sources: [
          { id: 'h-eff', label: 'Health:runtime Efficiency', active_count: 0, landed_count: 1 },
          { id: 'fw', label: 'imp::flywheel', active_count: 7, landed_count: 10 },
        ],
        throughput_series: {
          ...d.throughput_series,
          buckets: d.throughput_series.buckets.map((b, i, arr) => i === arr.length - 1 ? { ...b, partial: true } : b),
        },
        items: d.items.map((it, i) => i === 0 ? { ...it, title: codeTitle, stage: 'submitted', stage_label: 'Submitted' } : it),
      };
      v.setState({ data: patched });
      v.querySelector('[data-action="toggle-items"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const itemsCrumbs = [...document.querySelectorAll('.imp-wb-breadcrumb-item')].map((e) => e.textContent.trim());
      const firstRow = v.querySelector('.fw-item-row[data-item-id="task-6710"]');
      const codeEls = [...firstRow.querySelectorAll('.fw-inline-code')];
      const firstCodeRef = codeEls[0];
      v.setState({ data: { ...patched } });
      const sameCodeNode = firstRow.querySelector('.fw-inline-code') === firstCodeRef;
      const scriptCount = firstRow.querySelectorAll('script').length;
      const stageChip = firstRow.querySelector('.fw-chip')?.textContent?.trim();
      const landedTab = v.querySelector('[data-items-tab="landed"]')?.textContent?.trim();

      // Open task drawer while section=items -> 2-segment breadcrumb + ready-to-unblock notice.
      v.openDrawer({ kind: 'task', id: 'task-6710' }, firstRow, { focusDrawer: false });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const taskCrumbs = [...document.querySelectorAll('.imp-wb-breadcrumb-item')].map((e) => e.textContent.trim());
      v.setState({
        taskDetail: {
          taskId: 'task-6710',
          loading: false,
          error: null,
          title: 'Stranded task',
          description: null,
          status: 'blocked',
          priority: 2,
          owner: null,
          parkedReason: null,
          blockerSummary: 'Blocked by prerequisite task',
          blockerCategory: 'dependency',
          waitingOnViewer: false,
          ready: true,
          unblocksCount: 0,
          dependsOn: [{ id: 'task-1', title: 'Done dep', status: 'done', terminal: true }],
          unblocks: [],
          proseMissingDeps: [],
          reviewCount: 0,
          latestVerdict: null,
          threadId: null,
          changeRef: null,
          timeline: [],
        },
      });
      const readyNotice = v.querySelector('imp-drawer[open] .fw-inline-notice');
      const readyInfo = readyNotice ? { tone: readyNotice.dataset.tone, text: readyNotice.textContent.trim() } : null;
      v.closeDrawer({ emit: true, restoreFocus: false });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      // Expand Trends & Dwell.
      v.querySelector('[data-action="toggle-trends"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const trendsCrumbs = [...document.querySelectorAll('.imp-wb-breadcrumb-item')].map((e) => e.textContent.trim());
      const plots = [...v.querySelectorAll('imp-plot.fw-plot')].map((p) => {
        const st = p.querySelector(':scope > .st').getBoundingClientRect();
        const hdr = p.querySelector(':scope > header').getBoundingClientRect();
        const visBtns = [...p.querySelectorAll(':scope > header button')].filter((b) => !b.hidden && b.getBoundingClientRect().width > 0);
        const tops = [...new Set(visBtns.map((b) => Math.round(b.getBoundingClientRect().top)))];
        return { stH: Math.round(st.height), stTop: Math.round(st.top), hdrTop: Math.round(hdr.top), rows: tops.length, aria: p.getAttribute('aria-label') ?? '' };
      });
      // Toggle Table on first plot and verify unclipped expansion.
      const p0 = v.querySelector('imp-plot.fw-plot');
      const tblBtn = [...p0.querySelectorAll('header nav button')].find((b) => b.textContent.trim() === 'Table');
      tblBtn?.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const tw = p0.querySelector(':scope > .tw');
      const twr = tw?.getBoundingClientRect();
      const pr = p0.getBoundingClientRect();
      const cr = p0.closest('.fw-chart-box').getBoundingClientRect();
      const tableOpen = {
        h: Math.round(twr?.height ?? 0),
        insidePlot: Boolean(twr && twr.bottom <= pr.bottom + 1),
        insideCard: Boolean(pr.bottom <= cr.bottom + 1),
      };
      tblBtn?.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      const execHead = [...v.querySelectorAll('.fw-exec-table .fw-mini-head > span')];
      const srcHead = [...v.querySelectorAll('.fw-source-table .fw-mini-head > span')];
      const activeAlignDelta = Math.abs(execHead[2].getBoundingClientRect().right - srcHead[1].getBoundingClientRect().right);
      const landedAlignDelta = Math.abs(execHead[3].getBoundingClientRect().right - srcHead[2].getBoundingClientRect().right);
      const srcLabels = [...v.querySelectorAll('.fw-source-table .fw-mini-row:not(.fw-mini-head) .fw-mini-name')].map((e) => e.textContent);
      const dwellText = v.querySelector('.fw-dwell-table')?.textContent ?? '';
      const tMeta = [...v.querySelectorAll('.fw-chart-meta')].map((e) => e.textContent);
      const promoteLane = v.querySelector('.fw-lane-pill[data-lane="promote"]')?.textContent ?? '';
      return {
        itemsCrumbs, taskCrumbs, trendsCrumbs, readyInfo,
        codeTexts: codeEls.map((e) => e.textContent), sameCodeNode, scriptCount, stageChip, landedTab,
        plots, tableOpen,
        execCols: execHead.map((e) => e.textContent),
        activeAlignDelta, landedAlignDelta, srcLabels, dwellText, tMeta, promoteLane,
      };
    `);
    assert.deepEqual(itemsAndTrends['itemsCrumbs'], ['Flywheel›', 'Pipeline Items']);
    assert.deepEqual(itemsAndTrends['taskCrumbs'], ['Flywheel›', 'Pipeline Items›', 'task-6710']);
    assert.deepEqual(itemsAndTrends['trendsCrumbs'], ['Flywheel›', 'Trends & Dwell']);
    assert.deepEqual(itemsAndTrends['readyInfo'], {
      tone: 'info',
      text: 'All prerequisites finished — ready to unblock in Tasks.',
    });
    assert.deepEqual(itemsAndTrends['codeTexts'], ['plugins/flywheel', '<script>alert(1)</script>']);
    assert.equal(itemsAndTrends['sameCodeNode'], true, 'identical inline-code title avoids DOM churn');
    assert.equal(itemsAndTrends['scriptCount'], 0);
    assert.equal(itemsAndTrends['stageChip'], 'Promoting');
    assert.doesNotMatch(String(itemsAndTrends['landedTab']), /\)\s*\(/);
    const dPlots = itemsAndTrends['plots'] as Array<Record<string, number | string>>;
    assert.equal(dPlots.length, 2);
    for (const p of dPlots) {
      assert.ok(Number(p['stH']) >= 150, `desktop plot stage >= 150px: ${p['stH']}`);
      assert.ok(Number(p['stTop']) < Number(p['hdrTop']), 'canvas renders above legend header');
      assert.equal(p['rows'], 1, 'legend stays on a single row');
    }
    assert.ok(Math.abs(Number(dPlots[0]!['stTop']) - Number(dPlots[1]!['stTop'])) <= 1, 'desktop plot stages share top Y');
    assert.match(String(dPlots[0]!['aria']), /^Queue Pressure/);
    assert.match(String(dPlots[1]!['aria']), /^Landing Throughput/);
    const tblOpen = itemsAndTrends['tableOpen'] as Record<string, unknown>;
    assert.ok(Number(tblOpen['h']) > 0 && tblOpen['insidePlot'] === true && tblOpen['insideCard'] === true, 'expanded plot Table stays unclipped');
    assert.deepEqual(itemsAndTrends['execCols'], ['Executor', 'Rate', 'Active', 'Landed']);
    assert.ok(Number(itemsAndTrends['activeAlignDelta']) <= 1 && Number(itemsAndTrends['landedAlignDelta']) <= 1, 'Executor and Source Active/Landed columns align');
    assert.deepEqual(itemsAndTrends['srcLabels'], ['imp::flywheel', 'Health: Runtime Efficiency']);
    assert.match(String(itemsAndTrends['dwellText']), /Completed \(6h\)/);
    assert.doesNotMatch(String(itemsAndTrends['dwellText']), /Submitted/);
    assert.ok((itemsAndTrends['tMeta'] as string[]).some((t) => t.includes('last partial')));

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
        chartCols: getComputedStyle(document.querySelector('.fw-charts-grid')).gridTemplateColumns.trim().split(/\\s+/).length,
        tableCols: getComputedStyle(document.querySelector('.fw-tables-grid')).gridTemplateColumns.trim().split(/\\s+/).length,
        crumbs,
      };
    `);
    assert.ok(Number(dockedAudit['drwZ']) < Number(dockedAudit['bbZ']), `docked drawer z-index ${dockedAudit['drwZ']} < bottombar ${dockedAudit['bbZ']}`);
    assert.equal(dockedAudit['hitInDrawer'], false, 'floating omnibox right edge is not buried by docked drawer');
    assert.notEqual(dockedAudit['activeShadow'], 'none');
    assert.equal(dockedAudit['gateVisible'], true);
    assert.equal(dockedAudit['primaryCount'], 1);
    assert.ok(Number(dockedAudit['tonalCount']) >= 1);
    assert.equal(dockedAudit['chartCols'], 1);
    assert.equal(dockedAudit['tableCols'], 1);
    assert.equal((dockedAudit['crumbs'] as string[]).length, 2);
    assert.doesNotMatch((dockedAudit['crumbs'] as string[])[1]!, /^suite:/);

    // Overlay drawer at 1024x768 keeps --imp-z-sheet (above floating omnibox).
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 768, deviceScaleFactor: 1, mobile: false });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open]:not([pin="docked"])'))`);
    const overlayZ = await evalJs<number>(cdp!, `return Number(getComputedStyle(document.querySelector('imp-flywheel-view imp-drawer[open]')).zIndex);`);
    assert.ok(overlayZ > Number(dockedAudit['bbZ']), `overlay drawer z-index ${overlayZ} stays above bottombar`);

    // Unknown focus=s1 (alone and with section=items) is never hijacked by breadcrumb override; clearSnapshot clears override.
    const clearedCrumb = await evalJs<number>(cdp!, `
      let lastLen = -1;
      const v = document.querySelector('imp-flywheel-view');
      v.addEventListener('imp-workbench-detail', (ev) => { lastLen = ev.detail?.segments?.length ?? -1; }, { once: true });
      v.clearSnapshot();
      return lastLen;
    `);
    assert.equal(clearedCrumb, 0);
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=s1&section=items` });
    await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view .fw-suite-row').length >= 1`);
    const s1Crumbs = await evalJs<string[]>(cdp!, `return [...document.querySelectorAll('.imp-wb-breadcrumb-item')].map((e) => e.textContent.trim());`);
    assert.ok(s1Crumbs.some((c) => c.startsWith('s1')), `unknown focus=s1 preserved: ${s1Crumbs.join(' ')}`);

    // Mobile 443/375/320: charts >= 150px, >= 44x44px buttons, 0px overflow, stable gutter, >= 16px search, 0.55 suite sheet & Window sheet.
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    try {
      for (const w of [443, 375, 320]) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: 862, deviceScaleFactor: 2, mobile: true });
        if (w === 443) {
          await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h&section=trends` });
          await waitFor(cdp!, `document.querySelectorAll('imp-flywheel-view imp-plot.fw-plot').length === 2`);
          await evalJs(cdp!, `
            const v = document.querySelector('imp-flywheel-view');
            const d = v._data;
            v.setState({
              data: {
                ...d,
                executors: [{ id: 'impromptu', label: 'Impromptu', active_count: 26, landed_count: 36, changes_per_hr: 6.17 }],
                sources: [{ id: 'h-eff', label: 'Health:runtime Efficiency', active_count: 0, landed_count: 1 }],
              },
            });
            v.querySelector('[data-action="toggle-items"]').click();
          `);
        }
        await evalJs(cdp!, `await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        const mAudit = await evalJs<Record<string, unknown>>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const stH = [...v.querySelectorAll('imp-plot.fw-plot > .st')].map((s) => Math.round(s.getBoundingClientRect().height));
          const smallBtns = [...v.querySelectorAll('imp-plot.fw-plot > header button')]
            .filter((b) => !b.hidden && b.getBoundingClientRect().width > 0)
            .map((b) => { const r = b.getBoundingClientRect(); return { t: b.textContent.trim(), w: r.width, h: r.height }; })
            .filter((x) => x.w < 43.5 || x.h < 43.5);
          const cardOv = [...v.querySelectorAll('.fw-chart-box, .fw-table-box, .fw-mini-row')]
            .filter((e) => e.scrollWidth > e.clientWidth + 1)
            .map((e) => ({ cls: e.className, sw: e.scrollWidth, cw: e.clientWidth, txt: e.textContent }));
          return {
            stH,
            smallBtns,
            cardOv,
            docOv: document.documentElement.scrollWidth - window.innerWidth,
            gutter: getComputedStyle(v.querySelector('.fw-scroll')).scrollbarGutter,
            searchFs: parseFloat(getComputedStyle(v.querySelector('.fw-items-search')).fontSize),
          };
        `);
        assert.deepEqual(mAudit['stH'], [160, 160], `mobile ${w} plot stage heights`);
        assert.deepEqual(mAudit['smallBtns'], [], `mobile ${w} plot header buttons >= 44x44`);
        assert.deepEqual(mAudit['cardOv'], [], `mobile ${w} zero chart/table overflow`);
        assert.ok(Number(mAudit['docOv']) <= 0, `mobile ${w} zero doc overflow`);
        assert.equal(mAudit['gutter'], 'stable', `mobile ${w} scrollbar-gutter stays stable`);
        assert.ok(Number(mAudit['searchFs']) >= 16, `mobile ${w} search input >= 16px`);
      }
    } finally {
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    }

    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view .fw-mobile-win-btn').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open] .fw-win-option[data-active="true"] imp-icon[name="check"]'))`);
    assert.match(
      await evalJs<string>(cdp!, `return document.querySelector('imp-flywheel-view imp-sheet[open] .fw-drawer-muted')?.textContent ?? '';`),
      /Scopes Landed, Cycle, Train, and Trends/,
    );
    await pressKey(cdp!, 'Escape');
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

  it('M3.1: drives mobile <imp-sheet> across all 5 focus= kinds + Controls/Window, swipe-right-to-snooze (24h) + Undo + reduced-motion, calm state, offline banner & bottom-bar clearance', async () => {
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-attention-row'))`);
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
      const sc = v.querySelector('.fw-scroll');
      sc.scrollTop = sc.scrollHeight;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const b0 = v.querySelector('.fw-band0');
      const b0r = b0.getBoundingClientRect();
      const trendsBtn = v.querySelector('[data-band="trends"] .fw-fold-toggle');
      const tr = trendsBtn.getBoundingClientRect();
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

    // 2. Swipe-right-to-snooze (24h): sub-threshold, vertical scroll, & non-triage (one-way/parked) rows fire 0 mutations;
    //    past-threshold swipe on a two-way triage row snoozes 24h, shows Undo toast, and reverts cleanly on Undo.
    const dispatchSwipe = async (
      rowSelector: string,
      dx: number,
      dy: number,
    ): Promise<{ swiping: boolean; armed: boolean; reduced: boolean; transform: string; revealText: string }> => {
      return await evalJs(cdp!, `
        const row = document.querySelector(${JSON.stringify(rowSelector)});
        const surf = row.querySelector('.fw-attention-surface');
        const rev = row.querySelector('.fw-swipe-reveal-label');
        const r = surf.getBoundingClientRect();
        const x0 = Math.round(r.left + 40);
        const y0 = Math.round(r.top + 22);
        const fire = (type, x, y, target = surf) => {
          target.dispatchEvent(new PointerEvent(type, {
            bubbles: true,
            cancelable: true,
            composed: true,
            pointerId: 7,
            pointerType: 'touch',
            isPrimary: true,
            button: 0,
            buttons: type === 'pointerup' ? 0 : 1,
            clientX: x,
            clientY: y,
          }));
        };
        fire('pointerdown', x0, y0);
        const steps = 6;
        for (let i = 1; i <= steps; i++) {
          fire('pointermove', x0 + (${dx} * i) / steps, y0 + (${dy} * i) / steps, window);
        }
        const mid = {
          swiping: row.dataset.swiping === 'true',
          armed: row.dataset.swipeArmed === 'true',
          reduced: row.dataset.swipeReduced === 'true',
          transform: surf.style.transform,
          revealText: rev?.textContent ?? '',
        };
        fire('pointerup', x0 + ${dx}, y0 + ${dy}, window);
        return mid;
      `);
    };

    const postsBeforeSwipe = sim.posts.length;
    // (a) Non-triage (parked) card never swipes or triggers a control action.
    const nonTriageMid = await dispatchSwipe('.fw-attention-row[data-kind="parked"]', 140, 0);
    assert.equal(nonTriageMid.swiping, false, 'non-triage attention card never arms swipe-to-snooze');
    assert.equal(sim.posts.length, postsBeforeSwipe);

    // (b) Vertical drag on triage card yields cleanly to vertical scroll without arming.
    const vertMid = await dispatchSwipe('.fw-attention-row[data-kind="triage"]', 12, 96);
    assert.equal(vertMid.swiping, false, 'vertical scroll gesture never arms horizontal swipe');
    assert.equal(sim.posts.length, postsBeforeSwipe);

    // (c) Sub-threshold horizontal swipe (+50px < 88px threshold) snaps back with 0 mutations & 0 accidental sheet opens.
    const shortMid = await dispatchSwipe('.fw-attention-row[data-kind="triage"]', 50, 2);
    assert.equal(shortMid.swiping, true, 'sub-threshold swipe reveals Snooze 24h lane');
    assert.equal(shortMid.armed, false, 'sub-threshold swipe does not arm commit');
    assert.equal(sim.posts.length, postsBeforeSwipe, 'sub-threshold swipe fires zero triage mutations');
    assert.equal(
      await evalJs<boolean>(cdp!, `return Boolean(document.querySelector('imp-flywheel-view imp-sheet[open]'));`),
      false,
      'sub-threshold swipe does not open detail sheet',
    );

    // (d) Past-threshold right-swipe (+132px >= 88px after 10px touch slop) commits 24h defer + Undo toast + clean Undo revert.
    const triageSelector = '.fw-attention-row[data-swipe-snooze="bind-g10"]';
    const commitMid = await dispatchSwipe(triageSelector, 132, 2);
    assert.equal(commitMid.armed, true, 'past-threshold swipe arms 24h snooze');
    assert.equal(commitMid.revealText, 'Release to snooze 24h');
    assert.ok(commitMid.transform.startsWith('translate3d('), 'standard motion translates foreground card smoothly');
    await waitFor(cdp!, `!document.querySelector('.fw-attention-row[data-subject="binding:bind-g10"]')`);
    for (let i = 0; i < 50 && sim.posts.length === postsBeforeSwipe; i += 1) {
      await new Promise((r) => setTimeout(r, 20));
    }
    const deferPost = sim.posts.at(-1)!;
    assert.equal(deferPost.url, '/api/flywheel/triage/bind-g10');
    assert.equal(deferPost.body['action'], 'defer');
    assert.equal(deferPost.body['until_ms'], 1_700_000_000_000 + 24 * 3_600_000, 'mobile swipe snoozes exact 24h');
    assert.equal(typeof deferPost.body['client_op_id'], 'string');

    // Immediate Undo toast is visible and clicking Undo reverts the snooze cleanly.
    await waitFor(cdp!, `Boolean(document.querySelector('imp-toast[undo]'))`);
    const toastInfo = await evalJs<{ text: string; undoClicked: boolean }>(cdp!, `
      const t = [...document.querySelectorAll('imp-toast[undo]')].at(-1);
      const txt = t?.textContent ?? '';
      const undoBtn = t ? [...t.querySelectorAll('button')].find((b) => !b.hidden && /undo/i.test(b.textContent ?? '')) : null;
      undoBtn?.click();
      return { text: txt, undoClicked: Boolean(undoBtn) };
    `);
    assert.equal(toastInfo.undoClicked, true, 'Undo toast action rendered after swipe-to-snooze');
    assert.match(toastInfo.text, /24 hours/i);
    await waitFor(cdp!, `Boolean(document.querySelector('${triageSelector}'))`);
    assert.equal(sim.posts.at(-1)?.body['action'], 'reopen', 'Undo cleanly reopens snoozed triage card');

    // (e) prefers-reduced-motion: reduce suppresses translate3d & transition while preserving past-threshold 24h snooze + Undo.
    await evalJs(cdp!, `for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
    await cdp!.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
    });
    const reducedMid = await dispatchSwipe(triageSelector, 132, 0);
    assert.equal(reducedMid.armed, true);
    assert.equal(reducedMid.reduced, true, 'reduced-motion flag applied during swipe');
    assert.equal(reducedMid.transform, '', 'zero sliding translate3d under prefers-reduced-motion: reduce');
    await waitFor(cdp!, `!document.querySelector('.fw-attention-row[data-subject="binding:bind-g10"]')`);
    // Revert again via Undo so all 3 Needs You items are back for sheet walkthrough.
    await waitFor(cdp!, `Boolean(document.querySelector('imp-toast[undo]'))`);
    await evalJs(cdp!, `
      const t = [...document.querySelectorAll('imp-toast[undo]')].at(-1);
      [...t.querySelectorAll('button')].find((b) => !b.hidden && /undo/i.test(b.textContent ?? '')).click();
    `);
    await waitFor(cdp!, `Boolean(document.querySelector('${triageSelector}'))`);
    await evalJs(cdp!, `for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });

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
    // Trailing synthetic click right after swipe is suppressed once; a fresh tap opens the sheet.
    await evalJs(cdp!, `
      const r = document.querySelector('${triageSelector}');
      r.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 9, pointerType: 'touch', isPrimary: true }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 9, pointerType: 'touch', isPrimary: true }));
      r.click();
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

    // (3c) kpi:<id> sheet via direct tap on the single-row (1x5) pipeline stage tile
    await evalJs(cdp!, `document.querySelector('.fw-stage-btn[data-stage-select="queued"]').click()`);
    await assertMobileSheet('kpi:queued', 'kpi');

    // (3d) lane:<id> sheet
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open] .imp-sheet-close').click()`);
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);
    await evalJs(cdp!, `document.querySelector('.fw-lane-pill[data-lane="submit"]').click()`);
    await assertMobileSheet('lane:submit', 'lane');

    // (3e) task:<task_id> sheet via cold URL deep-link at 375×812 + live responsive resize -> 1440×900 docked drawer -> 375×812 sheet
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&focus=task:task-6714` });
    await assertMobileSheet('task:task-6714', 'task');

    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(cdp!, `window.dispatchEvent(new Event('resize'));`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-drawer[open][pin="docked"]')) && !document.querySelector('imp-flywheel-view imp-sheet[open]')`);
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    await evalJs(cdp!, `window.dispatchEvent(new Event('resize'));`);
    await assertMobileSheet('task:task-6714', 'task');
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);

    // 4. Mobile Window pill & Controls sheet (with <imp-confirm-gate> safety preserved for breaker reset).
    await evalJs(cdp!, `document.querySelector('button[data-action="mobile-window"]').click()`);
    await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open]')?.dataset.sheetAux === 'window'`);
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open] button[data-window="7d"]').click()`);
    await waitFor(
      cdp!,
      `!document.querySelector('imp-flywheel-view imp-sheet[open]') && new URL(location.href).searchParams.get('window') === '7d' && document.querySelector('button[data-action="mobile-window"]')?.textContent?.trim() === '7d'`,
    );

    sim.breakerOpen = true;
    await evalJs(cdp!, `document.querySelector('button[data-action="controls"]').click()`);
    await waitFor(
      cdp!,
      `document.querySelector('imp-flywheel-view imp-sheet[open]')?.dataset.sheetAux === 'controls' && document.querySelector('imp-flywheel-view imp-sheet[open] button[data-control-cmd="refresh"]')?.disabled === false`,
    );
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open] button[data-control-cmd="refresh"]').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-attention-row[data-kind="breaker"]'))`);
    await evalJs(cdp!, `document.querySelector('button[data-action="controls"]').click()`);
    await waitFor(
      cdp!,
      `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open][data-state="open"] button[data-control-cmd="reset_breaker"]'))`,
    );
    await trustedClick(cdp!, `return document.querySelector('imp-flywheel-view imp-sheet[open] button[data-control-cmd="reset_breaker"]');`);
    await acceptConfirmGate(cdp!);
    await waitFor(cdp!, `!document.querySelector('.fw-attention-row[data-kind="breaker"]')`);
    assert.equal(sim.posts.at(-1)?.body['action'], 'reset_breaker');

    // 5. Offline status strip on mobile preserves cached snapshot, disables write CTAs & provides >=44px Retry.
    await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(false);`);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-status-strip:not([hidden])'))`);
    const offlineAudit = await evalJs<{ text: string; retryOk: boolean; acceptDisabled: boolean }>(cdp!, `
      const strip = document.querySelector('.fw-status-strip');
      const retry = strip.querySelector('button[data-action="status-retry"]');
      const rr = retry.getBoundingClientRect();
      const acc = document.querySelector('.fw-attention-row button[data-attention-action="accept"]');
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
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-calm-card:not([hidden])'))`);
    const calmAudit = await evalJs<{ band1Hidden: boolean; verdict: string; calm: string; overflow: number }>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      return {
        band1Hidden: Boolean(v.querySelector('[data-band="needs-you"]')?.hidden),
        verdict: v.querySelector('.fw-verdict-headline')?.textContent?.trim() ?? '',
        calm: v.querySelector('.fw-calm-text')?.textContent?.trim() ?? '',
        overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
      };
    `);
    assert.equal(calmAudit.band1Hidden, true);
    assert.equal(calmAudit.verdict, 'Healthy');
    assert.match(calmAudit.calm, /^Nothing needs you · /);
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
    await waitFor(cdp!, `Boolean(window.__fwOff?.ready && document.querySelector('imp-flywheel-view .fw-attention-row[data-kind="triage"]'))`);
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
    await cdp!.send('Page.navigate', { url: `${baseUrl}/offline-harness?mode=offline&inst=cdp-m32&view=flywheel` });
    await waitFor(cdp!, `window.__fwOff?.ready && window.__fwOff.hydrateMs !== null`);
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
      const snooze = v.querySelector('.fw-attention-row[data-kind="triage"] button[data-attention-action="defer"]');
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
          accept: probe('.fw-attention-row[data-kind="triage"] button[data-attention-action="accept"]'),
          unpark: probe('.fw-attention-row[data-kind="parked"] button[data-attention-action="unpark_task"]'),
          resetBreaker: probe('.fw-attention-row[data-kind="breaker"] button[data-attention-action="reset_breaker"]'),
          runHealth: probe('button[data-health-action="run-due"], button[data-health-action="run-all"]'),
        },
        snoozeDisabled: Boolean(snooze?.disabled),
        rowCount: v.querySelectorAll('.fw-attention-row').length,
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
      const inBtn = v.querySelector('.fw-attention-row[data-kind="triage"] button[data-attention-action="reject"]');
      const drBtn = v.querySelector('button[data-triage-action="reject"]');
      const cfBtn = v.querySelector('button[data-attention-action="confirm-conflict"]');
      const hasUnknownCard = Boolean(v.querySelector('[data-outbox-status="unknown"] button[data-outbox-action="dismiss"]'));
      const hasFailedCard = Boolean(v.querySelector('[data-outbox-status="failed"] button[data-outbox-action="dismiss"]'));
      const snap = {
        inlineExtDisabled: Boolean(inBtn?.disabled),
        inlineExtReason: inBtn?.dataset.offlineReason ?? '',
        drawerExtDisabled: Boolean(drBtn?.disabled),
        drawerExtReason: drBtn?.dataset.offlineReason ?? '',
        directAcceptDisabled: Boolean(cfBtn?.disabled),
        hasUnknownCard,
        hasFailedCard,
      };
      v.setState({ triageDetail: null, triageConflict: null, queuedTriage: [] });
      v.closeDrawer();
      const inLocal = v.querySelector('.fw-attention-row[data-kind="triage"] button[data-attention-action="reject"]');
      return { ...snap, inlineLocalDisabled: Boolean(inLocal?.disabled) };
    `);
    assert.equal(extUi.inlineExtDisabled, true, 'external inline Dismiss disabled offline');
    assert.equal(extUi.inlineExtReason, 'Needs connection');
    assert.equal(extUi.drawerExtDisabled, true, 'external drawer Dismiss disabled offline');
    assert.equal(extUi.drawerExtReason, 'Needs connection');
    assert.equal(extUi.directAcceptDisabled, true, 'direct accept conflict Confirm latest disabled offline');
    assert.equal(extUi.inlineLocalDisabled, false, 'local inline Dismiss stays enabled offline');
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
    await evalJs(cdp!, `document.querySelector('.fw-attention-row[data-kind="triage"] button[data-attention-action="defer"]').click();`);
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
      `Boolean(document.querySelector('button[data-attention-action="confirm-conflict"]')) && Boolean(document.querySelector('button[data-attention-action="dismiss-conflict"]')) && window.__fwOff.state.outbox.peek().every((e) => e.action?.payload?.binding_id !== 'bind-snoozed' || e.status === 'acked')`,
    );
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-snoozed')!.status, 'pending');
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-g10')!.status, 'pending', '409 must not overwrite server state');
    // Click the inline row Confirm latest (not the banner button) and confirm the outbox conflict is resolved, not orphaned.
    await evalJs(cdp!, `document.querySelector('button[data-attention-action="confirm-conflict"]').click();`);
    await waitFor(cdp!, `!document.querySelector('[data-outbox-conflict], button[data-conflict-action="apply-latest"], button[data-attention-action="confirm-conflict"]') && window.__fwOff.state.outbox.peek().every((e) => e.status === 'acked') && window.__fwOff.state.sync.peek().conflictCount === 0`);
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-g10')!.status, 'deferred');

    // 8. > 5m stale snapshot banner when live.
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
    assert.equal(glanceAudit.clickedUrl, '/?view=flywheel&focus=task%3Atask-secret-42');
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
      await waitFor(cdp!, `Boolean(window.__fwCdp?.mounted?.params?.peek?.().view === 'tasks' && window.__fwCdp?.mounted?.offlineCache && !customElements.get('imp-flywheel-view') && !document.querySelector('imp-flywheel-view') && document.querySelector('[data-chrome-id="flywheel"], [aria-label^="Flywheel"]'))`);
      // Hovering the Flywheel rail item warms its route-owned entry module on intent without mounting or fetching.
      await evalJs(cdp!, `document.querySelector('[data-chrome-id="flywheel"], [aria-label^="Flywheel"]').dispatchEvent(new PointerEvent('pointerover', { pointerType: 'mouse', bubbles: true }))`);
      await waitFor(cdp!, `Boolean(customElements.get('imp-flywheel-view') && !document.querySelector('imp-flywheel-view'))`);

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
        await new Promise((r) => requestAnimationFrame(r));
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
        // Rapid tab toggle while revalidation is in flight must not emit duplicate GETs or flash.
        await window.__fwCdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'tasks' });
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
      assert.equal(warmOpen.frame0Attention, 3, `frame-0 attention rows at ${w}x${h}`);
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
      // Items: unfiltered empty tab (Needs Action has 0 items in clear scenario).
      v.querySelector('[data-action="toggle-items"]').click();
      v.querySelector('[data-items-tab="action"]').click();
      const itemsUnfiltered = inspect('[data-band="items"]');
      // Items: filtered empty (stageFilter = approved has 0 items).
      v.querySelector('[data-stage-select="approved"]').click();
      const itemsFiltered = inspect('[data-band="items"]');
      v.querySelector('[data-band="items"] [data-action="clear-filter"]').click();
      const itemsAfterClear = v.querySelectorAll('[data-band="items"] .fw-item-row').length;

      // Health: filtered empty (Needs Triage has 0 suites in clear scenario).
      v.querySelector('[data-health-filter="needs_triage"]').click();
      const healthFiltered = inspect('[data-band="health"]');
      v.querySelector('[data-health-action="clear-filter"]').click();
      const healthAfterClear = v.querySelectorAll('.fw-suite-row').length;
      // Health: unfiltered empty (enabled: true, 0 suites).
      v.setState({ health: { enabled: true, now_ms: Date.now(), ratchet_warn_pct: 80, open_triage_count: 0, suites: [] } });
      const healthUnfiltered = inspect('[data-band="health"]');

      // Root: unfiltered empty vs filtered empty, plus stale DOM rows purged.
      v.setState({ data: null, loading: false, loadingVisible: false, error: null, executor: 'all', source: 'all', stageFilter: null });
      const rootUnfiltered = inspect('.fw-state-wrap');
      const staleRowsAfterNull = v.querySelectorAll('.fw-item-row, .fw-suite-row, .fw-attention-row').length;
      v.setState({ executor: 'swarm' });
      const rootFiltered = inspect('.fw-state-wrap');

      // Sign-out wipes offlineCache L1 snapshot.
      const oc = window.__fwCdp.mounted.offlineCache;
      await window.__fwCdp.mounted.signOut({ navigate: false });
      const peekAfterSignOut = oc.peekPage('snap:flywheel_dashboard');

      return {
        itemsUnfiltered,
        itemsFiltered,
        itemsAfterClear,
        healthFiltered,
        healthAfterClear,
        healthUnfiltered,
        rootUnfiltered,
        staleRowsAfterNull,
        rootFiltered,
        peekAfterSignOut,
      };
    `);
    assert.deepEqual(emptyAudit['itemsUnfiltered'], { kind: 'empty', filtered: 'false', clearBtn: false });
    assert.deepEqual(emptyAudit['itemsFiltered'], { kind: 'empty', filtered: 'true', clearBtn: true });
    assert.equal(emptyAudit['itemsAfterClear'], 1);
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

  it('groups Operator Controls with live status, descriptions, focus stability, a11y & 0px overflow on mobile sheet and desktop popover', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;

    // 1. Mobile 443x862 (dark): open Controls sheet, verify grouping,
    //    0.92 detent, sheet mounted outside .fw-scroll, initial focus, touch targets, >=8px gaps & contrast.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
    await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-attention-row'))`);
    await evalJs(cdp!, `
      window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
      const sc = document.querySelector('imp-flywheel-view .fw-scroll');
      if (sc) sc.scrollTop = 60;
      document.querySelector('button[data-action="controls"]').click();
    `);
    await waitFor(
      cdp!,
      `(() => { const s = document.querySelector('imp-flywheel-view imp-sheet[open][data-sheet-aux="controls"]'); return s?.dataset.state === 'open'; })()`,
    );
    await new Promise((r) => setTimeout(r, 260));
    await saveShot(cdp!, 'flywheel_controls_443x862_dark');

    const auditControls = async (rootSel: string, mobile: boolean) =>
      evalJs<{
        groups: string[];
        stages: string[];
        flatMenuCount: number;
        detent: string;
        sheetDirectChild: boolean;
        triggerExpanded: string;
        activeCmd: string;
        overflow: number;
        bodyOverflow: number;
        undersized: string[];
        tightGaps: string[];
        minContrast: number;
        lowContrast: string[];
        clippedBtns: string[];
        hasKickText: boolean;
        popInViewport: boolean;
        popVerticalOverflow: number;
      }>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        const root = document.querySelector(${JSON.stringify(rootSel)});
        const body = root.querySelector('.fw-drawer-body, .fw-popover-body') ?? root;
        const sh = v.querySelector('imp-sheet');
        const trig = v.querySelector('button[data-action="controls"]');
        const undersized = [];
        const clippedBtns = [];
        for (const b of root.querySelectorAll('button, a[href], input, select')) {
          const r = b.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          if (${mobile} && (r.width < 43.5 || r.height < 43.5)) {
            undersized.push((b.dataset.controlCmd || b.textContent?.trim() || b.className) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
          if (b.scrollWidth > b.clientWidth + 1) {
            clippedBtns.push((b.dataset.controlCmd || b.textContent?.trim() || b.className) + ':' + b.scrollWidth + '>' + b.clientWidth);
          }
        }
        const tightGaps = [];
        if (${mobile}) {
          for (const row of body.querySelectorAll('.fw-ctrl-actions, .fw-facet-chips')) {
            const btns = [...row.querySelectorAll('button')].filter((b) => b.getBoundingClientRect().width > 0);
            for (let i = 0; i < btns.length; i++) {
              for (let j = i + 1; j < btns.length; j++) {
                const a = btns[i].getBoundingClientRect();
                const c = btns[j].getBoundingClientRect();
                const dx = Math.max(0, c.left - a.right, a.left - c.right);
                const dy = Math.max(0, c.top - a.bottom, a.top - c.bottom);
                const gap = Math.max(dx, dy);
                if (gap < 7.5) tightGaps.push((btns[i].textContent?.trim() ?? '') + '/' + (btns[j].textContent?.trim() ?? '') + ':' + gap.toFixed(1));
              }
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
          let cur = el;
          while (cur) {
            const c = parseRgb(getComputedStyle(cur).backgroundColor);
            if (c && c.a >= 0.95) return c;
            cur = cur.parentElement;
          }
          return { r: 255, g: 255, b: 255, a: 1 };
        };
        let minContrast = 21;
        const lowContrast = [];
        for (const el of body.querySelectorAll('.fw-ctrl-heading, .fw-ctrl-title, .fw-ctrl-desc, .fw-ctrl-note, .fw-chip, .fw-ctrl-notice, .fw-btn:not(:disabled)')) {
          const fg = parseRgb(getComputedStyle(el).color);
          if (!fg) continue;
          const bg = effBg(el);
          const [l1, l2] = [lum(fg), lum(bg)].sort((a, b) => b - a);
          const cr = (l1 + 0.05) / (l2 + 0.05);
          if (cr < minContrast) minContrast = cr;
          if (cr < 4.5) lowContrast.push((el.textContent?.trim().slice(0, 24) ?? '') + ':' + cr.toFixed(2));
        }
        const rr = root.getBoundingClientRect();
        return {
          groups: [...body.querySelectorAll('[data-control-group]')].map((g) => g.dataset.controlGroup),
          stages: [...body.querySelectorAll('[data-control-stage]')].map((s) => s.dataset.controlStage),
          flatMenuCount: body.querySelectorAll('.fw-menu-list').length,
          detent: sh?.querySelector('.imp-sheet-handle')?.getAttribute('aria-valuenow') ?? '',
          sheetDirectChild: sh?.parentElement === v && !sh?.closest('.fw-scroll'),
          triggerExpanded: trig?.getAttribute('aria-expanded') ?? '',
          activeCmd: document.activeElement?.dataset?.controlCmd ?? '',
          overflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          bodyOverflow: Math.max(0, body.scrollWidth - body.clientWidth),
          undersized,
          tightGaps,
          minContrast: Number(minContrast.toFixed(2)),
          lowContrast,
          clippedBtns,
          hasKickText: /\\bkick\\b/i.test(body.textContent ?? ''),
          popInViewport: rr.left >= -1 && rr.right <= window.innerWidth + 1 && rr.top >= -1 && rr.bottom <= window.innerHeight + 1,
          popVerticalOverflow: Math.max(0, root.scrollHeight - root.clientHeight),
        };
      `);

    const m443 = await auditControls('imp-flywheel-view imp-sheet[open]', true);
    assert.deepEqual(m443.groups, ['pipeline', 'checks', 'view']);
    assert.deepEqual(m443.stages, ['dispatch', 'submit', 'promote']);
    assert.equal(m443.flatMenuCount, 0, 'replaces flat .fw-menu-list with grouped sections');
    assert.equal(m443.detent, '92', 'mobile Controls sheet opens at full 0.92 detent');
    assert.equal(m443.sheetDirectChild, true, 'imp-sheet mounts outside .fw-scroll so scrolled feedback capture never clips it');
    assert.equal(m443.triggerExpanded, 'true');
    assert.equal(m443.activeCmd, 'pause_dispatch', 'initial focus lands on first enabled control, not buried All filter chip');
    assert.equal(m443.overflow, 0);
    assert.equal(m443.bodyOverflow, 0);
    assert.deepEqual(m443.undersized, []);
    assert.deepEqual(m443.tightGaps, []);
    assert.deepEqual(m443.clippedBtns, []);
    assert.deepEqual(m443.lowContrast, [], `443x862 dark minContrast=${m443.minContrast}`);
    assert.equal(m443.hasKickText, false);

    // Scroll to inspect View & Filters section capture at 443x862.
    await evalJs(cdp!, `
      const b = document.querySelector('imp-flywheel-view imp-sheet[open] .fw-drawer-body');
      b.scrollTop = b.scrollHeight;
    `);
    await new Promise((r) => setTimeout(r, 80));
    await saveShot(cdp!, 'flywheel_controls_443x862_dark_bottom');
    await evalJs(cdp!, `
      const b = document.querySelector('imp-flywheel-view imp-sheet[open] .fw-drawer-body');
      b.scrollTop = 0;
    `);

    // Also verify the monospace terminal-one-dark theme at 443x862 (0px overflow, no clipping, WCAG AA).
    await evalJs(cdp!, `
      const lk = document.createElement('link');
      lk.id = 'fw-test-one-dark';
      lk.rel = 'stylesheet';
      lk.href = '/theme/themes/terminal-one-dark.css';
      await new Promise((ok, fail) => { lk.onload = ok; lk.onerror = fail; document.head.append(lk); });
      window.__fwCdp.themeMod.setTheme({ theme: 'terminal-one-dark' }, { persist: false });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    const m443Mono = await auditControls('imp-flywheel-view imp-sheet[open]', true);
    assert.equal(m443Mono.overflow, 0, 'terminal-one-dark 443x862 overflow');
    assert.equal(m443Mono.bodyOverflow, 0, 'terminal-one-dark 443x862 sheet overflow');
    assert.deepEqual(m443Mono.undersized, [], 'terminal-one-dark 443x862 touch targets');
    assert.deepEqual(m443Mono.tightGaps, [], 'terminal-one-dark 443x862 >=8px gaps');
    assert.deepEqual(m443Mono.clippedBtns, [], 'terminal-one-dark 443x862 clipped buttons');
    assert.deepEqual(m443Mono.lowContrast, [], `terminal-one-dark 443x862 minContrast=${m443Mono.minContrast}`);
    await saveShot(cdp!, 'flywheel_controls_443x862_one_dark');
    await evalJs(cdp!, `document.getElementById('fw-test-one-dark')?.remove();`);

    // 2. Unchanged re-render preserves DOM node identity & focus; Pause -> Resume disables Run now
    //    with visible copy and restores focus to the same data-control-slot.
    const sameNode = await evalJs<boolean>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      const btn = v.querySelector('imp-sheet[open] button[data-control-cmd="pause_submit"]');
      btn.focus();
      v.setState({ healthDetailLoading: true });
      v.setState({ healthDetailLoading: false });
      return v.querySelector('imp-sheet[open] button[data-control-cmd="pause_submit"]') === btn && document.activeElement === btn;
    `);
    assert.equal(sameNode, true, 'unrelated state updates keep Controls DOM & focus intact');

    await evalJs(cdp!, `document.querySelector('imp-sheet[open] button[data-control-cmd="pause_submit"]').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-sheet[open] button[data-control-cmd="resume_submit"]:not(:disabled)'))`);
    const pausedAudit = await evalJs<{ kickDisabled: boolean; desc: string; focusedCmd: string }>(cdp!, `
      const row = document.querySelector('imp-sheet[open] [data-control-stage="submit"]');
      return {
        kickDisabled: Boolean(row.querySelector('button[data-control-cmd="kick_submit"]')?.disabled),
        desc: row.querySelector('.fw-ctrl-desc')?.textContent ?? '',
        focusedCmd: document.activeElement?.dataset?.controlCmd ?? '',
      };
    `);
    assert.equal(pausedAudit.kickDisabled, true);
    assert.match(pausedAudit.desc, /Resume to enable Run now/);
    assert.equal(pausedAudit.focusedCmd, 'resume_submit', 'focus stays on submit toggle across Pause -> Resume');

    // Run due health + resume submit + kick submit all dispatch canonical payloads.
    const waitUntil = async (pred: () => boolean, label: string) => {
      const deadline = Date.now() + 4_000;
      while (!pred()) {
        if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
        await new Promise((r) => setTimeout(r, 20));
      }
    };
    const dashGetCount = () => fwGets.filter((g) => g.url.startsWith('/api/flywheel/dashboard')).length;
    await evalJs(cdp!, `document.querySelector('imp-sheet[open] button[data-control-cmd="resume_submit"]').click()`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-sheet[open] button[data-control-cmd="kick_submit"]:not(:disabled)'))`);
    const beforeKickGets = dashGetCount();
    await evalJs(cdp!, `document.querySelector('imp-sheet[open] button[data-control-cmd="kick_submit"]').click()`);
    await waitUntil(
      () => sim.posts.some((p) => p.body['action'] === 'kick_train' && p.body['lane'] === 'submit') && dashGetCount() > beforeKickGets,
      'kick_train:submit + reload',
    );
    await waitFor(
      cdp!,
      `Boolean(document.querySelector('imp-sheet[open] button[data-control-cmd="kick_submit"]:not(:disabled)')) && document.querySelector('imp-sheet[open] button[data-control-cmd="refresh"]')?.disabled === false`,
    );
    const beforeHealthGets = dashGetCount();
    await evalJs(cdp!, `document.querySelector('imp-sheet[open] button[data-control-cmd="run_due_health"]').click()`);
    await waitUntil(
      () => sim.posts.some((p) => p.url === '/api/flywheel/health/run' && p.body['only_due'] === true) && dashGetCount() > beforeHealthGets,
      'health/run:only_due + reload',
    );
    await evalJs(cdp!, `await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await waitFor(
      cdp!,
      `document.querySelector('imp-sheet[open] button[data-control-cmd="run_due_health"]')?.disabled === false && document.querySelector('imp-sheet[open] button[data-control-cmd="refresh"]')?.disabled === false`,
    );

    // 3. Offline notice disables mutations while keeping Refresh & View (N) usable.
    await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(false);`);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-sheet[open] [data-control-notice="offline"]'))`);
    const offSheet = await evalJs<{
      pauseDis: boolean;
      pauseReason: string | null;
      healthReason: string | null;
      refreshDis: boolean;
      refreshReason: string | null;
      resolvedDis: boolean;
      resolvedReason: string | null;
    }>(cdp!, `
      const sh = document.querySelector('imp-sheet[open]');
      const pause = sh.querySelector('[data-control-cmd="pause_dispatch"]');
      const health = sh.querySelector('[data-control-cmd="run_due_health"]');
      const refresh = sh.querySelector('[data-control-cmd="refresh"]');
      const resolved = sh.querySelector('[data-control-cmd="open_resolved"]');
      return {
        pauseDis: Boolean(pause?.disabled),
        pauseReason: pause?.dataset.offlineReason ?? null,
        healthReason: health?.dataset.offlineReason ?? null,
        refreshDis: Boolean(refresh?.disabled),
        refreshReason: refresh?.dataset.offlineReason ?? null,
        resolvedDis: Boolean(resolved?.disabled),
        resolvedReason: resolved?.dataset.offlineReason ?? null,
      };
    `);
    assert.deepEqual(offSheet, {
      pauseDis: true,
      pauseReason: 'Needs connection',
      healthReason: 'Needs connection',
      refreshDis: false,
      refreshReason: null,
      resolvedDis: false,
      resolvedReason: null,
    });
    await evalJs(cdp!, `window.__fwCdp.mounted.setOnline(true);`);
    await waitFor(cdp!, `!document.querySelector('imp-sheet[open] [data-control-notice="offline"]')`);

    // 4. Narrow mobile viewports (375x812 light & 320x568 dark) with tripped breaker callout.
    sim.breakerOpen = true;
    await waitFor(cdp!, `document.querySelector('imp-sheet[open] button[data-control-cmd="refresh"]')?.disabled === false`);
    await evalJs(cdp!, `
      for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();
      document.querySelector('imp-sheet[open] button[data-control-cmd="refresh"]').click();
    `);
    await waitFor(cdp!, `Boolean(document.querySelector('.fw-attention-row[data-kind="breaker"]'))`);
    for (const [w, h, scheme, shot] of [
      [375, 812, 'light', 'flywheel_controls_375x812_light_breaker'],
      [320, 568, 'dark', 'flywheel_controls_320x568_dark_breaker'],
    ] as const) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 2, mobile: true });
      await evalJs(cdp!, `
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: '${scheme}' });
        window.dispatchEvent(new Event('resize'));
        if (!document.querySelector('imp-flywheel-view imp-sheet[open][data-sheet-aux="controls"]')) {
          document.querySelector('button[data-action="controls"]').click();
        }
      `);
      await waitFor(
        cdp!,
        `Boolean(document.querySelector('imp-flywheel-view imp-sheet[open][data-state="open"] [data-control-group="breaker"]'))`,
      );
      await new Promise((r) => setTimeout(r, 220));
      const res = await auditControls('imp-flywheel-view imp-sheet[open]', true);
      assert.deepEqual(res.groups, ['breaker', 'pipeline', 'checks', 'view'], `${w}x${h} group order`);
      assert.equal(res.overflow, 0, `${w}x${h} overflow`);
      assert.equal(res.bodyOverflow, 0, `${w}x${h} sheet body overflow`);
      assert.deepEqual(res.undersized, [], `${w}x${h} touch targets`);
      assert.deepEqual(res.tightGaps, [], `${w}x${h} >=8px gaps`);
      assert.deepEqual(res.clippedBtns, [], `${w}x${h} clipped buttons`);
      assert.deepEqual(res.lowContrast, [], `${w}x${h} ${scheme} minContrast=${res.minContrast}`);
      await saveShot(cdp!, shot);
    }

    // 5. Uncached open_resolved never flashes "Unable to load resolved triage." before loading finishes.
    const resolvedFirstFrame = await evalJs<string>(cdp!, `
      const v = document.querySelector('imp-flywheel-view');
      v.setState({ resolvedTriage: null, resolvedTriageLoading: false });
      v.querySelector('imp-sheet[open] button[data-control-cmd="open_resolved"]').click();
      return v.querySelector('imp-sheet[open] .fw-drawer-body')?.textContent ?? '';
    `);
    assert.doesNotMatch(resolvedFirstFrame, /Unable to load resolved triage/);
    await waitFor(cdp!, `Boolean(document.querySelector('imp-sheet[open][data-sheet-aux="resolved"] button[data-triage-action="reopen"]'))`);
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-sheet[open]')`);

    // 6. Desktop 1440x900 popover (dark & light) after mobile->desktop resize:
    //    omits View & Filters, syncs aria-expanded, fits unclipped without scrolling.
    sim.breakerOpen = false;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(cdp!, `
      const sc = document.querySelector('imp-flywheel-view .fw-scroll');
      if (sc) sc.scrollTop = 0;
      window.dispatchEvent(new Event('resize'));
    `);
    await waitFor(
      cdp!,
      `Boolean(document.querySelector('imp-flywheel-view:not([data-mobile]) button[data-action="refresh"]:not(:disabled)'))`,
    );
    await evalJs(cdp!, `document.querySelector('imp-flywheel-view button[data-action="refresh"]').click();`);
    await waitFor(
      cdp!,
      `Boolean(document.querySelector('imp-flywheel-view:not([data-mobile]) .fw-attention-row')) && !document.querySelector('.fw-attention-row[data-kind="breaker"]')`,
    );
    for (const scheme of ['dark', 'light'] as const) {
      await evalJs(cdp!, `
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: '${scheme}' });
        if (!document.querySelector('imp-flywheel-view imp-popover[open]')) {
          document.querySelector('button[data-action="controls"]').click();
        }
      `);
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view imp-popover[open][data-pop-kind="controls"]'))`);
      await new Promise((r) => setTimeout(r, 180));
      const d1440 = await auditControls('imp-flywheel-view imp-popover[open]', false);
      assert.deepEqual(d1440.groups, ['pipeline', 'checks']);
      assert.equal(d1440.triggerExpanded, 'true');
      assert.equal(d1440.overflow, 0);
      assert.equal(d1440.bodyOverflow, 0);
      assert.equal(d1440.popInViewport, true);
      assert.equal(d1440.popVerticalOverflow, 0, `1440x900 ${scheme} popover fits without scrolling`);
      assert.deepEqual(d1440.clippedBtns, []);
      assert.deepEqual(d1440.lowContrast, [], `1440x900 ${scheme} minContrast=${d1440.minContrast}`);
      await saveShot(cdp!, `flywheel_controls_1440x900_${scheme}`);
    }
    await pressKey(cdp!, 'Escape');
    await waitFor(cdp!, `!document.querySelector('imp-flywheel-view imp-popover[open]')`);
    assert.equal(
      await evalJs<string>(cdp!, `return document.querySelector('button[data-action="controls"]')?.getAttribute('aria-expanded') ?? '';`),
      'false',
      'closing desktop Controls popover resets aria-expanded',
    );

    assert.deepEqual(cdp!.consoleErrors, []);
    resetNet();
  });

  it('keeps 0px layout shift (CLS === 0) and suppresses brief Syncing flashes across Operator Controls, Band 0, glance & queued chip', async () => {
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
      // 1. Mobile Operator Controls sheet `Dashboard data` row (320/375/443, terminal-one-dark & default, LTR/RTL, scaled).
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-attention-row'))`);
      await evalJs(cdp!, `
        const lk = document.createElement('link');
        lk.rel = 'stylesheet';
        lk.href = '/theme/themes/terminal-one-dark.css';
        await new Promise((ok, fail) => { lk.onload = ok; lk.onerror = fail; document.head.append(lk); });
        document.querySelector('button[data-action="controls"]').click();
      `);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open][data-sheet-aux="controls"]')?.dataset.state === 'open'`);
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
          syncDesc: string;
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
            const row = body.querySelector('[data-control-group="view"] .fw-ctrl-row');
            const title = row.querySelector('.fw-ctrl-title');
            const desc = row.querySelector('.fw-ctrl-desc');
            const btn = row.querySelector('button[data-control-cmd="refresh"]');
            const icon = btn.querySelector('imp-icon');
            const filters = body.querySelector('.fw-ctrl-filters');
            const chip = filters.querySelector('button');
            return {
              nodes: [row, desc, btn, filters, chip],
              rects: { row: rect(row), title: rect(title), desc: rect(desc), btn: rect(btn), icon: rect(icon), filters: rect(filters), chip: rect(chip) },
              st: body.scrollTop,
              sh: body.scrollHeight,
              descText: desc.textContent ?? '',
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
          return { diffs, sameNodes, cls, ov, syncDesc: b.descText, syncBusy: b.busy, syncDisabled: b.disabled, clippedBtn: b.clipped };
        `);
        const tag = `sheet@${w}x${h}/${theme}/${dir}/s${scale}`;
        if (res.diffs.length) failures.push(`${tag} diffs=${res.diffs.join(';')}`);
        if (!res.sameNodes) failures.push(`${tag} replaced DOM nodes on refresh toggle`);
        if (res.cls !== 0) failures.push(`${tag} cls=${res.cls}`);
        if (res.ov !== 0) failures.push(`${tag} ov=${res.ov}`);
        if (res.syncDesc !== 'Syncing…') failures.push(`${tag} syncDesc=${res.syncDesc}`);
        if (res.syncBusy !== 'true' || !res.syncDisabled) failures.push(`${tag} busy=${res.syncBusy} disabled=${res.syncDisabled}`);
        if (res.clippedBtn) failures.push(`${tag} clipped refresh btn`);
        if (w === 443 && theme === 'terminal-one-dark' && dir === 'ltr') {
          await saveShot(cdp!, 'flywheel_sync_sheet_443x862_idle');
          await evalJs(cdp!, `document.querySelector('imp-flywheel-view').setState({ revalidating: true }); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
          await saveShot(cdp!, 'flywheel_sync_sheet_443x862_syncing');
          await evalJs(cdp!, `document.querySelector('imp-flywheel-view').setState({ revalidating: false });`);
        }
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
              v.openDrawer({ kind: 'lane', id: 'submit' }, null, { emit: false, focusDrawer: false });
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
              '.fw-band0-end [data-window="6h"]', '.fw-band0-end [data-window="24h"]',
              '.fw-band0-end .fw-mobile-win-btn', '.fw-band0-end [data-action="filters"]',
              '.fw-band0-end [data-action="controls"]', '.fw-band0-end [data-action="refresh"]',
              '.fw-main', '[data-band="needs-you"]', '[data-band="pipeline"]',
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
            const qH = qChip?.closest('.fw-attention-row')?.getBoundingClientRect().height ?? 0;
            const qW = qChip?.getBoundingClientRect().width ?? 0;
            v.setState({ queuedTriage: [{ clientOpId: 'op-q', bindingId: 'bind-g10', action: 'defer', status: 'inflight' }] });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const iChip = v.querySelector('.fw-queued-chip');
            const iH = iChip?.closest('.fw-attention-row')?.getBoundingClientRect().height ?? 0;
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

      // Window switch 6h -> 24h -> 6h via real button clicks with 0px shift.
      dashDelayMs = 0;
      const winGets0 = fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length;
      await evalJs(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        window.__winBase = ['.fw-band0', '.fw-band0-start', '.fw-band0-meta', '.fw-rev-pill', '.fw-band0-end', '.fw-main'].map((s) => {
          const b = v.querySelector(s).getBoundingClientRect();
          return [s, b.x, b.y, b.width, b.height];
        });
        window.__fwShifts.length = 0;
        v.querySelector('.fw-band0-end [data-window="24h"]').click();
      `);
      await waitUntil(() => fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length > winGets0, 'win 24h GET');
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view [data-action="refresh"]')?.disabled === false`);
      const winGets1 = fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length;
      await evalJs(cdp!, `document.querySelector('imp-flywheel-view .fw-band0-end [data-window="6h"]').click();`);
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
          const sels = ['.imp-wb-topbar', '.imp-wb-breadcrumb-list', '.imp-wb-reload-btn', '.imp-wb-feedback-btn', 'imp-flywheel-view'];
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

      // 4. Real SSE-triggered revalidation (fast & slow) with mobile Operator Controls sheet open + glance status 0px shift.
      resetNet();
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/offline-harness?mode=live&inst=cdp-sync-cls&view=flywheel&window=6h` });
      await waitFor(cdp!, `Boolean(window.__fwOff?.ready && document.querySelector('imp-flywheel-view[data-mobile="true"] .fw-attention-row'))`);
      await evalJs(cdp!, `document.querySelector('button[data-action="controls"]').click();`);
      await waitFor(cdp!, `document.querySelector('imp-flywheel-view imp-sheet[open][data-sheet-aux="controls"]')?.dataset.state === 'open'`);
      await evalJs(cdp!, `
        const sh = document.querySelector('imp-flywheel-view imp-sheet[open]');
        await Promise.allSettled(sh.getAnimations({ subtree: true }).map((a) => a.finished));
        await new Promise((r) => setTimeout(r, 80));
        const body = sh.querySelector('.fw-drawer-body');
        body.scrollTop = body.scrollHeight;
        const row = body.querySelector('[data-control-group="view"] .fw-ctrl-row');
        const filters = body.querySelector('.fw-ctrl-filters');
        window.__sseRow = row;
        window.__sseFiltersY = filters.getBoundingClientRect().y;
        window.__sseDescs = [];
        window.__sseMo = new MutationObserver(() => {
          const d = body.querySelector('[data-control-group="view"] .fw-ctrl-desc');
          if (d) window.__sseDescs.push(d.textContent ?? '');
        });
        window.__sseMo.observe(body, { childList: true, characterData: true, subtree: true });
      `);
      // Fast SSE delta (20ms): zero Syncing… flash, same DOM row, 0px filter shift.
      dashDelayMs = 20;
      const sseGets0 = fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length;
      await evalJs(cdp!, `window.__fwOff.emitDelta({ kind: 'delta', storeId: 'default', ops: [{ kind: 'emit_event', eventKind: 'trace.flywheel_triage', target: 'flywheel_binding:b1' }] });`);
      await waitUntil(() => fwGets.filter((g) => g.url.includes('/api/flywheel/dashboard')).length > sseGets0, 'fast SSE GET');
      await waitFor(cdp!, `document.querySelector('imp-sheet[open] button[data-control-cmd="refresh"]')?.disabled === false`);
      const fastSse = await evalJs<{ descs: string[]; sameRow: boolean; dy: number }>(cdp!, `
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const body = document.querySelector('imp-sheet[open] .fw-drawer-body');
        return {
          descs: window.__sseDescs.slice(),
          sameRow: body.querySelector('[data-control-group="view"] .fw-ctrl-row') === window.__sseRow,
          dy: Math.round((body.querySelector('.fw-ctrl-filters').getBoundingClientRect().y - window.__sseFiltersY) * 100) / 100,
        };
      `);
      if (fastSse.descs.some((d) => d.includes('Syncing'))) failures.push(`fast SSE flashed in sheet: ${fastSse.descs.join(',')}`);
      if (!fastSse.sameRow) failures.push('fast SSE replaced sheet row DOM');
      if (fastSse.dy !== 0) failures.push(`fast SSE shifted filters dy=${fastSse.dy}`);

      // Slow SSE delta (held): surfaces Syncing… in place with 0px shift on filters & same DOM row.
      dashDelayMs = 0;
      holdDashGet = true;
      await evalJs(cdp!, `window.__fwOff.emitDelta({ kind: 'delta', storeId: 'default', ops: [{ kind: 'emit_event', eventKind: 'trace.flywheel_triage', target: 'flywheel_binding:b2' }] });`);
      await waitUntil(() => heldDashGets.length >= 1, 'slow SSE held GET');
      await waitFor(cdp!, `document.querySelector('imp-sheet[open] [data-control-group="view"] .fw-ctrl-desc')?.textContent === 'Syncing…'`, 2_000)
        .catch(() => { failures.push('slow SSE did not surface concise Syncing… in sheet'); });
      const slowSse = await evalJs<{ sameRow: boolean; dy: number }>(cdp!, `
        const body = document.querySelector('imp-sheet[open] .fw-drawer-body');
        return {
          sameRow: body.querySelector('[data-control-group="view"] .fw-ctrl-row') === window.__sseRow,
          dy: Math.round((body.querySelector('.fw-ctrl-filters').getBoundingClientRect().y - window.__sseFiltersY) * 100) / 100,
        };
      `);
      holdDashGet = false;
      releaseDashGets();
      await waitFor(cdp!, `document.querySelector('imp-sheet[open] button[data-control-cmd="refresh"]')?.disabled === false`);
      if (!slowSse.sameRow) failures.push('slow SSE replaced sheet row DOM');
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

  it('task-353: applies 0ms optimistic unpark_task control with 500/409 rollback, ok+Undo morph, and imp-triage-sync', async () => {
    resetNet();
    sim = createSim('needs_you');
    cdp!.consoleErrors.length = 0;
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(cdp!, `[...document.querySelectorAll('.fw-attention-row')].some((r) => r.textContent.includes('Harden SSE reconnect'))`);
    const clickUnpark = () => evalJs<{ gone: boolean; tone: string; dur: number }>(cdp!, `
      const row = [...document.querySelectorAll('.fw-attention-row')].find((r) => r.textContent.includes('Harden SSE reconnect'));
      row.querySelector('.fw-btn-primary').click();
      const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
      window.__fwCtrlT = t;
      return {
        gone: ![...document.querySelectorAll('.fw-attention-row')].some((r) => r.textContent.includes('Harden SSE reconnect')),
        tone: t?.tone ?? '',
        dur: t?.duration ?? -1,
      };
    `);

    // 500 rollback -> danger on same toast.
    holdControlPost = true; failControlStatus = 500;
    assert.deepEqual(await clickUnpark(), { gone: true, tone: 'info', dur: 0 });
    for (let i = 0; i < 50 && !releaseControlPost; i++) await new Promise((r) => setTimeout(r, 20));
    (releaseControlPost as () => void)();
    await waitFor(cdp!, `[...document.querySelectorAll('.fw-attention-row')].some((r) => r.textContent.includes('Harden SSE reconnect')) && window.__fwCtrlT?.tone === 'danger'`);

    // 409 rollback -> warn on same toast + re-sync GET.
    const gets0 = fwGets.length;
    holdControlPost = true; failControlStatus = 409;
    assert.deepEqual(await clickUnpark(), { gone: true, tone: 'info', dur: 0 });
    for (let i = 0; i < 50 && !releaseControlPost; i++) await new Promise((r) => setTimeout(r, 20));
    (releaseControlPost as () => void)();
    await waitFor(cdp!, `[...document.querySelectorAll('.fw-attention-row')].some((r) => r.textContent.includes('Harden SSE reconnect')) && window.__fwCtrlT?.tone === 'warn'`);
    for (let i = 0; i < 40 && fwGets.length <= gets0; i++) await new Promise((r) => setTimeout(r, 20));
    assert.ok(fwGets.length > gets0, '409 reloads flywheel');

    // 200 -> ok + Undo on same toast.
    holdControlPost = true;
    assert.deepEqual(await clickUnpark(), { gone: true, tone: 'info', dur: 0 });
    for (let i = 0; i < 50 && !releaseControlPost; i++) await new Promise((r) => setTimeout(r, 20));
    (releaseControlPost as () => void)();
    await waitFor(cdp!, `window.__fwCtrlT?.tone === 'ok' && window.__fwCtrlT?.hasAttribute('undo')`);

    // Cross-plugin imp-triage-sync hides & restores G10 row synchronously at 0ms.
    const syncRes = await evalJs<{ afterPending: boolean; afterRollback: boolean }>(cdp!, `
      const has = () => [...document.querySelectorAll('.fw-attention-row')].some((r) => r.textContent.includes('G10 ceiling'));
      document.dispatchEvent(new CustomEvent('imp-triage-sync', { detail: { kind: 'pending', id: 'bind-g10', action: 'accept', storeId: 'default', source: 'tasks' } }));
      const afterPending = has();
      document.dispatchEvent(new CustomEvent('imp-triage-sync', { detail: { kind: 'rollback', id: 'bind-g10', action: 'accept', storeId: 'default', source: 'tasks' } }));
      return { afterPending, afterRollback: has() };
    `);
    assert.deepEqual(syncRes, { afterPending: false, afterRollback: true });
    assert.deepEqual(cdp!.consoleErrors.filter((m) => !(/\/api\/flywheel\/control/.test(m) && /(500|409)/.test(m))), []);
    cdp!.consoleErrors.length = 0;
    resetNet();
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

      v.openDrawer({ kind: 'task', id: 'task-6714' }, null, { emit: false });
      await new Promise((r) => requestAnimationFrame(r));
      const taskIdInStrip = (sh.querySelector('.fw-drawer-strip')?.textContent ?? '').includes('task-6714');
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
        v.openDrawer({ kind: 'lane', id: 'train' }, null, { emit: false });
        const trainSt = Math.round(b.scrollTop);
        const trainScrollable = b.scrollHeight > b.clientHeight;

        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
        b.scrollTop = 380;
        v.closeDrawer({ emit: false, restoreFocus: false });
        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
        const reopenSt = Math.round(b.scrollTop);

        // Task prose is not a nested scroll trap inside mobile sheet.
        v.setState({
          taskDetail: {
            taskId: 'task-6710', loading: false, error: null, title: 'Long task',
            description: 'line of detail '.repeat(40), status: 'in_progress', priority: 1,
            owner: null, parkedReason: null, blockerSummary: null, blockerCategory: null,
            waitingOnViewer: false, ready: true, unblocksCount: 0, dependsOn: [], unblocks: [],
            proseMissingDeps: [], reviewCount: 0, latestVerdict: null, threadId: null,
            changeRef: null, timeline: [],
          },
        });
        v.openDrawer({ kind: 'task', id: 'task-6710' }, null, { emit: false });
        const prose = b.querySelector('.fw-drawer-prose');
        const pcs = prose ? getComputedStyle(prose) : null;
        const proseSnap = pcs ? { ovY: pcs.overflowY, obY: pcs.overscrollBehaviorY, maxH: pcs.maxBlockSize } : null;
        v.openDrawer({ kind: 'suite', id: 'arch-oss' }, null, { emit: false });
        await new Promise((r) => setTimeout(r, 450));
        const pr = v.querySelector('imp-sheet[open] .imp-sheet-pill').getBoundingClientRect();
        return {
          checksSt, checksScrollable, arrowFocused, trainSt, trainScrollable, reopenSt,
          prose: proseSnap,
          pillPt: { x: Math.round(pr.left + pr.width / 2), y: Math.round(pr.top + pr.height / 2) },
        };
      `);
      assert.equal(resets['checksScrollable'], true);
      assert.equal(resets['checksSt'], 0, 'switching Findings -> Checks resets scrollTop');
      assert.equal(resets['arrowFocused'], 'runs', 'ArrowRight focuses live Runs tab');
      assert.equal(resets['trainScrollable'], true);
      assert.equal(resets['trainSt'], 0, 'switching to tall lane:train resets scrollTop');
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
        v.setState({ section: 'items' });
        v.setState({ section: 'trends' });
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
        const closedSnap = [Math.round(sr.top), Math.round(sr.bottom), Math.round(sr.left), Math.round(sr.right)];
        return { openSnap, closedSnap };
      `);
      const os = desk['openSnap'] as { pane: number[]; dr: number[]; drCh: number; drSh: number; padB: number; lastBot: number; bbTop: number };
      assert.ok(os.dr[0]! >= os.pane[0]! - 1 && os.dr[1]! <= os.pane[1]! + 1 && os.dr[1]! <= 900, `docked drawer bounded to pane: ${JSON.stringify(os)}`);
      assert.ok(os.drSh > os.drCh, `docked drawer scrolls internally: ${JSON.stringify(os)}`);
      assert.ok(os.padB > 16, `docked drawer padding-block-end wins cascade: ${os.padB}`);
      assert.ok(os.lastBot <= os.bbTop + 1, `docked drawer last child clears bottombar: ${JSON.stringify(os)}`);
      assert.deepEqual(desk['closedSnap'], os.pane, 'closed .fw-scroll remains full-bleed inside pane');

      // 7. Docked drawer wheel/touch + short .fw-drawer-prose vertical chaining, and tablet 1024x640 overlay drawer scroll.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 520, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      const proseProbe = await evalJs<{ obX: string; obY: string; nonOv: boolean; drSh: number; drCh: number; stBefore: number; pt: { x: number; y: number } }>(cdp!, `
        window.dispatchEvent(new Event('resize'));
        const v = document.querySelector('imp-flywheel-view');
        v.setState({
          taskDetail: {
            taskId: 'task-6710', loading: false, error: null, title: 'Short prose task',
            description: 'Concise two-line summary that does not overflow prose cap.', status: 'in_progress', priority: 1,
            owner: null, parkedReason: null, blockerSummary: null, blockerCategory: null,
            waitingOnViewer: false, ready: true, unblocksCount: 0,
            dependsOn: Array.from({ length: 6 }, (_, i) => ({ id: 'task-dep-' + i, title: 'Dependency ' + i, status: 'done', terminal: true })),
            unblocks: [], proseMissingDeps: [], reviewCount: 0, latestVerdict: null, threadId: null,
            changeRef: null,
            timeline: Array.from({ length: 6 }, (_, i) => ({ label: 'Activity event ' + i + ' with extra detail text', ts_ms: Date.now() - i * 60_000 })),
          },
        });
        v.openDrawer({ kind: 'task', id: 'task-6710' }, null, { emit: false });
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

  it('renders a single-row 1x5 interlocking chevron pipeline with semantic health across mobile/tablet/desktop, LTR/RTL, dark/light/mono, forced-colors, scaling & CLS <= 0.01', async () => {
    resetNet();
    sim = createSim('clear');
    cdp!.consoleErrors.length = 0;
    const baseDash = buildDashboard(sim, '6h', 'all', 'all');
    const baseHealth = buildHealth(sim);
    const sampleDash = {
      ...baseDash,
      summary: {
        ...baseDash.summary,
        queued: 10,
        ready: 0,
        dag_waiting: 10,
        attention_blocked: 0,
        stopped: 0,
        working: 9,
        in_review: 2,
        in_flight: 11,
        approved: 0,
        approved_in_batch: 0,
        approved_waiting_batch: 0,
        submitted: 4,
        live_promoted_rev: 512,
        promoting_target_tip: 520,
        landed_in_window: 12,
        landed_today: 39,
        changes_per_hr: 2,
        closed_no_change_in_window: 0,
        bottleneck_stage: 'in_review',
        bottleneck_reason: 'review queue depth',
      },
    };
    const hugeDash = {
      ...sampleDash,
      window: '24h',
      summary: {
        ...sampleDash.summary,
        queued: 9_999,
        ready: 9_999,
        dag_waiting: 0,
        in_flight: 1_234,
        working: 1_000,
        in_review: 234,
        approved: 0,
        submitted: 9_999,
        landed_in_window: 9_999,
      },
    };
    const incidentDash = {
      ...sampleDash,
      window: '24h',
      summary: {
        ...sampleDash.summary,
        queued: 7,
        ready: 5,
        dag_waiting: 0,
        attention_blocked: 2,
        approved: 3,
        approved_in_batch: 1,
        approved_waiting_batch: 2,
        submitted: 2,
        landed_in_window: 86,
        bottleneck_stage: 'in_review',
        bottleneck_reason: 'review queue depth',
      },
      lane_health: {
        ...baseDash.lane_health,
        circuit_breaker: { state: 'open', label: 'Open', circuit_open: true, external_pause_active: false, parked_count: 2, parked_items: [] },
        submit_lane: { state: 'paused', paused: true, pause_reason: 'freeze', queued: 3, consecutive_errors: 0, last_error: null },
        promote_lane: { state: 'blocked', paused: false, promoting: 2, live_promoted_rev: 512, target_tip: 520, blocked_culprit_rev: 519, last_error: 'Canary probe timed out' },
      },
    };
    const healthyDash = {
      ...sampleDash,
      window: '24h',
      summary: {
        ...sampleDash.summary,
        bottleneck_stage: null,
        bottleneck_reason: null,
      },
    };

    try {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(cdp!, `/All clear/i.test(document.querySelector('imp-flywheel-view .fw-verdict-headline')?.textContent ?? '') && Boolean(document.querySelector('imp-flywheel-view [data-band="pipeline"] .fw-stage-tile'))`);

      const inspectPipeline = () =>
        evalJs<{
          tag: string;
          role: string;
          ids: string[];
          liTags: string[];
          topSpread: number;
          lefts: number[];
          rights: number[];
          docOv: number;
          scOv: number;
          bandOv: number;
          gridOv: number;
          clipped: string[];
          minFontPx: number;
          undersized: string[];
          overlaps: string[];
          lowContrast: string[];
          lowSeamContrast: string[];
          tabularOk: boolean;
          subDisplays: string[];
          infoDisplays: string[];
          ariaLabels: string[];
          states: Array<{
            id: string;
            state: string;
            tone: string;
            bn: boolean;
            sel: boolean;
            fw: number;
            tileClip: string;
            btnClip: string;
            btnBefore: string;
            chevClip: string;
            fillClip: string;
            chevH: number;
            chevScaleX: number;
            chevSkewB: number;
            fillBg: string;
            ringBg: string;
            flagVisible: boolean;
            reasonText: string;
            reasonVisible: boolean;
            dotRadius: number;
            dotTransform: string;
          }>;
          tileH: number;
          gridH: number;
          selBgDiff: boolean;
        }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          const sc = v.querySelector('.fw-scroll');
          const band = v.querySelector('[data-band="pipeline"]');
          const grid = band.querySelector('.fw-stage-grid');
          const tiles = [...grid.querySelectorAll('.fw-stage-tile')];
          const rects = tiles.map((t) => t.getBoundingClientRect());
          const tops = rects.map((r) => r.top);
          const cv = document.createElement('canvas');
          cv.width = 1; cv.height = 1;
          const cx = cv.getContext('2d', { willReadFrequently: true });
          const rgba = (c) => {
            if (!c || c === 'transparent') return [0, 0, 0, 0];
            cx.clearRect(0, 0, 1, 1);
            cx.fillStyle = 'rgba(0,0,0,0)';
            cx.fillStyle = c;
            cx.fillRect(0, 0, 1, 1);
            const d = cx.getImageData(0, 0, 1, 1).data;
            return [d[0], d[1], d[2], d[3] / 255];
          };
          const comp = (fg, bg) => {
            const a = fg[3];
            return [fg[0] * a + bg[0] * (1 - a), fg[1] * a + bg[1] * (1 - a), fg[2] * a + bg[2] * (1 - a), 1];
          };
          const effBg = (el) => {
            const stack = [];
            for (let cur = el; cur; cur = cur.parentElement) stack.push(rgba(getComputedStyle(cur).backgroundColor));
            let acc = [255, 255, 255, 1];
            for (let i = stack.length - 1; i >= 0; i--) acc = comp(stack[i], acc);
            return acc;
          };
          const lum = (c) => {
            const ch = (n) => { const s = n / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
            return 0.2126 * ch(c[0]) + 0.7152 * ch(c[1]) + 0.0722 * ch(c[2]);
          };
          const cr = (fg, bg) => {
            const [l1, l2] = [lum(comp(fg, bg)), lum(bg)].sort((a, b) => b - a);
            return (l1 + 0.05) / (l2 + 0.05);
          };
          const clipped = [];
          const lowContrast = [];
          const lowSeamContrast = [];
          let minFontPx = Infinity;
          let tabularOk = true;
          const states = tiles.map((t, i) => {
            const btn = t.querySelector('.fw-stage-btn');
            const lbl = t.querySelector('.fw-stage-label');
            const cnt = t.querySelector('.fw-stage-count');
            const sub = t.querySelector('.fw-stage-sub');
            const flag = t.querySelector('.fw-stage-flag');
            const dot = flag?.querySelector('.fw-lane-dot') ?? null;
            const reason = flag?.querySelector('.fw-stage-reason') ?? null;
            if (lbl.scrollWidth > lbl.clientWidth + 1 || lbl.getBoundingClientRect().height < 10) {
              clipped.push(t.dataset.stage + ':label(' + lbl.scrollWidth + '>' + lbl.clientWidth + ')');
            }
            if (cnt.scrollWidth > cnt.clientWidth + 1 || cnt.getBoundingClientRect().height < 10) {
              clipped.push(t.dataset.stage + ':count(' + cnt.scrollWidth + '>' + cnt.clientWidth + ')');
            }
            const cntCs = getComputedStyle(cnt);
            if (!cntCs.fontVariantNumeric.includes('tabular-nums')) tabularOk = false;
            const chev = getComputedStyle(t, '::before');
            const fill = getComputedStyle(t, '::after');
            const paintedBg = comp(rgba(fill.backgroundColor), effBg(t));
            for (const el of [lbl, cnt, sub, reason]) {
              if (!el) continue;
              const cs = getComputedStyle(el);
              if (cs.display === 'none') continue;
              const r = el.getBoundingClientRect();
              if (r.width === 0 || r.height === 0) continue;
              minFontPx = Math.min(minFontPx, parseFloat(cs.fontSize));
              const ratio = cr(rgba(cs.color), paintedBg);
              if (ratio < 4.5) lowContrast.push(t.dataset.stage + ':' + el.className + ':' + ratio.toFixed(2));
            }
            if (i < tiles.length - 1) {
              const nextChev = getComputedStyle(tiles[i + 1], '::before');
              const nextBg = comp(rgba(getComputedStyle(tiles[i + 1], '::after').backgroundColor), effBg(tiles[i + 1]));
              const zCur = parseInt(chev.zIndex, 10) || 0;
              const zNext = parseInt(nextChev.zIndex, 10) || 0;
              const seamColor = rgba((zCur > zNext ? chev : nextChev).backgroundColor);
              const sr = Math.min(cr(seamColor, paintedBg), cr(seamColor, nextBg));
              if (sr < 3.0) lowSeamContrast.push(t.dataset.stage + ':seam:' + sr.toFixed(2));
            }
            const flagR = flag ? flag.getBoundingClientRect() : null;
            const flagVisible = Boolean(flag && !flag.hidden && flagR && flagR.width > 0 && flagR.height > 0);
            const dotCs = dot ? getComputedStyle(dot) : null;
            if (flagVisible && dotCs) {
              const dr = cr(rgba(dotCs.backgroundColor), paintedBg);
              if (dr < 3.0) lowSeamContrast.push(t.dataset.stage + ':dot:' + dr.toFixed(2));
            }
            const reasonR = reason ? reason.getBoundingClientRect() : null;
            const m = /^matrix\\(([^)]+)\\)$/.exec(chev.transform);
            const chevScaleX = m ? parseFloat(m[1].split(',')[0]) : 1;
            const chevSkewB = m ? parseFloat(m[1].split(',')[1]) : 0;
            return {
              id: t.dataset.stage,
              state: t.dataset.state ?? '',
              tone: t.dataset.tone ?? '',
              bn: t.dataset.bottleneck === 'true',
              sel: t.dataset.selected === 'true',
              fw: parseInt(cntCs.fontWeight, 10) || 0,
              tileClip: getComputedStyle(t).clipPath,
              btnClip: getComputedStyle(btn).clipPath,
              btnBefore: getComputedStyle(btn, '::before').content,
              chevClip: chev.clipPath,
              fillClip: fill.clipPath,
              chevH: parseFloat(chev.height) || 0,
              chevScaleX,
              chevSkewB,
              fillBg: paintedBg.map(Math.round).join(','),
              ringBg: rgba(chev.backgroundColor).map(Math.round).join(','),
              flagVisible,
              reasonText: reason?.textContent ?? '',
              reasonVisible: Boolean(flagVisible && reasonR && reasonR.width > 0 && reasonR.height > 0),
              dotRadius: dotCs ? parseFloat(dotCs.borderTopLeftRadius) || 0 : 0,
              dotTransform: dotCs ? dotCs.transform : 'none',
            };
          });
          const btns = [...grid.querySelectorAll('button')].filter((b) => {
            const r = b.getBoundingClientRect();
            return r.width > 0 && r.height > 0 && getComputedStyle(b).visibility !== 'hidden';
          });
          const undersized = [];
          for (const b of btns) {
            const r = b.getBoundingClientRect();
            if (r.width < 43.5 || r.height < 43.5) undersized.push(b.className + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
          const overlaps = [];
          for (let i = 0; i < btns.length; i++) {
            for (let j = i + 1; j < btns.length; j++) {
              const a = btns[i].getBoundingClientRect(), b = btns[j].getBoundingClientRect();
              const ow = Math.min(a.right, b.right) - Math.max(a.left, b.left);
              const oh = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
              if (ow > 0.5 && oh > 0.5) overlaps.push(btns[i].className + 'x' + btns[j].className + ':' + Math.round(ow) + 'x' + Math.round(oh));
            }
          }
          const selState = states.find((s) => s.sel);
          return {
            tag: grid.tagName,
            role: grid.getAttribute('role') ?? '',
            ids: tiles.map((t) => t.dataset.stage),
            liTags: tiles.map((t) => t.tagName),
            topSpread: Number((Math.max(...tops) - Math.min(...tops)).toFixed(2)),
            lefts: rects.map((r) => r.left),
            rights: rects.map((r) => r.right),
            docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
            scOv: Math.max(0, sc.scrollWidth - sc.clientWidth),
            bandOv: Math.max(0, band.scrollWidth - band.clientWidth),
            gridOv: Math.max(0, grid.scrollWidth - grid.clientWidth),
            clipped,
            minFontPx,
            undersized,
            overlaps,
            lowContrast,
            lowSeamContrast,
            tabularOk,
            subDisplays: tiles.map((t) => getComputedStyle(t.querySelector('.fw-stage-sub')).display),
            infoDisplays: tiles.map((t) => getComputedStyle(t.querySelector('.fw-kpi-info-btn')).display),
            ariaLabels: tiles.map((t) => t.querySelector('.fw-stage-btn').getAttribute('aria-label') ?? ''),
            states,
            tileH: Math.round(rects[0].height),
            gridH: Math.round(grid.getBoundingClientRect().height),
            selBgDiff: Boolean(selState && selState.fillBg !== states[4].fillBg),
          };
        `);

      const matrix: ReadonlyArray<{
        w: number;
        h: number;
        mobile: boolean;
        coarse: boolean;
        dir: 'ltr' | 'rtl';
        scheme: 'dark' | 'light';
        mono?: boolean;
        mode?: 'sample' | 'huge' | 'incident' | 'healthy';
        selected?: 'queued' | 'in_flight' | 'approved';
        shot?: string;
      }> = [
        { w: 443, h: 862, mobile: true, coarse: true, dir: 'ltr', scheme: 'dark', mono: true, shot: 'fw_pipe_443_od_ltr' },
        { w: 443, h: 862, mobile: true, coarse: true, dir: 'ltr', scheme: 'dark', mode: 'incident', selected: 'approved', shot: 'fw_pipe_443_incident' },
        { w: 443, h: 862, mobile: true, coarse: true, dir: 'rtl', scheme: 'light', selected: 'queued', shot: 'fw_pipe_443_light_rtl' },
        { w: 443, h: 862, mobile: true, coarse: true, dir: 'ltr', scheme: 'light', mode: 'huge' },
        { w: 375, h: 812, mobile: true, coarse: true, dir: 'ltr', scheme: 'dark', mono: true, mode: 'huge', selected: 'queued', shot: 'fw_pipe_375_od_huge' },
        { w: 375, h: 812, mobile: true, coarse: true, dir: 'rtl', scheme: 'dark' },
        { w: 375, h: 812, mobile: true, coarse: true, dir: 'ltr', scheme: 'light', mode: 'huge' },
        { w: 360, h: 800, mobile: true, coarse: true, dir: 'ltr', scheme: 'dark', mono: true, mode: 'huge' },
        { w: 320, h: 568, mobile: true, coarse: true, dir: 'ltr', scheme: 'dark', mono: true, mode: 'huge', shot: 'fw_pipe_320_od_huge' },
        { w: 768, h: 1024, mobile: false, coarse: true, dir: 'ltr', scheme: 'dark', mono: true, mode: 'huge', shot: 'fw_pipe_768_od_ltr' },
        { w: 768, h: 1024, mobile: false, coarse: true, dir: 'rtl', scheme: 'light', selected: 'queued' },
        { w: 1024, h: 768, mobile: false, coarse: false, dir: 'ltr', scheme: 'dark', mono: true, mode: 'huge' },
        { w: 1440, h: 900, mobile: false, coarse: false, dir: 'ltr', scheme: 'dark', mono: true, selected: 'approved', shot: 'fw_pipe_1440_od_ltr' },
        { w: 1440, h: 900, mobile: false, coarse: false, dir: 'ltr', scheme: 'dark', mono: true, mode: 'incident', shot: 'fw_pipe_1440_od_incident' },
        { w: 1440, h: 900, mobile: false, coarse: false, dir: 'ltr', scheme: 'light', mode: 'incident', shot: 'fw_pipe_1440_light_incident' },
        { w: 1440, h: 900, mobile: false, coarse: false, dir: 'ltr', scheme: 'light', mode: 'healthy', shot: 'fw_pipe_1440_light_ltr' },
        { w: 1440, h: 900, mobile: false, coarse: false, dir: 'rtl', scheme: 'dark', selected: 'queued', shot: 'fw_pipe_1440_dark_rtl' },
        { w: 1680, h: 1822, mobile: false, coarse: false, dir: 'ltr', scheme: 'dark', mono: true, selected: 'approved', shot: 'fw_pipe_1680_od_ltr' },
        { w: 1680, h: 1822, mobile: false, coarse: false, dir: 'rtl', scheme: 'light', mode: 'incident', selected: 'in_flight' },
      ];

      for (const c of matrix) {
        const mode = c.mode ?? 'sample';
        const dash = mode === 'huge' ? hugeDash : mode === 'incident' ? incidentDash : mode === 'healthy' ? healthyDash : sampleDash;
        const tag = `${c.w}x${c.h} ${c.dir} ${c.scheme}${c.mono ? ' mono' : ''} ${mode}${c.selected ? ` sel=${c.selected}` : ''}`;
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: c.w, height: c.h, deviceScaleFactor: 2, mobile: c.coarse });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: c.coarse });
        await evalJs(cdp!, `
          document.documentElement.setAttribute('dir', '${c.dir}');
          window.__fwCdp.themeMod.setUserPrefs({ colorScheme: '${c.scheme}' });
          if (${Boolean(c.mono)}) document.documentElement.setAttribute('data-theme', 'terminal-one-dark');
          else document.documentElement.removeAttribute('data-theme');
          const v = document.querySelector('imp-flywheel-view');
          v.closeDrawer?.({ emit: false, restoreFocus: false });
          v.setState({
            data: ${JSON.stringify(dash)},
            health: ${JSON.stringify(baseHealth)},
            stageFilter: ${c.selected ? JSON.stringify(c.selected) : 'null'},
          });
          window.dispatchEvent(new Event('resize'));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        const p = await inspectPipeline();
        assert.equal(p.tag, 'OL', `${tag}: semantic <ol>`);
        assert.equal(p.role, 'list', `${tag}: role=list`);
        assert.deepEqual(p.liTags, ['LI', 'LI', 'LI', 'LI', 'LI'], `${tag}: 5 <li> stages`);
        assert.deepEqual(p.ids, ['queued', 'in_flight', 'approved', 'promoting', 'landed'], `${tag}: canonical order`);
        assert.ok(p.topSpread <= 1, `${tag}: single row equal top (spread=${p.topSpread})`);
        for (let i = 0; i < 5; i++) {
          const st = p.states[i]!;
          assert.equal(st.tileClip, 'none', `${tag}: tile ${st.id} unclipped`);
          assert.equal(st.btnClip, 'none', `${tag}: button ${st.id} unclipped`);
          assert.equal(st.btnBefore, 'none', `${tag}: no top dot on ${st.id}`);
          assert.match(st.chevClip, /^polygon\(/, `${tag}: chevron border polygon on ${st.id}`);
          assert.match(st.fillClip, /^polygon\(/, `${tag}: chevron fill polygon on ${st.id}`);
          assert.ok(Math.abs(st.chevH - p.tileH) <= 1.5, `${tag}: full-height chevron ${st.id} (${st.chevH} vs ${p.tileH})`);
          assert.equal(st.chevSkewB, 0, `${tag}: no rotated top arrowhead on ${st.id}`);
          assert.equal(st.chevScaleX, c.dir === 'rtl' ? -1 : 1, `${tag}: chevron direction ${st.id}`);
          if (i < 4) {
            if (c.dir === 'ltr') {
              assert.ok(p.lefts[i]! < p.lefts[i + 1]! && p.rights[i]! <= p.lefts[i + 1]! + 0.5, `${tag}: LTR order at ${i}`);
            } else {
              assert.ok(p.rights[i]! > p.rights[i + 1]! && p.lefts[i]! >= p.rights[i + 1]! - 0.5, `${tag}: RTL order at ${i}`);
            }
          }
        }
        // First stage flat start, last stage flat end (no trailing point after Landed).
        assert.match(p.states[0]!.chevClip, /^polygon\(0px 0px, .*, 0px 50%\)$/, `${tag}: flat start on queued`);
        assert.match(p.states[4]!.chevClip, /^polygon\(0px 0px, (?:100%|calc\(100% - 0px\)) 0px, 100% 50%,/, `${tag}: flat end on landed`);
        // Semantic problem-only health: healthy stages (incl. Landed) stay calm neutral with zero decorative dot.
        if (mode === 'healthy') {
          assert.deepEqual(p.states.map((s) => s.tone), ['neutral', 'neutral', 'neutral', 'neutral', 'neutral'], `${tag}: all neutral`);
          assert.deepEqual(p.states.map((s) => s.flagVisible), [false, false, false, false, false], `${tag}: zero decorative dots`);
          assert.equal(new Set(p.states.map((s) => s.fillBg)).size, 1, `${tag}: uniform calm neutral fill`);
          assert.equal(new Set(p.states.map((s) => s.ringBg)).size, 1, `${tag}: uniform neutral chevron seam`);
        } else if (mode === 'incident') {
          assert.deepEqual(p.states.map((s) => s.tone), ['danger', 'warn', 'warn', 'danger', 'neutral'], `${tag}: incident tones`);
          assert.deepEqual(p.states.map((s) => s.flagVisible), [true, true, true, true, false], `${tag}: flags only on problem stages`);
          assert.deepEqual(p.states.map((s) => s.reasonText), ['Breaker open', 'Bottleneck', 'Paused', 'Blocked @519', '']);
          // Non-color shapes: danger = upright square, warn = rotated diamond.
          assert.ok(p.states[0]!.dotTransform === 'none' && p.states[0]!.dotRadius < 3, `${tag}: danger square queued`);
          assert.ok(p.states[1]!.dotTransform !== 'none' && p.states[1]!.dotRadius < 3, `${tag}: warn diamond in_flight`);
          assert.ok(p.states[2]!.dotTransform !== 'none' && p.states[2]!.dotRadius < 3, `${tag}: warn diamond approved`);
          assert.ok(p.states[3]!.dotTransform === 'none' && p.states[3]!.dotRadius < 3, `${tag}: danger square promoting`);
          if (!c.selected) {
            assert.notEqual(p.states[0]!.fillBg, p.states[4]!.fillBg, `${tag}: danger fill distinct from neutral`);
            assert.notEqual(p.states[1]!.fillBg, p.states[4]!.fillBg, `${tag}: warn fill distinct from neutral`);
            assert.notEqual(p.states[0]!.fillBg, p.states[1]!.fillBg, `${tag}: danger fill distinct from warn`);
          }
          if (c.w >= 1024) {
            assert.deepEqual(p.states.map((s) => s.reasonVisible), [true, true, true, true, false], `${tag}: inline reasons visible on desktop`);
          }
        } else {
          assert.deepEqual(p.states.map((s) => s.tone), ['neutral', 'warn', 'neutral', 'neutral', 'neutral'], `${tag}: only bottleneck tinted`);
          assert.deepEqual(p.states.map((s) => s.flagVisible), [false, true, false, false, false], `${tag}: only bottleneck flagged`);
          assert.equal(p.states[0]!.state, 'active');
          assert.ok(p.states[0]!.fw >= 600, `${tag}: active count semibold`);
          assert.equal(p.states[1]!.bn, true);
          assert.equal(p.states[1]!.reasonText, 'Bottleneck');
          assert.ok(p.states[1]!.dotTransform !== 'none' && p.states[1]!.dotRadius < 3, `${tag}: bottleneck diamond mark`);
          assert.equal(p.states[2]!.state, 'idle');
          assert.equal(p.states[2]!.fw, 400, `${tag}: idle count regular weight`);
          assert.equal(p.states[3]!.fillBg, p.states[4]!.fillBg, `${tag}: healthy promoting & landed share neutral fill`);
          assert.match(p.ariaLabels[0]!, mode === 'huge' ? /^Stage 1 of 5, Queued: 9,999 / : /^Stage 1 of 5, Queued: 10 /);
          assert.match(p.ariaLabels[1]!, /^Stage 2 of 5, In Flight: .*Bottleneck: review queue depth$/);
          assert.match(p.ariaLabels[3]!, /^Stage 4 of 5, Promoting: /);
          assert.match(p.ariaLabels[4]!, mode === 'huge' ? /^Stage 5 of 5, Landed \(24h\): 9,999 / : /^Stage 5 of 5, Landed \(6h\): 12 /);
        }
        if (c.selected) {
          const sel = p.states.find((s) => s.id === c.selected)!;
          assert.equal(sel.sel, true, `${tag}: ${c.selected} selected`);
          assert.equal(p.selBgDiff, true, `${tag}: selected background distinct`);
        }
        assert.equal(p.docOv, 0, `${tag}: 0px doc overflow`);
        assert.equal(p.scOv, 0, `${tag}: 0px scroll overflow`);
        assert.equal(p.bandOv, 0, `${tag}: 0px band overflow`);
        assert.equal(p.gridOv, 0, `${tag}: 0px grid overflow`);
        assert.deepEqual(p.clipped, [], `${tag}: unclipped labels & counts`);
        assert.ok(p.minFontPx >= 11, `${tag}: font floor >= 11px (got ${p.minFontPx})`);
        assert.equal(p.tabularOk, true, `${tag}: tabular-nums counts`);
        assert.deepEqual(p.overlaps, [], `${tag}: 0px button hit-box overlap`);
        if (c.coarse) assert.deepEqual(p.undersized, [], `${tag}: >= 44x44px coarse hit targets`);
        assert.deepEqual(p.lowContrast, [], `${tag}: WCAG AA >= 4.5 text contrast`);
        assert.deepEqual(p.lowSeamContrast, [], `${tag}: WCAG >= 3.0 chevron seam & status dot contrast`);
        if (c.mobile) {
          assert.deepEqual(p.subDisplays, ['none', 'none', 'none', 'none', 'none'], `${tag}: sub tucked on mobile`);
          assert.deepEqual(p.infoDisplays, ['none', 'none', 'none', 'none', 'none'], `${tag}: info tucked on mobile`);
          assert.ok(p.tileH <= 56, `${tag}: compact mobile stage height <= 56px (got ${p.tileH})`);
        } else {
          assert.ok(p.infoDisplays.every((d) => d !== 'none'), `${tag}: info buttons visible on desktop/tablet`);
          assert.ok(p.subDisplays.every((d) => d !== 'none'), `${tag}: sub visible on desktop/tablet`);
        }
        if (c.shot) await saveShot(cdp!, c.shot);
      }

      // Desktop stage-filter toggle, clear-stage-filter, unclipped :focus-visible & preserveDom SSE update.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      const tabFocus = async (sel: string): Promise<void> => {
        await evalJs(cdp!, `
          const target = document.querySelector(${JSON.stringify(sel)});
          document.getElementById('__fw-pipe-fv')?.remove();
          const s = document.createElement('span');
          s.id = '__fw-pipe-fv';
          s.tabIndex = 0;
          s.style.cssText = 'position:fixed;inset:0 auto auto 0;width:1px;height:1px;opacity:0;pointer-events:none;';
          target.parentElement.insertBefore(s, target);
          s.focus({ preventScroll: true });
        `);
        await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
        await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
        await evalJs(cdp!, `document.getElementById('__fw-pipe-fv')?.remove();`);
      };
      await tabFocus('[data-band="pipeline"] .fw-stage-tile[data-stage="queued"] .fw-stage-btn');
      const deskFlow = await evalJs<Record<string, unknown>>(cdp!, `
        document.documentElement.setAttribute('dir', 'ltr');
        document.documentElement.removeAttribute('data-theme');
        window.__fwCdp.themeMod.setUserPrefs({ colorScheme: 'dark' });
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ data: ${JSON.stringify(sampleDash)}, stageFilter: null });
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(r));
        const band = v.querySelector('[data-band="pipeline"]');
        const qTile = band.querySelector('.fw-stage-tile[data-stage="queued"]');
        const qBtn = qTile.querySelector('.fw-stage-btn');
        const beforeRefs = [...band.querySelectorAll('.fw-stage-grid, .fw-stage-tile, .fw-stage-btn, .fw-stage-label, .fw-stage-count, .fw-stage-flag, .fw-stage-sub, .fw-kpi-info-btn')];
        qBtn.click();
        const pressedOn = qBtn.getAttribute('aria-pressed');
        const selOn = qTile.dataset.selected;
        const chip = v.querySelector('[data-action="clear-stage-filter"]');
        const chipText = chip.hidden ? '' : chip.textContent;
        qBtn.focus({ focusVisible: true });
        v.setState({ data: ${JSON.stringify(hugeDash)} });
        const afterRefs = [...band.querySelectorAll('.fw-stage-grid, .fw-stage-tile, .fw-stage-btn, .fw-stage-label, .fw-stage-count, .fw-stage-flag, .fw-stage-sub, .fw-kpi-info-btn')];
        const sameDom = beforeRefs.length === afterRefs.length && beforeRefs.every((n, i) => n === afterRefs[i]);
        const keptFocus = document.activeElement === qBtn;
        const updatedCount = qTile.querySelector('.fw-stage-count').textContent;
        chip.click();
        const pressedAfterClear = qBtn.getAttribute('aria-pressed');
        const selAfterClear = qTile.dataset.selected ?? null;
        qBtn.click();
        qBtn.click();
        const pressedAfterToggleOff = qBtn.getAttribute('aria-pressed');
        const br = band.getBoundingClientRect();
        const focusClips = [];
        for (const sel of [
          '.fw-stage-tile[data-stage="queued"] .fw-stage-btn',
          '.fw-stage-tile[data-stage="landed"] .fw-stage-btn',
          '.fw-stage-tile[data-stage="landed"] .fw-kpi-info-btn',
        ]) {
          const el = band.querySelector(sel);
          el.focus({ focusVisible: true });
          const cs = getComputedStyle(el);
          const ow = cs.outlineStyle === 'none' ? 0 : parseFloat(cs.outlineWidth);
          const pad = ow + (parseFloat(cs.outlineOffset) || 0);
          const r = el.getBoundingClientRect();
          if (!el.matches(':focus-visible') || ow < 2 || r.left - pad < br.left - 0.5 || r.right + pad > br.right + 0.5 || r.top - pad < br.top - 0.5 || r.bottom + pad > br.bottom + 0.5) {
            focusClips.push(sel + ':ow=' + ow + ',pad=' + pad);
          }
        }
        v.setState({ data: ${JSON.stringify(incidentDash)} });
        band.querySelector('.fw-stage-tile[data-stage="promoting"] .fw-kpi-info-btn').click();
        const pop = [...document.querySelectorAll('imp-popover')].find((p) => p.open);
        const popNotice = pop?.querySelector('[data-part="kpi-health"]');
        const popTone = popNotice?.getAttribute('data-tone') ?? '';
        const popExplains = Boolean(popNotice && /Promote blocked on @519.*Canary probe timed out/.test(popNotice.textContent ?? ''));
        band.querySelector('.fw-stage-tile[data-stage="landed"] .fw-kpi-info-btn').click();
        const healthyPop = [...document.querySelectorAll('imp-popover')].find((p) => p.open);
        const healthyHasNotice = Boolean(healthyPop?.querySelector('[data-part="kpi-health"]'));
        const healthyRowOk = Boolean(healthyPop && /Stage health.*Healthy/.test(healthyPop.textContent ?? ''));
        band.querySelector('.fw-stage-tile[data-stage="landed"] .fw-kpi-info-btn').click();
        return { pressedOn, selOn, chipText, sameDom, keptFocus, updatedCount, pressedAfterClear, selAfterClear, pressedAfterToggleOff, focusClips, popTone, popExplains, healthyHasNotice, healthyRowOk };
      `);
      assert.deepEqual(deskFlow, {
        pressedOn: 'true',
        selOn: 'true',
        chipText: 'Stage: Queued ×',
        sameDom: true,
        keptFocus: true,
        updatedCount: '9,999',
        pressedAfterClear: 'false',
        selAfterClear: null,
        pressedAfterToggleOff: 'false',
        focusClips: [],
        popTone: 'danger',
        popExplains: true,
        healthyHasNotice: false,
        healthyRowOk: true,
      });

      // Mobile 443x862: tap opens kpi sheet with breakdown, Filter Pipeline Items selects stage, clear-stage-filter clears.
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await tabFocus('[data-band="pipeline"] .fw-stage-tile[data-stage="in_flight"] .fw-stage-btn');
      const mobFlow = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ data: ${JSON.stringify(sampleDash)}, stageFilter: null });
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const tile = v.querySelector('.fw-stage-tile[data-stage="in_flight"]');
        const btn = tile.querySelector('.fw-stage-btn');
        btn.focus({ focusVisible: true });
        const br = v.querySelector('[data-band="pipeline"]').getBoundingClientRect();
        const cs = getComputedStyle(btn);
        const pad = parseFloat(cs.outlineWidth) + (parseFloat(cs.outlineOffset) || 0);
        const r = btn.getBoundingClientRect();
        const focusOk = btn.matches(':focus-visible') && parseFloat(cs.outlineWidth) >= 2 && r.top - pad >= br.top - 0.5 && r.bottom + pad <= br.bottom + 0.5;
        btn.click();
        await new Promise((r) => requestAnimationFrame(r));
        const sh = v.querySelector('imp-sheet[open]');
        const sheetHasBreakdown = Boolean(sh && /In Flight/.test(sh.textContent) && /Working/.test(sh.textContent) && /Bottleneck: review queue depth/.test(sh.textContent));
        const expanded = btn.getAttribute('aria-expanded');
        sh.querySelector('[data-kpi-action="filter-items"]').click();
        await new Promise((r) => requestAnimationFrame(r));
        const selAfterFilter = tile.dataset.selected;
        v.querySelector('[data-action="clear-stage-filter"]').click();
        const selAfterClear = tile.dataset.selected ?? null;
        return { focusOk, sheetHasBreakdown, expanded, selAfterFilter, selAfterClear };
      `);
      assert.deepEqual(mobFlow, {
        focusOk: true,
        sheetHasBreakdown: true,
        expanded: 'true',
        selAfterFilter: 'true',
        selAfterClear: null,
      });

      // forced-colors: active clarity at 443x862 (selected, warn diamond, danger square, neutral chevron).
      await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      const fc = await evalJs<Record<string, unknown>>(cdp!, `
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ data: ${JSON.stringify(incidentDash)}, stageFilter: 'queued' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const tiles = [...v.querySelectorAll('[data-band="pipeline"] .fw-stage-tile')];
        const selFill = getComputedStyle(tiles[0], '::after');
        const warnFill = getComputedStyle(tiles[1], '::after');
        const dangerFill = getComputedStyle(tiles[3], '::after');
        const plainFill = getComputedStyle(tiles[4], '::after');
        const selDot = tiles[0].querySelector('.fw-lane-dot');
        const warnDot = tiles[1].querySelector('.fw-lane-dot');
        const dangerDot = tiles[3].querySelector('.fw-lane-dot');
        return {
          maxBorderW: Math.max(...tiles.map((t) => parseFloat(getComputedStyle(t, '::after').borderTopWidth))),
          selBgDiff: selFill.backgroundColor !== plainFill.backgroundColor,
          selFgDiff: getComputedStyle(tiles[0].querySelector('.fw-stage-count')).color !== selFill.backgroundColor,
          selDotDiff: Boolean(selDot && getComputedStyle(selDot).backgroundColor !== selFill.backgroundColor),
          warnBorder: warnFill.borderTopStyle,
          dangerBorder: dangerFill.borderTopStyle,
          warnDiamond: Boolean(warnDot && getComputedStyle(warnDot).transform !== 'none'),
          dangerSquare: Boolean(dangerDot && getComputedStyle(dangerDot).transform === 'none'),
          plainFlagHidden: Boolean(tiles[4].querySelector('.fw-stage-flag')?.hidden),
          chevSeamDiff: getComputedStyle(tiles[1], '::before').backgroundColor !== plainFill.backgroundColor,
        };
      `);
      await saveShot(cdp!, 'fw_pipe_443_forced_colors');
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
      assert.ok((fc['maxBorderW'] as number) <= 2, `forced-colors border <= 2px: ${JSON.stringify(fc)}`);
      assert.equal(fc['selBgDiff'], true, `forced-colors selected bg distinct: ${JSON.stringify(fc)}`);
      assert.equal(fc['selFgDiff'], true, `forced-colors selected fg readable: ${JSON.stringify(fc)}`);
      assert.equal(fc['selDotDiff'], true, `forced-colors selected dot readable: ${JSON.stringify(fc)}`);
      assert.equal(fc['warnBorder'], 'dotted', `forced-colors warn border dotted: ${JSON.stringify(fc)}`);
      assert.equal(fc['dangerBorder'], 'dashed', `forced-colors danger border dashed: ${JSON.stringify(fc)}`);
      assert.equal(fc['warnDiamond'], true);
      assert.equal(fc['dangerSquare'], true);
      assert.equal(fc['plainFlagHidden'], true);
      assert.equal(fc['chevSeamDiff'], true, `forced-colors chevron seam visible: ${JSON.stringify(fc)}`);

      // --imp-density & --imp-text-scale: 1x5, 0px overflow, zero colliding labels/counts.
      for (const [w, h, coarse] of [[443, 862, true], [1440, 900, false]] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: coarse });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: coarse });
        for (const [density, scale] of [[0.85, 1], [1.15, 1.5], [1, 2]] as const) {
          const scRes = await evalJs<{ topSpread: number; docOv: number; scOv: number; bandOv: number; collisions: string[] }>(cdp!, `
            const root = document.documentElement;
            root.style.setProperty('--imp-density', '${density}');
            root.style.setProperty('--imp-text-scale', '${scale}');
            const v = document.querySelector('imp-flywheel-view');
            v.setState({ data: ${JSON.stringify(hugeDash)}, stageFilter: null });
            window.dispatchEvent(new Event('resize'));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const band = v.querySelector('[data-band="pipeline"]');
            const tiles = [...band.querySelectorAll('.fw-stage-tile')];
            const tops = tiles.map((t) => t.getBoundingClientRect().top);
            const collisions = [];
            const boxes = [];
            for (const t of tiles) {
              for (const sel of ['.fw-stage-label', '.fw-stage-count']) {
                const el = t.querySelector(sel);
                boxes.push({ k: t.dataset.stage + sel, r: el.getBoundingClientRect() });
              }
            }
            for (let i = 0; i < boxes.length; i++) {
              for (let j = i + 1; j < boxes.length; j++) {
                const a = boxes[i].r, b = boxes[j].r;
                if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1) {
                  collisions.push(boxes[i].k + 'x' + boxes[j].k);
                }
              }
            }
            const sc = v.querySelector('.fw-scroll');
            const out = {
              topSpread: Math.max(...tops) - Math.min(...tops),
              docOv: Math.max(0, root.scrollWidth - root.clientWidth),
              scOv: Math.max(0, sc.scrollWidth - sc.clientWidth),
              bandOv: Math.max(0, band.scrollWidth - band.clientWidth),
              collisions,
            };
            root.style.removeProperty('--imp-density');
            root.style.removeProperty('--imp-text-scale');
            return out;
          `);
          const stag = `${w}x${h} d=${density} t=${scale}`;
          assert.ok(scRes.topSpread <= 1, `${stag}: stays 1x5`);
          assert.equal(scRes.docOv, 0, `${stag}: 0px doc overflow`);
          assert.equal(scRes.scOv, 0, `${stag}: 0px scroll overflow`);
          assert.equal(scRes.bandOv, 0, `${stag}: 0px band overflow`);
          assert.deepEqual(scRes.collisions, [], `${stag}: zero label/count collisions`);
        }
      }

      // Skeleton-to-live 1x5 height parity & CLS <= 0.01 across 375/443/1440/1680.
      for (const [w, h, coarse] of [[375, 812, true], [443, 862, true], [1440, 900, false], [1680, 1822, false]] as const) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: coarse });
        await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: coarse });
        const parity = await evalJs<{ skelCount: number; skelTopSpread: number; skelH: number; liveH: number; cls: number }>(cdp!, `
          const v = document.querySelector('imp-flywheel-view');
          v.setState({ data: null, loading: true, loadingVisible: true, error: null });
          window.dispatchEvent(new Event('resize'));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const sg = v.querySelector('.fw-skel-band2 .fw-stage-grid');
          const st = [...sg.querySelectorAll('.fw-stage-tile')];
          const tops = st.map((t) => t.getBoundingClientRect().top);
          const skelH = sg.getBoundingClientRect().height;
          window.__fwShifts = [];
          v.setState({ data: ${JSON.stringify(sampleDash)}, health: ${JSON.stringify(baseHealth)}, loading: false, loadingVisible: false });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const liveH = v.querySelector('[data-band="pipeline"] .fw-stage-grid').getBoundingClientRect().height;
          const cls = (window.__fwShifts || [])
            .filter((e) => !e.hadRecentInput && e.sources.some((s) => s.inFw))
            .reduce((a, e) => a + e.value, 0);
          return {
            skelCount: st.length,
            skelTopSpread: Math.max(...tops) - Math.min(...tops),
            skelH: Number(skelH.toFixed(1)),
            liveH: Number(liveH.toFixed(1)),
            cls: Number(cls.toFixed(5)),
          };
        `);
        assert.equal(parity.skelCount, 5, `${w}x${h}: 5 skeleton stages`);
        assert.ok(parity.skelTopSpread <= 1, `${w}x${h}: skeleton 1x5 (spread=${parity.skelTopSpread})`);
        assert.ok(Math.abs(parity.skelH - parity.liveH) <= 2, `${w}x${h}: skeleton/live height parity (${parity.skelH} vs ${parity.liveH})`);
        assert.ok(parity.cls <= 0.01, `${w}x${h}: skeleton->live CLS <= 0.01 (got ${parity.cls})`);
      }

      assert.deepEqual(cdp!.consoleErrors, []);
    } finally {
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
      await evalJs(cdp!, `
        document.documentElement.setAttribute('dir', 'ltr');
        document.documentElement.removeAttribute('data-theme');
        document.documentElement.style.removeProperty('--imp-density');
        document.documentElement.style.removeProperty('--imp-text-scale');
      `);
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      resetNet();
    }
  });
});

