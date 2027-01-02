/**
 * Cross-view headless Chrome CDP layout-density regression suite (task-367).
 *
 * Exercises `clients/web/tests/density_audit.ts` against a real ephemeral Impromptu UI
 * server across all 8 first-party views (`flywheel` incl. Project Health &
 * suite drawer/sheet, `tasks`, `chat`, `agents`, `diff`, `views`, `quota`,
 * `settings`) at 375x812, 443x862, and 1440x900, plus `@imp/components`
 * primitive density, decoupled `::after` / `padding-box` hit targets,
 * proportional `--imp-density` / `data-density` / `--imp-text-scale` scaling,
 * dark/light WCAG AA contrast, unclipped `:focus-visible`, `forced-colors`
 * cleanliness, `0px` horizontal overflow, and `CLS <= 0.01`.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  dsCommit,
  dsEnabledPlugins,
  dsEnsureTables,
  dsSampleSettingsSections,
  dsSeedReply,
  dsSeedTask,
  MODELS_TABLE_SPEC,
  QUOTA_PROFILES_TABLE_SPEC,
} from '../../../../clients/web/tests/direct_store_seed.ts';
import {
  auditFocusVisible,
  auditForcedColorsPaddingBox,
  auditLayoutDensity,
  CLS_OBSERVER_INIT_JS,
  DENSITY_BUDGETS,
  DENSITY_VIEWPORTS,
  resetDensityCls,
  type DensityAuditReport,
  type DensityCdpEval,
  type DensityViewport,
  type RowGroupSpec,
} from '../../../../clients/web/tests/density_audit.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [
  process.env['IMP_BIN'],
  resolve(REPO_ROOT, 'target/debug/imp'),
  resolve(REPO_ROOT, 'target/release/imp'),
].find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;

const SHELL_CHROME = ['#pane-topbar', '#pane-bottombar', '#pane-omnibox', '.imp-wb-omnibox-dock'] as const;
const NOW = Date.now();

const HEALTH_FIXTURE = {
  enabled: true,
  now_ms: NOW,
  current_promoted_rev: 512,
  triage_counts: { pending: 1, fixing: 0, snoozed: 0, dismissed: 0 },
  suites: [
    {
      suite_id: 'runtime-efficiency',
      label: 'Runtime Efficiency',
      kind: 'static',
      gate: 'triage',
      enabled: true,
      configured: true,
      last_run_at_ms: NOW - 7_200_000,
      last_status: 'fail',
      ratchet_ok: true,
      last_promoted_rev: 500,
      last_duration_ms: 48_054,
      schedule_cron: '0 */6 * * *',
      display_status: 'needs_triage',
      freshness: { state: 'stale', label: 'Stale · behind @512', detail: 'Behind @512' },
      counts: { unhandled_errors: 1, unhandled_warnings: 1, above_goal: 1 },
      metrics: [
        { id: 'tok', label: 'Uncached tokens per change', value: 1_200_000, unit: 'tok', direction: 'down', target: 850_000 },
        { id: 'hit', label: 'KV-Cache Hit Rate', value: 88, unit: '%', direction: 'up', target: 95 },
      ],
      open_violations: [
        { fingerprint: 'fp-1', gate_id: 'EFF-01', severity: 'error', summary: 'Landing p90 elevated', path: 'telemetry.db:usage_events' },
      ],
      history: [
        { ts_ms: NOW - 600_000, status: 'fail', ratchet_ok: false, violation_count: 1, duration_ms: 24_700, trigger: 'path_change', promoted_rev: 512 },
      ],
    },
    ...(['arch-semantic', 'verify-fast', 'arch-oss', 'coord-axioms'] as const).map((id, i) => ({
      suite_id: id,
      label: ['Semantic Architecture Rubric', 'Fast Verifier', 'OSS Architecture', 'Coordination Axioms'][i] ?? id,
      kind: i === 0 ? 'semantic' : 'static',
      gate: i === 1 ? 'blocking' : 'triage',
      enabled: true,
      configured: true,
      last_run_at_ms: NOW - (i + 1) * 180_000,
      last_status: 'pass',
      ratchet_ok: true,
      last_promoted_rev: 512,
      last_duration_ms: 26_932,
      schedule_cron: '0 9 * * 1',
      trigger_paths: ['plugins/**'],
      display_status: 'passing',
      freshness: { state: 'current', label: 'Current · @512', detail: 'Checked at @512' },
      counts: { within_limit: 1, at_goal: 4 },
      metrics: [
        { id: 'm1', label: 'Blocking pre-commit hooks', value: 4, unit: 'hooks', direction: 'down', baseline: 5, target: 4 },
        { id: 'm2', label: 'Regressed arch metrics', value: 0, unit: 'metrics', direction: 'down', baseline: 0, target: 0 },
        { id: 'm3', label: 'UI manifest drift', value: 0, unit: 'items', direction: 'down', baseline: 0, target: 0 },
        { id: 'm4', label: 'Cross-plugin imports', value: 0, unit: 'edges', direction: 'down', baseline: 0, target: 0 },
        { id: 'm5', label: 'Doc drift count', value: 0, unit: 'items', direction: 'down', baseline: 0, target: 0 },
      ],
      open_violations: [],
      history: Array.from({ length: 6 }, (_, k) => ({
        ts_ms: NOW - (k + 1) * 300_000,
        status: 'pass',
        ratchet_ok: true,
        violation_count: 0,
        duration_ms: 24_000 + k * 500,
        trigger: k === 0 ? 'manual' : 'path_change',
        promoted_rev: 512,
      })),
    })),
  ],
};

const DIFF_CHANGES_FIXTURE = {
  schema_version: 1,
  providers: [{ id: 'git', schemes: ['git'], display_name: 'Git' }],
  review_providers: [{ id: 'acme', schemes: ['review:acme'], display_name: 'Acme', caps: { list_changes: true, publish_comments: false } }],
  page: {
    schema_version: 1,
    items: Array.from({ length: 6 }, (_, i) => ({
      change_ref: `review:acme:${40 + i}`,
      change_key: `ck-${40 + i}`,
      provider: 'acme',
      title: `Compact operational change ${i + 1}`,
      state: 'pending',
      author: 'Alice',
      latest_rev: '2',
      unresolved_count: i % 3,
      in_attention: i === 0,
      stats: { files: 3 + i, added: 12 + i, deleted: 8 },
      updated_at_ms: NOW - (i + 1) * 120_000,
    })),
  },
};

const mkQuotaPool = (id: string, name: string, remaining: number) => ({
  bucket_key: `slot:${id}`,
  bucket_id: id,
  display_name: name,
  provider: 'alpha',
  pool_kind: 'slot',
  sharing_scope: 'shared_pool',
  updated_ms: NOW - 1000,
  constraints: [{
    id: 'guardrail',
    kind: 'shared_pool_guardrail',
    pool_id: id,
    window_ms: 300_000,
    require_overload: true,
    endpoint_overloaded: false,
    volume_floor_met: true,
    would_trigger: false,
    sample_ts_ms: NOW - 1000,
    axes: [
      { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: +(1 - remaining).toFixed(2) }, pool_total: { origin: 'reported', value: 20 } },
      { axis: 'input_tps', limit_share: 0.25, min_floor: 5000, account_mine: { origin: 'reported', value: Math.round((1 - remaining) * 50_000) }, pool_total: { origin: 'reported', value: 400_000 } },
      { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: Math.round((1 - remaining) * 1000) }, pool_total: { origin: 'reported', value: 12_000 } },
    ],
  }],
  meta: { slotId: id },
});

const QUOTA_SUMMARY_FIXTURE = {
  ok: true,
  default_model: 'alpha:m1',
  quota_profiles: [
    mkQuotaPool('m1', 'Pool One', 0.8),
    mkQuotaPool('m2', 'Pool Two', 0.58),
    mkQuotaPool('m3', 'Pool Three', 0.88),
    mkQuotaPool('m4', 'Pool Four', 0.35),
  ],
};

const MODELS_CATALOG_FIXTURE = {
  default_model: 'alpha:m1',
  models: [1, 2, 3, 4].map((i) => ({
    id: `alpha:m${i}`,
    display_name: `Alpha ${i}`,
    provider: 'alpha',
    bucket_id: `m${i}`,
    available: true,
    status: 'live',
    is_default: i === 1,
  })),
};

interface ViewBaseline {
  readonly name: string;
  readonly path: string;
  readonly scope: string;
  readonly scroller: string;
  readonly ready: string;
  readonly extraChrome?: readonly string[] | undefined;
  readonly minRatio?: Partial<Record<DensityViewport['name'], number>> | undefined;
  readonly clsMode?: Partial<Record<DensityViewport['name'], 'total' | 'sinceReset'>> | undefined;
  readonly excludeHitSelector?: string | undefined;
  readonly badgeSelector?: string | undefined;
  readonly rows: (vp: DensityViewport) => readonly RowGroupSpec[];
}

// Monotonic per-view baselines. All 6 operational list/table views (Flywheel,
// Tasks, Agents, Diff, Views, Quota) and @imp/components primitives enforce
// the strict canonical 40px desktop / 56px mobile / 0.65-0.75 ratio ceilings
// with zero minRatio, clsMode, or excludeHitSelector overrides. Only authored
// chat prose and multi-control settings form rows keep higher monotonic caps.
const BRIEF_FIXTURE = {
  ok: true,
  schema_version: 1,
  store_id: 'default',
  viewer_principal: 'human:owner',
  now_ms: NOW,
  head_seq: 20,
  state_version: 1,
  watermark: { first_visit: false, caught_up_at_ms: NOW - 3_600_000, caught_up_seq: 10, since_ms: NOW - 3_600_000, since_seq: 10, can_undo: false },
  plugins: { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true },
  decide_count: 6,
  decide_truncated: false,
  snoozed_count: 0,
  dismissed_count: 0,
  next_expiry_ms: null,
  decide: Array.from({ length: 6 }, (_, i) => ({
    id: `decision:task:ld-${i + 1}`,
    revision: `r1:000000000000000${i + 1}`,
    kind: (['approval', 'decision', 'blocked', 'review', 'triage', 'decision'] as const)[i]!,
    source: 'tasks',
    priority: 1,
    blocks_count: i === 0 ? 2 : 0,
    since_ms: NOW - (i + 1) * 600_000,
    age_ms: (i + 1) * 600_000,
    title: `Brief decision item ${i + 1}`,
    summary: `Concise context for item ${i + 1}`,
    route: `/?view=tasks&task=ld-${i + 1}`,
    links: { task_id: `ld-${i + 1}` },
    actions: [
      { id: 'approve', label: 'Approve', door: i === 0 ? 'one_way' : 'two_way', method: 'POST', path: `/api/tasks/ld-${i + 1}/decide`, body: { choice: 'yes' }, primary: true },
      { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
      { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
    ],
    detail: {},
  })),
  know: { shipped_count: 1, shipped: [{ id: 'shipped:task:s-1', kind: 'task', title: 'Shipped item 1', count: 1, latest_at_ms: NOW - 300_000, route: '/?view=tasks&task=s-1', items: [{ id: 's-1', kind: 'task', title: 'Shipped item 1', at_ms: NOW - 300_000, route: '/?view=tasks&task=s-1' }] }], heads_up: [], staged: [] },
  in_motion: { counts: { active: 3, running: 2, in_review: 1, queued: 0, approved: 0, blocked: 0, agents_working: 2, agents_online: 6 }, goals: [], health: { status: 'healthy', total: 4, passing: 4, warning: 0, failing: 0, pending: 0 }, quota: null, links: [{ view: 'tasks', label: 'Tasks', href: '/?view=tasks' }] },
};

const VIEW_BASELINES: readonly ViewBaseline[] = [
  {
    name: 'flywheel',
    path: '/?view=flywheel&window=6h',
    scope: '#flywheel',
    scroller: '#flywheel .fw-scroll',
    ready: '#flywheel .fw-suite-row',
    badgeSelector: 'imp-badge:not([size="lg"]), .fw-suite-badge, .fw-chip',
    rows: (vp) => [{
      label: 'suite',
      selector: '#flywheel .fw-suite-row',
      maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
      minAboveFold: vp.mobile ? 1 : 5,
    }],
  },
  {
    name: 'tasks',
    path: '/?view=tasks&tab=pipeline',
    scope: '#pane-tasks',
    scroller: '#pane-tasks .imp-tasks-scroll',
    ready: '#pane-tasks .tp-item-row[data-task-id]',
    rows: (vp) => [{
      label: 'item',
      selector: '#pane-tasks .tp-item-row[data-task-id]',
      maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
      minAboveFold: 6,
    }],
  },
  {
    name: 'tasks-explore',
    path: '/?view=tasks&tab=explore',
    scope: '#pane-tasks',
    scroller: '#pane-tasks .imp-tasks-scroll',
    ready: '#pane-tasks .imp-tasks-ws-head',
    rows: (vp) => [{
      label: 'territory',
      selector: '#pane-tasks .imp-tasks-ws-head',
      maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
      minAboveFold: 5,
    }],
  },
  {
    name: 'chat',
    path: '/',
    scope: '#pane-chat',
    scroller: '#pane-chat imp-feed imp-scroll',
    ready: '#pane-chat article[data-message-id]',
    rows: (vp) => [{
      label: 'message',
      selector: '#pane-chat article[data-message-id]',
      maxHeightPx: vp.mobile ? 96 : 68,
      minAboveFold: 5,
    }],
  },
  {
    name: 'brief',
    path: '/?view=brief',
    scope: '[data-widget="swarm.brief"]',
    scroller: '[data-widget="swarm.brief"] [data-part="scroll"]',
    ready: '[data-widget="swarm.brief"] :is([data-part="waiting-list"], [data-part="attention-list"]) .sb-row',
    rows: (vp) => [{
      label: 'brief-item',
      selector: '[data-widget="swarm.brief"] :is([data-part="waiting-list"], [data-part="attention-list"]) .sb-row',
      maxHeightPx: vp.mobile ? 240 : 190,
      minAboveFold: vp.mobile ? 3 : 4,
      checkHitOverlap: true,
    }],
  },
  {
    name: 'agents',
    path: '/?view=agents',
    scope: '#pane-agents',
    scroller: '#pane-agents imp-list.swarm-agents-list',
    ready: '#pane-agents .swarm-agent-row',
    rows: (vp) => [{
      label: 'agent',
      selector: '#pane-agents .swarm-agent-row',
      maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
      minAboveFold: 6,
    }],
  },
  {
    name: 'diff',
    path: '/?view=diff',
    scope: 'imp-diff-page',
    scroller: 'imp-diff-page .df-picker-scroll',
    ready: 'imp-diff-page .df-picker-row',
    rows: (vp) => [{
      label: 'picker',
      selector: 'imp-diff-page .df-picker-row',
      maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
      minAboveFold: 6,
    }],
  },
  {
    name: 'views',
    path: '/?view=views',
    scope: '[data-widget="views.catalog"]',
    scroller: '.vw-scroll',
    ready: '.vw-row',
    extraChrome: ['.vw-header'],
    rows: (vp) => [{
      label: 'catalog-row',
      selector: '.vw-row',
      maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
      minAboveFold: vp.name === 'm375' ? 8 : (vp.mobile ? 9 : 12),
      checkHitOverlap: true,
    }],
  },
  {
    name: 'quota',
    path: '/?view=quota',
    scope: '#pane-quota',
    scroller: '#pane-quota imp-models-quota-view',
    ready: '#pane-quota [data-part="slot-card"]',
    rows: (vp) => [
      {
        label: 'slot-card',
        selector: '#pane-quota [data-part="slot-card"]',
        maxHeightPx: vp.mobile ? 220 : 200,
        minAboveFold: vp.mobile ? 2 : 4,
      },
      {
        label: 'slot-metric-row',
        selector: '#pane-quota [data-part="slot-metric-row"]',
        maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
        minAboveFold: 5,
      },
    ],
  },
  {
    name: 'settings',
    path: '/?view=settings',
    scope: '#settings',
    scroller: '#settings .imp-wb-settings',
    ready: '#settings [data-disc-key="cat:appearance"]',
    rows: (vp) => [{
      label: 'disclosure-row',
      selector: '#settings .imp-wb-disc-btn',
      maxHeightPx: vp.mobile ? 48 : DENSITY_BUDGETS.desktopRowMaxPx,
      minAboveFold: 5,
    }],
  },
];

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

interface CdpSession extends DensityCdpEval {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(url: string): Promise<CdpSession> {
  const ws = new WebSocket(url);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', rej, { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (p) { if (m.error) p.rej(new Error(m.error.message ?? 'CDP error')); else p.res(m.result ?? {}); }
    } else if (m.method) {
      for (const fn of subs.get(m.method) ?? []) fn(m.params ?? {});
    }
  });
  const send = (method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
    new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    });
  return {
    send,
    async eval<T>(expression: string): Promise<T> {
      const out = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
      return (out['result'] as { value?: T } | undefined)?.value as T;
    },
    on: (method, fn) => { subs.set(method, [...(subs.get(method) ?? []), fn]); },
    close: () => { try { ws.close(); } catch { /* noop */ } },
  };
}

function formatViolations(rep: DensityAuditReport): string {
  return rep.violations.map((v) => `${v.message}${v.detail ? ` [${v.detail}]` : ''}`).join('\n  ');
}

function formatReceipt(rep: DensityAuditReport): string {
  const s = rep.snapshot;
  const rows = s.rowGroups.map((g) => `${g.label}:${g.measured}/${g.totalVisible}(af=${g.aboveFold},h=${g.minHeight}..${g.maxHeight})`).join(',');
  return `${rep.name} ratio=${s.contentRatio.toFixed(3)} ov=${s.docOverflowPx}/${s.scrollerOverflowPx} cls=${s.clsTotal}/${s.clsSinceReset} fs=${s.minFontSizePx} aa=${s.minContrastRatio} hit=${s.hitTargetsChecked}(dec=${s.decoupledHitTargets}) ${rows}`;
}

describe('cross-view layout density CDP audit (task-367)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: CdpSession;
  let browserCdp: CdpSession | null = null;
  const errors: string[] = [];
  const mockedHits = new Map<string, number>();

  const waitFor = async (expr: string, label: string, ms = 10_000): Promise<void> => {
    const ok = await cdp.eval<boolean>(`(async () => {
      const end = Date.now() + ${ms};
      while (Date.now() < end) { if (${expr}) return true; await new Promise((r) => setTimeout(r, 30)); }
      return false;
    })()`);
    if (!ok) {
      const diag = await cdp.eval<string>(`(() => JSON.stringify({
        readyState: document.readyState,
        url: location.pathname + location.search,
        text: (document.querySelector('#flywheel, main, #shell')?.textContent ?? '').replace(/\\s+/g, ' ').trim().slice(0, 180),
      }))()`).catch(() => 'unavailable');
      const hits = [...mockedHits.entries()].map(([k, v]) => `${k}=${v}`).join(', ') || 'none';
      const errs = errors.slice(-5).join(' | ') || 'none';
      assert.fail(`timed out waiting for: ${label} (diag=${diag}; mocked=${hits}; errors=${errs})`);
    }
  };

  const setVp = async (vp: DensityViewport): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', {
      enabled: vp.mobile, ...(vp.mobile ? { maxTouchPoints: 5 } : {}),
    });
  };

  const seedSampleSettings = async (label: string): Promise<void> => {
    await waitFor(`Boolean(window.__impWorkbench?.settingsSnapshot)`, label);
    await cdp.eval(`(async () => {
      const { effect } = await import('@imp/core/reactive.js');
      const secs = ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark' }))};
      const sig = window.__impWorkbench.settingsSnapshot;
      window.__ldSettingsStop?.();
      window.__ldSettingsStop = effect(() => {
        const s = sig.value;
        if (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) {
          sig.value = { ...s, sections: secs };
        }
      });
    })()`);
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    assert.ok(IMP_BIN, 'IMP_BIN required when IMP_REQUIRE_CDP=1');
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ld-s-'));
    const uiDir = join(srvTmp, 'xdg', 'impromptu', 'ui');
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    mkdirSync(join(uiDir, 'notes'), { recursive: true });
    writeFileSync(join(uiDir, 'notes', 'brief.md'), '## Brief\n');
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(
      cfg,
      `[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n\n[plugins.flywheel]\nenabled = true\n\n[plugins.views]\nenabled = true\nui_dir = ${JSON.stringify(uiDir)}\n`,
      { mode: 0o600 },
    );
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
      IMP_NO_DISCOVER_SYNC: '1',
    });
    let log = '';
    srv = spawn(
      IMP_BIN,
      ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
      { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

    const seedAreas = ['views', 'workbench', 'tasks', 'swarm', 'flywheel', 'diff'] as const;
    for (let i = 1; i <= 6; i++) {
      await dsSeedReply(baseUrl, { body: `Status update message ${i}`, channel: 'main' });
      await dsSeedTask(baseUrl, {
        title: `Operational task item ${i}`,
        status: i <= 3 ? 'in_progress' : 'todo',
        priority: 1,
        tags: [`area:${seedAreas[i - 1]!}`],
      });
    }
    await dsCommit(
      baseUrl,
      ['alpha', 'beta', 'gamma', 'delta', 'epsilon', 'zeta'].map((n, i) => ({
        PutNode: {
          id: `agent:${n}`,
          tags: ['actor', 'agent', i === 0 ? 'role:lead' : 'role:worker'],
          body: {
            name: n,
            spec: { role: i === 0 ? 'lead' : 'worker', model: 'alpha:m1' },
            meta: { status: i < 2 ? 'working' : 'idle', heartbeat_ms: NOW - i * 5000 },
          },
        },
      })),
    );
    // Seed Direct-Store Flywheel health snapshots, Brief inbox/decision items, and Quota/Models tables.
    // `state:store:*` is reserved for the `store` principal (rejected over HTTP for human callers).
    {
      const { DatabaseSync } = await import('node:sqlite');
      const db = new DatabaseSync(join(srvTmp, 'data', 'store.db'));
      try {
        db.exec('PRAGMA busy_timeout = 5000;');
        db.prepare(
          'INSERT OR REPLACE INTO nodes (id, tags, owner, body, version, updated_at, deleted) VALUES (?, ?, ?, ?, 1, ?, 0)',
        ).run(
          'state:store:flywheel.promote_train.state',
          '["state"]',
          'store',
          JSON.stringify({ last_promoted_rev: HEALTH_FIXTURE.current_promoted_rev, paused: false }),
          NOW,
        );
        db.prepare(
          'INSERT OR IGNORE INTO node_tag_index (tag, node_id, source, created_at) VALUES (?, ?, ?, ?)',
        ).run('state', 'state:store:flywheel.promote_train.state', 'store', NOW);
      } finally {
        db.close();
      }
    }
    await dsCommit(baseUrl, [
      ...HEALTH_FIXTURE.suites.map((s) => ({
        PutNode: {
          id: `flywheel_health_snapshot:${s.suite_id}`,
          tags: ['flywheel_health_snapshot'],
          body: s,
        },
      })),
      ...Array.from({ length: 6 }, (_, i) => ({
        PutNode: {
          id: `inbox:ld-${i + 1}`,
          tags: ['inbox', 'status:pending', 'waiting:human:owner'],
          body: {
            kind: 'decision',
            title: `Brief decision item ${i + 1}`,
            summary: `Concise context for item ${i + 1}`,
            priority: 1,
            created_at: NOW - (i + 1) * 600_000,
            options: ['Approve', 'Defer'],
          },
        },
      })),
    ]);
    for (let i = 1; i <= 6; i++) {
      await dsSeedTask(baseUrl, {
        title: `Brief decision item ${i}`,
        summary: `Concise context for item ${i}`,
        status: 'blocked',
        priority: 1,
        blocked_kind: 'decision',
        blocked_reason: `Concise context for item ${i}`,
        tags: ['waiting:human:owner', 'origin:user_chat', `area:${seedAreas[i - 1]!}`],
        created_by: 'human:owner',
        extraBody: {
          source: 'user_chat',
          channel: 'main',
          decision: {
            kind: 'choice',
            question: `Approve item ${i}?`,
            options: ['Approve', 'Defer'],
            resume_status: 'in_progress',
          },
        },
      });
    }
    await dsEnsureTables(baseUrl, [MODELS_TABLE_SPEC, QUOTA_PROFILES_TABLE_SPEC]);
    await dsCommit(baseUrl, [
      ...MODELS_CATALOG_FIXTURE.models.map((m) => ({
        TablePut: {
          table: 'models',
          pk: { Text: m.id },
          values: {
            id: { Text: m.id },
            provider: { Text: m.provider },
            tier: { Text: 'standard' },
            display_name: { Text: m.display_name },
            status: { Text: m.status },
            available: { Bool: m.available },
            bucket_id: { Text: m.bucket_id },
            sharing_scope: { Text: 'shared_pool' },
            no_limit: { Bool: false },
            meta: { Json: { is_default: m.is_default } },
          },
        },
      })),
      ...QUOTA_SUMMARY_FIXTURE.quota_profiles.map((p) => ({
        TablePut: {
          table: 'quota_profiles',
          pk: { Text: p.bucket_key },
          values: {
            bucket_key: { Text: p.bucket_key },
            provider: { Text: p.provider },
            bucket_id: { Text: p.bucket_id },
            display_name: { Text: p.display_name },
            pool_kind: { Text: p.pool_kind },
            sharing_scope: { Text: p.sharing_scope },
            stale_after_ms: { Int: 600_000 },
            updated_ms: { Int: p.updated_ms },
            errors_429_tracked: { Bool: false },
            constraints: { Json: p.constraints },
            meta: { Json: p.meta },
          },
        },
      })),
    ]);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ld-c-'));
    chr = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'],
      { stdio: 'ignore' },
    );
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(wsUrl, 'Chrome DevTools WS URL missing');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    // Avoid Chromium's SW clients.claim() vs browser-target Fetch.enable race across rapid back-to-back reloads.
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: CLS_OBSERVER_INIT_JS });
    // Attach Fetch interception at the browser target so SharedWorker-coalesced GETs (sse_worker.js)
    // and single-RTT `/api/boot` active_seed payloads (flywheel, quota, models) are mocked too.
    const ver = (await (await fetch(`http://127.0.0.1:${cPort}/json/version`)).json()) as { webSocketDebuggerUrl?: string };
    browserCdp = ver.webSocketDebuggerUrl ? await openCdp(ver.webSocketDebuggerUrl) : null;
    const fetchCdp = browserCdp ?? cdp;
    const BOOT_SEED_FIXTURES: Record<string, unknown> = {
      flywheel: HEALTH_FIXTURE,
      quota: QUOTA_SUMMARY_FIXTURE,
      models: MODELS_CATALOG_FIXTURE,
    };
    const recordMockHit = (key: string): void => {
      mockedHits.set(key, (mockedHits.get(key) ?? 0) + 1);
    };
    await fetchCdp.send('Fetch.enable', {
      patterns: [
        { urlPattern: '*/api/boot*' },
        { urlPattern: '*/api/flywheel/health*' },
        { urlPattern: '*/api/diff/changes*' },
        { urlPattern: '*/api/quota/summary*' },
        { urlPattern: '*/api/models/catalog*' },
        { urlPattern: '*/api/brief*' },
      ],
    });
    fetchCdp.on('Fetch.requestPaused', (p) => {
      const requestId = String(p['requestId']);
      const req = p['request'] as { url: string; method: string; headers?: Record<string, string> };
      const u = new URL(req.url);
      if (req.method === 'GET' && u.pathname === '/api/boot') {
        const view = (u.searchParams.get('view') ?? '').trim().toLowerCase();
        const seedFixture = Object.hasOwn(BOOT_SEED_FIXTURES, view) ? BOOT_SEED_FIXTURES[view] : undefined;
        if (seedFixture !== undefined) {
          void (async () => {
            try {
              const res = await fetch(req.url, { headers: { accept: 'application/json' } });
              if (!res.ok) {
                await fetchCdp.send('Fetch.continueRequest', { requestId });
                return;
              }
              const data = (await res.json()) as Record<string, unknown>;
              const seed = data['active_seed'];
              if (seed && typeof seed === 'object' && !Array.isArray(seed)) {
                const seedObj = seed as Record<string, unknown>;
                if (seedObj['view'] === view) seedObj[view] = seedFixture;
              }
              const responseHeaders: Array<{ name: string; value: string }> = [
                { name: 'content-type', value: 'application/json' },
                { name: 'cache-control', value: 'no-store' },
              ];
              const etag = res.headers.get('etag');
              if (etag) responseHeaders.push({ name: 'etag', value: etag });
              recordMockHit(`/api/boot?view=${view}`);
              await fetchCdp.send('Fetch.fulfillRequest', {
                requestId,
                responseCode: res.status,
                responseHeaders,
                body: Buffer.from(JSON.stringify(data)).toString('base64'),
              });
            } catch {
              await fetchCdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
            }
          })().catch(() => {});
          return;
        }
        void fetchCdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
        return;
      }
      let body: unknown = null;
      if (req.method === 'GET' && u.pathname === '/api/flywheel/health') {
        body = u.searchParams.get('detail') === 'full' ? { ...HEALTH_FIXTURE, detail_full: true } : HEALTH_FIXTURE;
      }
      else if (req.method === 'GET' && u.pathname === '/api/diff/changes') body = DIFF_CHANGES_FIXTURE;
      else if (req.method === 'GET' && u.pathname === '/api/quota/summary') body = QUOTA_SUMMARY_FIXTURE;
      else if (req.method === 'GET' && u.pathname === '/api/models/catalog') body = MODELS_CATALOG_FIXTURE;
      else if (req.method === 'GET' && u.pathname === '/api/brief') body = BRIEF_FIXTURE;
      if (body !== null) {
        recordMockHit(u.pathname);
        void fetchCdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 200,
          responseHeaders: [
            { name: 'content-type', value: 'application/json' },
            { name: 'cache-control', value: 'no-store' },
          ],
          body: Buffer.from(JSON.stringify(body)).toString('base64'),
        }).catch(() => {});
      } else {
        void fetchCdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
      }
    });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`);
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 400) errors.push(`http ${r.status}: ${r.url}`);
    });
  });

  after(async () => {
    browserCdp?.close();
    cdp?.close();
    for (const proc of [chr, srv]) {
      if (proc && proc.exitCode === null) {
        proc.kill('SIGTERM');
        await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
        if (proc.exitCode === null) {
          proc.kill('SIGKILL');
          await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1000))]);
        }
      }
    }
    for (const dir of [chrTmp, srvTmp]) {
      if (dir) rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    }
  });

  it('audits all 8 first-party views at 375x812, 443x862, and 1440x900 (dark + light AA)', async () => {
    const failures: string[] = [];
    const receipts: string[] = [];
    const enabled = await dsEnabledPlugins(baseUrl);
    for (const v of VIEW_BASELINES) {
      if ((v.name === 'diff' || v.name === 'views') && !enabled.has(v.name)) continue;
      for (const vp of DENSITY_VIEWPORTS) {
        await setVp(vp);
        await cdp.send('Page.navigate', { url: `${baseUrl}${v.path}` });
        if (v.name === 'settings') await seedSampleSettings(`settings-snap@${vp.name}`);
        await waitFor(`Boolean(document.querySelector(${JSON.stringify(v.ready)}))`, `${v.name}@${vp.name}`);
        await cdp.eval('new Promise((r) => setTimeout(r, 180))');
        await resetDensityCls(cdp);
        await cdp.eval('new Promise((r) => setTimeout(r, 150))');
        const rep = await auditLayoutDensity(cdp, {
          name: `${v.name}@${vp.name}`,
          mobile: vp.mobile,
          scopeSelector: v.scope,
          scrollerSelector: v.scroller,
          chromeSelectors: [...SHELL_CHROME, ...(v.extraChrome ?? [])],
          minContentRatio: v.minRatio?.[vp.name],
          clsMode: v.clsMode?.[vp.name] ?? 'total',
          excludeHitSelector: v.excludeHitSelector,
          badgeSelector: v.badgeSelector,
          rowGroups: v.rows(vp),
        });
        receipts.push(formatReceipt(rep));
        if (!rep.ok) failures.push(formatViolations(rep));
        if (vp.mobile && v.name === 'diff') {
          const clippedBadges = await cdp.eval<number>(`(() => {
            let bad = 0;
            for (const b of document.querySelectorAll('imp-diff-page .df-picker-row-top > imp-badge')) {
              const br = b.getBoundingClientRect();
              const pr = b.parentElement.getBoundingClientRect();
              if (br.top < pr.top - 0.5 || br.bottom > pr.bottom + 0.5) bad++;
            }
            return bad;
          })()`);
          if (clippedBadges > 0) failures.push(`diff@${vp.name}: ${clippedBadges} picker badge(s) vertically clipped`);
        }
        if (vp.name === 'm443') {
          await cdp.eval(`(async () => {
            document.documentElement.dataset.scheme = 'light';
            document.documentElement.style.colorScheme = 'light';
            await new Promise((r) => requestAnimationFrame(r));
          })()`);
          const light = await auditLayoutDensity(cdp, {
            name: `${v.name}@m443-light`,
            mobile: true,
            scopeSelector: v.scope,
            scrollerSelector: v.scroller,
            chromeSelectors: [...SHELL_CHROME, ...(v.extraChrome ?? [])],
            checkHitTargets: false,
            clsMode: 'none',
          });
          if (!light.ok) failures.push(formatViolations(light));
        }
        if (v.name === 'settings') {
          await cdp.eval(`(async () => {
            document.documentElement.dataset.scheme = 'dark';
            document.documentElement.style.colorScheme = 'dark';
            const secs = ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark' }))};
            for (let i = 0; i < 60; i++) {
              const s = window.__impWorkbench?.settingsSnapshot.peek();
              if (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) {
                window.__impWorkbench.settingsSnapshot.value = { ...s, sections: secs };
              }
              for (const k of ['cat:appearance', 'sec:ui']) {
                document.querySelector('#settings [data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
              }
              if (document.querySelector('#settings .imp-wb-setting-row')) break;
              await new Promise((r) => setTimeout(r, 40));
            }
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          })()`);
          const exp = await auditLayoutDensity(cdp, {
            name: `settings-expanded@${vp.name}`,
            mobile: vp.mobile,
            scopeSelector: v.scope,
            scrollerSelector: v.scroller,
            chromeSelectors: [...SHELL_CHROME],
            clsMode: 'none',
            rowGroups: [{
              label: 'setting-row',
              selector: '#settings .imp-wb-setting-row',
              maxHeightPx: vp.name === 'm375' ? 270 : (vp.mobile ? 235 : 105),
              // Two collapsed 44px L1 rows (Versions & Updates, Providers) precede Appearance at scrollTop = 0.
              minAboveFold: vp.name === 'm375' ? 3 : (vp.mobile ? 4 : 8),
            }],
          });
          receipts.push(formatReceipt(exp));
          if (!exp.ok) failures.push(formatViolations(exp));
        }
      }
    }
    console.log('DENSITY_AUDIT_RECEIPTS:\n' + receipts.join('\n'));
    assert.deepEqual(failures, [], `density violations:\n  ${failures.join('\n  ')}`);
    assert.deepEqual(errors, [], `runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('enforces strict Flywheel Project Health, suite sheet/drawer, :focus-visible, and forced-colors budgets', async () => {
    const failures: string[] = [];
    for (const vp of DENSITY_VIEWPORTS) {
      await setVp(vp);
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(`Boolean(document.querySelector('#flywheel .fw-suite-row'))`, `flywheel@${vp.name}`);
      await cdp.eval('new Promise((r) => setTimeout(r, 150))');

      if (vp.mobile) {
        const collapsedCount = await cdp.eval<number>(`
          [...document.querySelectorAll('#flywheel .fw-suite-row')].filter((e) => e.getBoundingClientRect().height > 0).length
        `);
        assert.equal(collapsedCount, 1, `${vp.name}: passing suites must collapse by default on mobile`);
        await cdp.eval(`(async () => {
          const btn = document.querySelector('#flywheel [data-health-action="toggle-passing"], #flywheel .fw-health-card .fw-fold-toggle');
          if (btn && btn.getAttribute('aria-expanded') === 'false') btn.click();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        })()`);
        const expanded = await auditLayoutDensity(cdp, {
          name: `flywheel-expanded@${vp.name}`,
          mobile: true,
          scopeSelector: '#flywheel',
          scrollerSelector: '#flywheel .fw-scroll',
          chromeSelectors: [...SHELL_CHROME],
          badgeSelector: 'imp-badge:not([size="lg"]), .fw-suite-badge, .fw-chip',
          hitOverlapSelectors: ['#flywheel .fw-health-head'],
          rowGroups: [{ label: 'suite', selector: '#flywheel .fw-suite-row', maxHeightPx: DENSITY_BUDGETS.mobileRowMaxPx }],
          clsMode: 'none',
        });
        assert.equal(expanded.snapshot.rowGroups[0]?.totalVisible, 5, `${vp.name}: expected 5 expanded suites`);
        assert.ok(expanded.snapshot.decoupledHitTargets >= 3, `${vp.name}: expected decoupled padding-box hit targets`);
        if (!expanded.ok) failures.push(formatViolations(expanded));

        await cdp.send('Emulation.setEmulatedMedia', { media: 'screen', features: [{ name: 'forced-colors', value: 'active' }] });
        await cdp.eval('new Promise((r) => requestAnimationFrame(r))');
        const fc = await auditForcedColorsPaddingBox(
          cdp,
          '#flywheel',
          '.fw-health-controls > .fw-btn, .fw-suite-row > .fw-row-actions > .fw-btn',
        );
        await cdp.send('Emulation.setEmulatedMedia', { media: 'screen', features: [] });
        assert.ok(fc.length >= 3, `${vp.name}: expected >= 3 mobile health buttons in forced-colors check`);
        for (const bad of fc.filter((s) => !s.ok)) {
          failures.push(`flywheel-fc@${vp.name}: ${bad.selector} ${bad.reason}`);
        }
      }

      const fv = await auditFocusVisible(cdp, [
        '#flywheel .fw-suite-title',
        '#flywheel .fw-suite-row > .fw-row-actions > .fw-btn',
        '#flywheel [data-health-action="run-due"]',
      ]);
      for (const s of fv) {
        if (!s.ok) failures.push(`flywheel-focus@${vp.name}: ${JSON.stringify(s)}`);
      }

      await cdp.eval(`(async () => {
        document.querySelector('imp-flywheel-view').openDrawer({ kind: 'suite', id: 'arch-semantic' }, null, { emit: false });
        await new Promise((r) => setTimeout(r, 300));
      })()`);
      const hostSel = vp.mobile ? '#flywheel imp-sheet[open]' : '#flywheel imp-drawer[open]';
      await waitFor(`Boolean(document.querySelector(${JSON.stringify(`${hostSel} .fw-check-row`)}))`, `fw-drawer@${vp.name}`);
      await resetDensityCls(cdp);
      await cdp.eval('new Promise((r) => setTimeout(r, 120))');
      const checksRep = await auditLayoutDensity(cdp, {
        name: `fw-drawer-checks@${vp.name}`,
        mobile: vp.mobile,
        scopeSelector: hostSel,
        frameSelector: hostSel,
        contentStartSelector: `${hostSel} .fw-drawer-tabpanel`,
        badgeSelector: 'imp-badge:not([size="lg"]), .fw-chip',
        hitOverlapSelectors: [hostSel],
        rowGroups: [{
          label: 'check',
          selector: `${hostSel} .fw-check-row`,
          maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
          minAboveFold: 4,
        }],
        clsMode: 'sinceReset',
      });
      console.log('FW_DRAWER_RECEIPT:', formatReceipt(checksRep));
      if (!checksRep.ok) failures.push(formatViolations(checksRep));

      await cdp.eval(`(async () => {
        document.querySelector(${JSON.stringify(`${hostSel} [data-suite-tab="runs"]`)})?.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const runsRep = await auditLayoutDensity(cdp, {
        name: `fw-drawer-runs@${vp.name}`,
        mobile: vp.mobile,
        scopeSelector: hostSel,
        frameSelector: hostSel,
        contentStartSelector: `${hostSel} .fw-drawer-tabpanel`,
        badgeSelector: 'imp-badge:not([size="lg"]), .fw-chip',
        rowGroups: [{
          label: 'run',
          selector: `${hostSel} .fw-run-row`,
          maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
          minAboveFold: 5,
        }],
        clsMode: 'none',
      });
      console.log('FW_DRAWER_RECEIPT:', formatReceipt(runsRep));
      if (!runsRep.ok) failures.push(formatViolations(runsRep));
    }
    assert.deepEqual(failures, [], `flywheel density violations:\n  ${failures.join('\n  ')}`);
  });

  it('scales proportionally across --imp-density (0.82..1.15), data-density, and --imp-text-scale (0.85..2.0)', async () => {
    const cases = [
      { density: 0.82, textScale: 0.85, attr: 'compact' },
      { density: 0.85, textScale: 1.0, attr: 'compact' },
      { density: 1.0, textScale: 1.0, attr: 'default' },
      { density: 1.15, textScale: 1.0, attr: 'comfortable' },
      { density: 1.15, textScale: 1.5, attr: 'comfortable' },
      { density: 1.0, textScale: 2.0, attr: 'default' },
    ] as const;
    const failures: string[] = [];
    for (const vp of [DENSITY_VIEWPORTS[1]!, DENSITY_VIEWPORTS[2]!]) {
      await setVp(vp);
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=flywheel&window=6h` });
      await waitFor(`Boolean(document.querySelector('#flywheel .fw-suite-row'))`, `scale@${vp.name}`);
      await cdp.eval('new Promise((r) => setTimeout(r, 150))');
      for (const c of cases) {
        await cdp.eval(`(async () => {
          const r = document.documentElement;
          r.style.setProperty('--imp-density', ${JSON.stringify(String(c.density))});
          r.style.setProperty('--imp-text-scale', ${JSON.stringify(String(c.textScale))});
          r.setAttribute('data-density', ${JSON.stringify(c.attr)});
          document.querySelector('#shell')?.measure?.();
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        })()`);
        const rep = await auditLayoutDensity(cdp, {
          name: `scale@${vp.name}(d=${c.density},t=${c.textScale})`,
          mobile: vp.mobile,
          scopeSelector: '#flywheel',
          scrollerSelector: '#flywheel .fw-scroll',
          chromeSelectors: [...SHELL_CHROME],
          badgeSelector: 'imp-badge:not([size="lg"]), .fw-suite-badge, .fw-chip',
          rowGroups: [{
            label: 'suite',
            selector: '#flywheel .fw-suite-row',
            maxHeightPx: vp.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
          }],
          clsMode: 'none',
        });
        if (!rep.ok) failures.push(formatViolations(rep));
      }
    }
    // Compacted plugin views keep unclipped :focus-visible, 0px overflow, and
    // proportional scaling across --imp-density / --imp-text-scale extremes.
    const focusMap: Record<string, readonly string[]> = {
      tasks: ['#pane-tasks .imp-tasks-strip-link', '#pane-tasks .imp-tasks-card-title-btn'],
      agents: ['#pane-agents .swarm-agent-id > a'],
      diff: ['imp-diff-page .df-picker-row'],
      quota: ['#pane-quota [data-part="slot-title-btn"]'],
      settings: ['#settings .imp-wb-disc-btn', '#settings .imp-wb-setting-key'],
      chat: ['#pane-chat button[data-part="avatar-btn"]', '#pane-chat button.imp-message-author'],
    };
    const extremes = [
      { density: 0.82, textScale: 0.85 },
      { density: 1.15, textScale: 1.0 },
      { density: 1.0, textScale: 2.0 },
    ] as const;
    const enabled = await dsEnabledPlugins(baseUrl);
    for (const vp of [DENSITY_VIEWPORTS[1]!, DENSITY_VIEWPORTS[2]!]) {
      await setVp(vp);
      for (const name of ['tasks', 'agents', 'diff', 'quota', 'settings', 'chat'] as const) {
        if (name === 'diff' && !enabled.has('diff')) continue;
        const v = VIEW_BASELINES.find((b) => b.name === name)!;
        await cdp.send('Page.navigate', { url: `${baseUrl}${v.path}` });
        if (name === 'settings') await seedSampleSettings(`scale-settings-snap@${vp.name}`);
        await waitFor(`Boolean(document.querySelector(${JSON.stringify(v.ready)}))`, `scale-${name}@${vp.name}`);
        if (name === 'settings') {
          // Wait out any async fetchFullSettings() replacing the IDB-cached empty snapshot,
          // then ensure sample sections stay populated while expanding Appearance -> UI.
          await cdp.eval(`(async () => {
            const secs = ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark' }))};
            await new Promise((r) => setTimeout(r, 150));
            for (let i = 0; i < 60; i++) {
              const s = window.__impWorkbench?.settingsSnapshot.peek();
              if (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) {
                window.__impWorkbench.settingsSnapshot.value = { ...s, sections: secs };
              }
              for (const k of ['cat:appearance', 'sec:ui']) {
                document.querySelector('#settings [data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
              }
              if (document.querySelector('#settings .imp-wb-setting-row')) break;
              await new Promise((r) => setTimeout(r, 40));
            }
          })()`);
          await waitFor(`Boolean(document.querySelector('#settings .imp-wb-setting-row'))`, `scale-settings-row@${vp.name}`);
        }
        await cdp.eval('new Promise((r) => setTimeout(r, 120))');
        const fv = await auditFocusVisible(cdp, focusMap[name] ?? []);
        for (const s of fv) {
          if (!s.ok) failures.push(`${name}-focus@${vp.name}: ${JSON.stringify(s)}`);
        }
        for (const c of extremes) {
          await cdp.eval(`(async () => {
            const r = document.documentElement;
            r.style.setProperty('--imp-density', ${JSON.stringify(String(c.density))});
            r.style.setProperty('--imp-text-scale', ${JSON.stringify(String(c.textScale))});
            document.querySelector('#shell')?.measure?.();
            await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          })()`);
          // Tasks/settings intentionally wrap prose instead of truncating at high text scale
          // (and settings logo-row stacks 3 density-stepped controls), so keep row-height caps
          // strict on non-wrapping views while enforcing overflow/hit/font/AA on all 6.
          const wrapsProse = (name === 'settings' && (c.textScale > 1 || (!vp.mobile && c.density > 1)))
            || (name === 'tasks' && c.textScale > 1.5);
          const rep = await auditLayoutDensity(cdp, {
            name: `scale-${name}@${vp.name}(d=${c.density},t=${c.textScale})`,
            mobile: vp.mobile,
            scopeSelector: v.scope,
            scrollerSelector: v.scroller,
            chromeSelectors: [...SHELL_CHROME, ...(v.extraChrome ?? [])],
            rowGroups: [
              ...v.rows(vp).map((g) => ({ label: g.label, selector: g.selector, maxHeightPx: g.maxHeightPx, allowEmpty: g.allowEmpty })),
              ...(name === 'settings' ? [{
                label: 'setting-row',
                selector: '#settings .imp-wb-setting-row',
                maxHeightPx: vp.name === 'm375' ? 270 : (vp.mobile ? 235 : 105),
              }] : []),
            ],
            clsMode: 'none',
          });
          const viols = wrapsProse ? rep.violations.filter((x) => x.code !== 'row_height') : rep.violations;
          if (viols.length > 0) failures.push(formatViolations({ ...rep, violations: viols }));
        }
      }
    }
    assert.deepEqual(failures, [], `scaling density violations:\n  ${failures.join('\n  ')}`);
  });

  it('keeps @imp/components rows/options/badges compact, skips expanded disclosures, and validates ::after hit-slop', async () => {
    const desk = DENSITY_VIEWPORTS[2]!;
    const mob = DENSITY_VIEWPORTS[1]!;
    await setVp(desk);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`Boolean(document.querySelector('#pane-chat article[data-message-id]'))`, 'chat for primitives');

    await cdp.eval(`(async () => {
      const { attachRowDisclosure } = await import('@imp/components/row_helpers.js');
      const ac = new AbortController();
      const box = document.createElement('div');
      box.id = 'ld-prim-box';
      box.style.cssText = 'position:fixed;inset:0;z-index:9999;background:var(--imp-surface-2);color:var(--imp-fg);padding:8px;width:420px;height:400px;';

      const r1 = document.createElement('imp-row');
      r1.className = 'ld-row';
      r1.title = 'Single line row';
      r1.setAttribute('interactive', '');

      const r2 = document.createElement('imp-row');
      r2.className = 'ld-row';
      r2.title = 'Collapsed disclosure row';
      const d2 = attachRowDisclosure(r2, { doc: document, signal: ac.signal, onToggle: () => {} });
      d2.body.textContent = 'Hidden detail line 1';
      d2.sync({ label: 'Collapsed', expandable: true, expanded: false, href: '/?view=tasks' });

      const r3 = document.createElement('imp-row');
      r3.className = 'ld-row';
      r3.title = 'Expanded disclosure row';
      const d3 = attachRowDisclosure(r3, { doc: document, signal: ac.signal, onToggle: () => {} });
      d3.body.style.minHeight = '90px';
      d3.body.textContent = 'Expanded detail payload';
      d3.sync({ label: 'Expanded', expandable: true, expanded: true, href: '/?view=tasks' });

      const b1 = document.createElement('imp-badge');
      b1.textContent = 'OK';
      const b2 = document.createElement('imp-badge');
      b2.setAttribute('size', 'sm');
      b2.textContent = 'Pass';

      const om = document.createElement('imp-omnibox');
      const opt = document.createElement('div');
      opt.className = 'imp-omnibox-option ld-opt';
      opt.textContent = 'Open command';

      const sheet = new CSSStyleSheet();
      sheet.replaceSync([
        '.ld-slop-row { display:flex; align-items:center; gap:28px; height:44px; padding-inline:16px; }',
        '.ld-slop-row.is-tight { gap:4px; }',
        '.ld-slop-btn { position:relative; min-inline-size:0; min-block-size:0; inline-size:20px; block-size:20px; padding:0; border:0; font-size:11px; }',
        '.ld-slop-btn::after { content:""; position:absolute; inset:-12px; }',
      ].join('\\n'));
      window.__ldPrevSheets = [...document.adoptedStyleSheets];
      window.__ldAc = ac;
      document.adoptedStyleSheets = [...window.__ldPrevSheets, sheet];
      const okRow = document.createElement('div');
      okRow.className = 'ld-slop-row';
      const mkBtn = (cls, lbl) => { const b = document.createElement('button'); b.type = 'button'; b.className = 'ld-slop-btn ' + cls; b.textContent = lbl; return b; };
      okRow.append(mkBtn('a', 'A'), mkBtn('b', 'B'));
      const badRow = document.createElement('div');
      badRow.id = 'ld-bad-slop';
      badRow.className = 'ld-slop-row is-tight';
      badRow.append(mkBtn('c', 'C'), mkBtn('d', 'D'));

      box.append(r1, r2, r3, b1, b2, om, okRow, badRow);
      document.body.append(box);
      om.append(opt);
      d2.ensureOrder();
      d3.ensureOrder();
      await new Promise((r) => setTimeout(r, 120));
    })()`);

    const deskRep = await auditLayoutDensity(cdp, {
      name: 'primitives@d1440',
      mobile: false,
      scopeSelector: '#ld-prim-box',
      frameSelector: '#ld-prim-box',
      autoDetectPinnedChrome: false,
      rowGroups: [
        { label: 'imp-row', selector: '#ld-prim-box .ld-row', maxHeightPx: DENSITY_BUDGETS.desktopRowMaxPx, minAboveFold: 3 },
        { label: 'omnibox-opt', selector: '#ld-prim-box .ld-opt', maxHeightPx: DENSITY_BUDGETS.desktopRowMaxPx },
      ],
      clsMode: 'none',
    });
    console.log('PRIM_RECEIPT:', formatReceipt(deskRep));
    assert.equal(deskRep.snapshot.rowGroups[0]?.skippedExpanded, 1, 'expanded disclosure row must be skipped');
    assert.equal(deskRep.ok, true, formatViolations(deskRep));

    await setVp(mob);
    await cdp.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    const mobOk = await auditLayoutDensity(cdp, {
      name: 'primitives@m443',
      mobile: true,
      scopeSelector: '#ld-prim-box',
      frameSelector: '#ld-prim-box',
      autoDetectPinnedChrome: false,
      excludeHitSelector: '#ld-bad-slop *, imp-omnibox *',
      rowGroups: [
        { label: 'imp-row', selector: '#ld-prim-box .ld-row', maxHeightPx: DENSITY_BUDGETS.mobileRowMaxPx },
        { label: 'omnibox-opt', selector: '#ld-prim-box .ld-opt', maxHeightPx: DENSITY_BUDGETS.mobileRowMaxPx },
        { label: 'slop-ok', selector: '#ld-prim-box .ld-slop-row:not(.is-tight)', maxHeightPx: DENSITY_BUDGETS.mobileRowMaxPx },
      ],
      clsMode: 'none',
    });
    console.log('PRIM_RECEIPT:', formatReceipt(mobOk));
    assert.ok((mobOk.snapshot.rowGroups[1]?.minHeight ?? 0) >= 44, 'coarse omnibox option must stay >= 44px');
    assert.ok(mobOk.snapshot.decoupledHitTargets >= 2, '::after hit-slop buttons must count as decoupled >= 44x44px');
    assert.equal(mobOk.ok, true, formatViolations(mobOk));

    const mobBad = await auditLayoutDensity(cdp, {
      name: 'primitives-overlap@m443',
      mobile: true,
      scopeSelector: '#ld-bad-slop',
      frameSelector: '#ld-bad-slop',
      autoDetectPinnedChrome: false,
      rowGroups: [{ label: 'slop-bad', selector: '#ld-bad-slop', maxHeightPx: DENSITY_BUDGETS.mobileRowMaxPx }],
      clsMode: 'none',
    });
    assert.equal(mobBad.violations.some((v) => v.code === 'hit_overlap'), true, 'overlapping ::after hit-slop must fail');

    // pseudoRect respects scrollport boundaries (below-the-fold inside overflow:clip pane) and contain:layout clipping.
    await cdp.eval(`(() => {
      const box = document.getElementById('ld-prim-box');
      const pane = document.createElement('div');
      pane.id = 'ld-scroll-pane';
      pane.style.cssText = 'overflow:clip;height:60px;width:200px;';
      const sc = document.createElement('div');
      sc.style.cssText = 'overflow-y:auto;height:60px;padding:120px 16px 20px;';
      const far = document.createElement('button');
      far.type = 'button';
      far.className = 'ld-slop-btn';
      far.textContent = 'F';
      sc.append(far);
      pane.append(sc);
      const cb = document.createElement('div');
      cb.id = 'ld-contain-cb';
      cb.style.cssText = 'contain:layout;overflow:hidden;height:24px;width:120px;padding-inline:16px;';
      const clipped = document.createElement('button');
      clipped.type = 'button';
      clipped.className = 'ld-slop-btn';
      clipped.style.position = 'static';
      clipped.textContent = 'C';
      cb.append(clipped);
      box.append(pane, cb);
    })()`);
    const farRep = await auditLayoutDensity(cdp, {
      name: 'primitives-scroll@m443', mobile: true, scopeSelector: '#ld-scroll-pane',
      frameSelector: '#ld-scroll-pane', autoDetectPinnedChrome: false, clsMode: 'none',
    });
    assert.equal(farRep.snapshot.smallHitTargets.length, 0, `below-fold ::after clipped: ${formatViolations(farRep)}`);
    const cbRep = await auditLayoutDensity(cdp, {
      name: 'primitives-contain@m443', mobile: true, scopeSelector: '#ld-contain-cb',
      frameSelector: '#ld-contain-cb', autoDetectPinnedChrome: false, clsMode: 'none',
    });
    assert.equal(cbRep.violations.some((v) => v.code === 'hit_target'), true, 'contain:layout + overflow:hidden must clip ::after');

    // Shared compact mobile bottom <imp-sheet> handle keeps >= 44px hit box with <= 26px head offset and 0 close overlap.
    const sheetProbe = await cdp.eval<{
      handleW: number; handleH: number; headOffset: number; closeOverlap: boolean; headlessGap: number;
    }>(`(async () => {
      await import('@imp/components/sheet.js');
      const sh = document.createElement('imp-sheet');
      sh.title = 'Compact sheet';
      document.body.append(sh);
      sh.open = true;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sr = sh.getBoundingClientRect();
      const hr = sh.querySelector('.imp-sheet-handle').getBoundingClientRect();
      const hdr = sh.querySelector('.imp-sheet-head').getBoundingClientRect();
      const cr = sh.querySelector('.imp-sheet-close').getBoundingClientRect();
      const closeOverlap = Math.min(hr.right, cr.right) > Math.max(hr.left, cr.left)
        && Math.min(hr.bottom, cr.bottom) > Math.max(hr.top, cr.top);
      sh.open = false;
      sh.remove();
      const bare = document.createElement('imp-sheet');
      bare.dismissible = false;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.textContent = 'First action';
      bare.append(btn);
      document.body.append(bare);
      bare.open = true;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const bhr = bare.querySelector('.imp-sheet-handle').getBoundingClientRect();
      const br = btn.getBoundingClientRect();
      const headlessGap = br.top - bhr.bottom;
      bare.open = false;
      bare.remove();
      return { handleW: hr.width, handleH: hr.height, headOffset: hdr.top - sr.top, closeOverlap, headlessGap };
    })()`);
    assert.ok(sheetProbe.handleW >= 44 && sheetProbe.handleH >= 44, `sheet handle < 44px: ${JSON.stringify(sheetProbe)}`);
    assert.ok(sheetProbe.headOffset <= 26, `sheet head offset > 26px: ${JSON.stringify(sheetProbe)}`);
    assert.equal(sheetProbe.closeOverlap, false, `sheet handle overlaps close: ${JSON.stringify(sheetProbe)}`);
    assert.ok(sheetProbe.headlessGap >= 0, `headless sheet handle overlaps body button: ${JSON.stringify(sheetProbe)}`);

    await cdp.eval(`(() => {
      window.__ldAc?.abort();
      if (window.__ldPrevSheets) document.adoptedStyleSheets = window.__ldPrevSheets;
      delete window.__ldAc;
      delete window.__ldPrevSheets;
      document.getElementById('ld-prim-box')?.remove();
    })()`);
    assert.deepEqual(errors, [], `runtime/HTTP errors: ${errors.join(' | ')}`);
  });
});
