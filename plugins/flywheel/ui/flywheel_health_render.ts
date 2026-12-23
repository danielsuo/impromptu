// plugins/flywheel/ui/flywheel_health_render.ts — Pure synchronous, dirty-gated, keyed DOM
// renderer and plain-English projection helpers for the Flywheel Project Health scorecard.
// Enforced by `verifiers/doctor.sh` (`*_render.ts`): zero network/storage I/O,
// zero raw-HTML wipes, zero timers/frame scheduling, and zero forced sync layout reads.
// Zero cross-plugin imports and 100% OSS-pure (zero hardcoded vendor or internal names).

import { MISSING_VALUE, formatDate, formatDuration, formatNumber } from '@imp/core/format';

export const FLYWHEEL_HEALTH_RUN_STRIP_COUNT = 12;
export const FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE = 25;
const INITIAL_FAIL_FINDINGS = 3;
const INITIAL_WARN_FINDINGS = 2;
const INITIAL_CHECKS_SHOWN = 4;
const MAX_ERROR_PREVIEW_CHARS = 180;
const DEFAULT_STALE_AFTER_MS = 4 * 3_600_000;
const MIN_CRON_STALE_AFTER_MS = 30 * 60_000;
const MAX_CACHED_SUITE_REFS = 64;

export interface FlywheelHealthSeverityCounts {
  readonly error: number;
  readonly warning: number;
  readonly info: number;
}

export interface FlywheelHealthGateSummary {
  readonly gate_id: string;
  readonly total: number;
  readonly error: number;
  readonly warning: number;
  readonly info: number;
}

export interface FlywheelHealthMetric {
  readonly id: string;
  readonly label: string;
  readonly description?: string | null;
  readonly value: number;
  readonly unit: string;
  readonly direction: string;
  readonly baseline: number | null;
  readonly target: number | null;
}

export interface FlywheelHealthViolation {
  readonly id?: string;
  readonly gate_id?: string;
  readonly title?: string;
  readonly summary?: string;
  readonly severity: string;
  readonly fingerprint: string;
  readonly detail?: string | null;
  readonly path?: string | null;
  readonly line?: number | null;
  readonly first_seen_ms?: number | null;
  readonly last_seen_ms?: number | null;
  readonly occurrence?: number | null;
}

export interface FlywheelHealthHistoryPoint {
  readonly ts_ms: number;
  readonly status: string;
  readonly ratchet_ok: boolean;
  readonly violation_count: number;
  readonly duration_ms: number;
  readonly trigger?: string | null;
  readonly revision?: string | null;
  readonly promoted_rev?: number | null;
  readonly error_summary?: string | null;
  readonly severity_counts?: FlywheelHealthSeverityCounts | null;
}

export interface FlywheelHealthSuite {
  readonly suite_id: string;
  readonly label: string;
  readonly description?: string | null;
  readonly kind: string;
  readonly gate: string;
  readonly enabled?: boolean;
  readonly configured?: boolean;
  readonly schedule_cron?: string | null;
  readonly trigger_paths?: readonly string[];
  readonly ratchet_file?: string | null;
  readonly timeout_secs?: number | null;
  readonly last_run_at_ms: number | null;
  readonly last_duration_ms?: number | null;
  readonly last_trigger?: string | null;
  readonly last_revision?: string | null;
  readonly last_promoted_rev?: number | null;
  readonly last_status: string;
  readonly last_error?: string | null;
  readonly ratchet_ok: boolean;
  readonly ratchet_failures?: readonly string[];
  readonly open_triage_count?: number;
  readonly open_violations_count?: number;
  readonly violation_counts?: FlywheelHealthSeverityCounts | null;
  readonly violation_gates?: readonly FlywheelHealthGateSummary[];
  readonly metrics: readonly FlywheelHealthMetric[];
  readonly open_violations: readonly FlywheelHealthViolation[];
  readonly history_count?: number;
  readonly history: readonly FlywheelHealthHistoryPoint[];
}

export interface FlywheelHealthData {
  readonly enabled: boolean;
  readonly detail_full?: boolean;
  readonly now_ms: number;
  readonly ratchet_warn_pct: number;
  readonly current_promoted_rev?: number | null;
  readonly open_triage_count: number;
  readonly suites: readonly FlywheelHealthSuite[];
}

export type HealthEffectiveStatus = 'error' | 'fail' | 'warn' | 'pass' | 'pending';
export type HealthTone = 'ok' | 'warn' | 'danger' | 'info' | 'accent' | 'neutral';
export type HealthMetricState =
  | 'over_limit'
  | 'at_limit'
  | 'near_limit'
  | 'within_limit'
  | 'at_goal'
  | 'unbounded';
export type HealthFreshnessState = 'retired' | 'disabled' | 'never' | 'stale' | 'current' | 'recent';

export interface HealthMetricMeta {
  readonly title: string;
  readonly gate: string | null;
  readonly description: string;
}

export interface ClassifiedHealthMetric {
  readonly metric: FlywheelHealthMetric;
  readonly meta: HealthMetricMeta;
  readonly state: HealthMetricState;
  readonly tone: HealthTone;
  readonly valueText: string;
  readonly statusText: string;
  readonly boundsText: string;
  readonly usedPct: number | null;
  readonly usedPctText: string | null;
  readonly showMeter: boolean;
  readonly warnTickPct: number | null;
  readonly meterLabel: string;
  readonly failureSentence: string | null;
}

export interface HealthFreshness {
  readonly state: HealthFreshnessState;
  readonly label: string;
  readonly tone: HealthTone;
  readonly detail: string;
  readonly revisionText: string;
}

export interface HealthSuiteDescriptor {
  readonly title: string;
  readonly description: string;
  readonly kindLabel: string;
  readonly gateLabel: string;
  readonly gateImpactShort: string;
  readonly gateImpactLong: string;
  readonly blocksLanding: boolean;
  readonly cadenceText: string;
}

export interface ParsedHealthViolation {
  readonly severity: 'error' | 'warning' | 'info';
  readonly severityLabel: string;
  readonly tone: HealthTone;
  readonly ruleText: string;
  readonly summary: string;
  readonly location: string | null;
  readonly detail: string | null;
  readonly firstSeenMs: number | null;
  readonly occurrence: number;
}

export interface HealthOverviewSummary {
  readonly active: readonly FlywheelHealthSuite[];
  readonly attention: readonly FlywheelHealthSuite[];
  readonly passing: readonly FlywheelHealthSuite[];
  readonly pending: readonly FlywheelHealthSuite[];
  readonly inactive: readonly FlywheelHealthSuite[];
  readonly failCount: number;
  readonly errorCount: number;
  readonly blockingFailCount: number;
  readonly warnCount: number;
  readonly passCount: number;
  readonly pendingCount: number;
  readonly retiredCount: number;
  readonly disabledCount: number;
  readonly hasIssue: boolean;
  readonly badgeText: string;
  readonly badgeTone: HealthTone;
  readonly verdictText: string;
  readonly latestRunAtMs: number | null;
  readonly oldestRunAtMs: number | null;
}

export interface HealthSuiteExplanation {
  readonly heading: string;
  readonly body: string;
  readonly tone: HealthTone;
  readonly extraFailures: readonly string[];
  readonly errorPreview: string | null;
  readonly errorFull: string | null;
  readonly hasMoreError: boolean;
}

export interface FlywheelHealthRenderInput {
  readonly card: HTMLElement;
  readonly doc: Document;
  readonly nowMs: number;
  readonly data: FlywheelHealthData | null;
  readonly unavailable: boolean;
  readonly error: string | null;
  readonly runningSuite: string | null;
  readonly detailLoading: boolean;
  readonly fallbackPromotedRev: number | null;
  readonly onRunHealth: ((suiteId?: string, force?: boolean) => void) | null;
  readonly onLoadFullHealth: (() => void) | null;
}

interface CatalogEntry {
  readonly title: string;
  readonly desc: string;
}

const SUITE_CATALOG: Readonly<Record<string, { readonly title?: string; readonly desc: string }>> = {
  'arch-oss': {
    title: 'OSS Architecture',
    desc: 'Checks open-source crate boundaries, plugin manifests, shared schemas, file-size limits, and doc sync against ratchet ceilings.',
  },
  arch: {
    title: 'OSS Architecture',
    desc: 'Checks open-source crate boundaries, plugin manifests, shared schemas, file-size limits, and doc sync against ratchet ceilings.',
  },
  'arch-static': {
    desc: 'Checks open-source crate boundaries, plugin manifests, shared schemas, file-size limits, and doc sync against ratchet ceilings.',
  },
  'arch-semantic': {
    title: 'Semantic Architecture Review',
    desc: 'Compares combined workspace and adapter architecture metrics against ratchet ceilings to flag newly regressed metrics for triage.',
  },
  'runtime-efficiency': {
    title: 'Runtime Efficiency',
    desc: 'Audits recent Store telemetry for KV-cache reuse, token waste, task landing time, and provider quota balance (no LLM calls).',
  },
  'stack-arch': {
    desc: 'Checks downstream adapter build cycles, export hygiene, reusable modules, and adapter code size against ratchet ceilings.',
  },
};

const METRIC_CATALOG: Readonly<Record<string, CatalogEntry>> = {
  l2_sibling_dep_edges: {
    title: 'Sibling plugin dependencies',
    desc: 'Keeps feature plugins decoupled from each other so they depend only on core and shared substrate crates.',
  },
  missing_manifests_or_unbundled: {
    title: 'Missing plugin manifests',
    desc: 'Ensures every plugin ships a valid plugin.toml manifest and is registered in the workspace bundle.',
  },
  empty_plugin_groups: {
    title: 'Plugins without capability groups',
    desc: 'Ensures every plugin declares at least one toggleable capability group in plugin.toml.',
  },
  undeclared_or_colliding_tools: {
    title: 'Undeclared or colliding tools',
    desc: 'Checks that every tool registered in code is listed in its owning plugin.toml without duplicate names.',
  },
  edge_alias_and_unowned_seams: {
    title: 'Legacy edge aliases & unowned links',
    desc: 'Flags deprecated graph edge names and shared edges or tags used without declared ownership.',
  },
  cross_plugin_state_or_config_peeks: {
    title: 'Cross-plugin state & config reads',
    desc: 'Prevents one plugin from reading private state keys or config sections owned by another plugin.',
  },
  missing_config_x_sections: {
    title: 'Config schemas missing section ID',
    desc: 'Ensures each plugin config schema names its canonical settings section for validation and UI grouping.',
  },
  undeclared_orm_tables: {
    title: 'Undeclared or unused Store tables',
    desc: 'Checks that typed Store tables are declared by an owning plugin, actively used, and free of hardcoded UI allowlists.',
  },
  ui_manifest_drift: {
    title: 'UI manifest drift',
    desc: 'Flags legacy UI manifest keys and sibling plugin views hardcoded inside the shared workbench manifest.',
  },
  dead_or_unmounted_surfaces: {
    title: 'Unused crates & public modules',
    desc: 'Finds dead crates and public Rust modules with zero production callers so they can be removed or made private.',
  },
  prod_rs_files_over_2500_loc: {
    title: 'Large Rust files (>2,500 LOC)',
    desc: 'Counts production Rust files over 2,500 lines to encourage splitting oversized modules.',
  },
  ui_plugin_dep_count: {
    title: 'UI server plugin dependencies',
    desc: 'Limits how many plugin crates the UI server links directly so plugins stay modular and detachable.',
  },
  ui_domain_api_loc: {
    title: 'UI domain API code size',
    desc: 'Tracks lines of domain-specific HTTP endpoint code in the UI server as routes move into owning plugins.',
  },
  arch_doc_drift: {
    title: 'Architecture doc sync',
    desc: 'Verifies architecture docs and manifest status enums match the live codebase.',
  },
  regressed_arch_metrics: {
    title: 'Regressed architecture metrics',
    desc: 'Counts combined workspace and adapter architecture metrics currently above their ratchet ceiling.',
  },
  commit_before_hooks: {
    title: 'Pre-commit Store hooks',
    desc: 'Counts blocking pre-commit Store hooks across workspace and adapter plugins against the subtraction-only ceiling.',
  },
  legacy_or_untyped_edge_writes: {
    title: 'Untyped or legacy edge writes',
    desc: 'Counts production code sites still writing untyped or retired legacy Store edge kinds.',
  },
  max_role_prompt_lines: {
    title: 'Largest role prompt (lines)',
    desc: 'Line count of the longest swarm role prompt in agents/*/AGENT.md to keep role prompts concise.',
  },
  max_role_prompt_tokens: {
    title: 'Largest role prompt (est. tokens)',
    desc: 'Estimated token count of the largest swarm role prompt in agents/*/AGENT.md.',
  },
  cache_hit_rate_pct: {
    title: 'KV-cache hit rate',
    desc: 'Share of cache-capable input tokens served from KV cache instead of re-processed.',
  },
  uncached_tokens_per_landed_cl: {
    title: 'Uncached tokens per landed change',
    desc: "Average uncached input tokens spent per landed change in this suite's own audit window.",
  },
  non_productive_waste_pct: {
    title: 'Rework & abandoned token waste',
    desc: 'Share of uncached tokens spent on retry/rework rounds or abandoned tasks.',
  },
  landing_time_p50_mins: {
    title: 'Median landing time (p50)',
    desc: 'Median elapsed minutes from task creation to landing.',
  },
  landing_time_p90_mins: {
    title: 'Tail landing time (p90)',
    desc: '90th-percentile elapsed minutes from task creation to landing.',
  },
  sub5m_cache_bust_rate_pct: {
    title: 'Sub-5m cache bust rate',
    desc: 'Share of warm sessions that dropped to a cold cache within five minutes.',
  },
  compaction_thrash_rate: {
    title: 'Compactions per agent',
    desc: 'Average context compactions triggered per active agent session.',
  },
  oversized_input_churn_rate_pct: {
    title: 'Oversized step rate (≥30k tokens)',
    desc: 'Share of model calls sending at least 30,000 uncached input tokens.',
  },
  thought_to_output_ratio: {
    title: 'Reasoning-to-output ratio',
    desc: 'Ratio of reasoning tokens to visible output tokens across sampled calls.',
  },
  queue_wait_share_pct: {
    title: 'Queue wait share',
    desc: 'Share of total task landing time spent waiting in queues rather than running.',
  },
  review_bounce_rate_pct: {
    title: 'Review bounce rate',
    desc: 'Share of reviewed tasks returned with changes requested before approval.',
  },
  batch_coalescing_ratio: {
    title: 'Batch coalescing ratio',
    desc: 'Average changes grouped together per landing or promotion batch.',
  },
  provider_concentration_pct: {
    title: 'Top-provider traffic share',
    desc: 'Share of traffic concentrated on the single busiest provider target.',
  },
  rate_429_pct: {
    title: 'HTTP 429 rate-limit rate',
    desc: 'Share of tracked model requests throttled with HTTP 429 rate-limit errors.',
  },
  retry_amplification: {
    title: 'Retry amplification',
    desc: 'HTTP request attempts per completed model turn (1x means zero retries).',
  },
  ttft_miss_penalty_ratio: {
    title: 'Cache-miss latency penalty',
    desc: 'Time-to-first-token slowdown on cache misses compared with cache hits.',
  },
  failover_hop_waste_pct: {
    title: 'Failover cache waste',
    desc: 'Share of uncached tokens triggered by switching providers mid-session.',
  },
  frontier_on_lightweight_tasks_pct: {
    title: 'Frontier models on light tasks',
    desc: 'Share of lightweight tasks routed to frontier-tier models.',
  },
  samples_usage_events: {
    title: 'Sampled model calls',
    desc: "Model usage events observed in this suite's own audit window (sample-size context).",
  },
  samples_tasks_window: {
    title: 'Sampled tasks',
    desc: "Tasks observed in this suite's own audit window (sample-size context).",
  },
};

const METRIC_SUFFIX_CATALOG: ReadonlyArray<readonly [string, CatalogEntry]> = [
  [
    '_build_cycles',
    {
      title: 'Build dependency cycles',
      desc: 'Prevents circular library dependencies across adapter build targets so packages stay independently buildable.',
    },
  ],
  [
    '_oss_graduation_candidates',
    {
      title: 'OSS graduation candidates',
      desc: 'Counts adapter modules with no private dependencies that could move into the shared open-source tree.',
    },
  ],
  [
    '_deploy_loc',
    {
      title: 'Deploy adapter code size',
      desc: 'Tracks production Rust lines of code in the deploy adapter to keep it thin and shrinking toward the goal.',
    },
  ],
];

const GATE_LABELS: Readonly<Record<string, string>> = {
  G1: 'Crate layers',
  G2: 'Plugin manifests',
  G3: 'Tool declarations',
  G4: 'Shared edges & tags',
  G5: 'Private state',
  G6: 'Config ownership',
  G7: 'Store tables',
  G8: 'UI manifests',
  G9: 'Unused code',
  G10: 'File & UI size',
  G11: 'Doc sync',
  G12: 'Adapter boundaries',
  'SEM-ARCH': 'Architecture scan',
  'SEM-AXIOM': 'Coordination axioms',
  'SEM-RATCHET': 'Ratchet regression',
  'EFF-KV-01': 'KV-cache hit rate',
  'EFF-KV-02': 'Cache busts',
  'EFF-KV-03': 'Compaction thrash',
  'EFF-KV-04': 'Rework waste',
  'EFF-KV-05': 'Oversized steps',
  'EFF-LAND-01': 'Landing time',
  'EFF-LAND-02': 'Review bounces',
  'EFF-LAND-03': 'Repeated failures',
  'EFF-PROV-01': 'Provider balance',
  'EFF-PROV-02': 'Rate limits & retries',
  'EFF-PROV-03': 'Cache-miss latency',
  'EFF-PROV-04': 'Failover cache waste',
  'EFF-PROV-05': 'Model tier fit',
};

const SINGULAR_UNITS: Readonly<Record<string, string>> = {
  edges: 'edge',
  plugins: 'plugin',
  findings: 'finding',
  schemas: 'schema',
  surfaces: 'surface',
  files: 'file',
  deps: 'dep',
  cycles: 'cycle',
  metrics: 'metric',
  calls: 'call',
  tasks: 'task',
  issues: 'issue',
  hooks: 'hook',
  lines: 'line',
  namespaces: 'namespace',
  sites: 'site',
  tokens: 'token',
};

const WEEKDAYS = ['Sundays', 'Mondays', 'Tuesdays', 'Wednesdays', 'Thursdays', 'Fridays', 'Saturdays'] as const;

const METRIC_STATE_RANK: Readonly<Record<HealthMetricState, number>> = {
  over_limit: 0,
  at_limit: 1,
  near_limit: 2,
  within_limit: 3,
  at_goal: 4,
  unbounded: 5,
};

const STATUS_RANK: Readonly<Record<HealthEffectiveStatus, number>> = {
  error: 0,
  fail: 1,
  warn: 2,
  pass: 3,
  pending: 4,
};

function plural(n: number, one: string, many = `${one}s`): string {
  return `${formatNumber(n, { maxDecimals: 0 })} ${n === 1 ? one : many}`;
}

function finiteOrNull(v: number | null | undefined): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function posRevOrNull(v: number | null | undefined): number | null {
  return typeof v === 'number' && Number.isFinite(v) && v > 0 ? Math.trunc(v) : null;
}

function cleanStr(v: string | null | undefined): string {
  return typeof v === 'string' ? v.trim() : '';
}

function formatAge(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return MISSING_VALUE;
  const s = Math.floor(ms / 1000);
  if (s < 60) return s <= 5 ? 'just now' : `${s}s ago`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ago`;
  const h = Math.floor(m / 60);
  const remM = m % 60;
  if (h < 24) return remM > 0 ? `${h}h ${remM}m ago` : `${h}h ago`;
  const d = Math.floor(h / 24);
  const remH = h % 24;
  return remH > 0 ? `${d}d ${remH}h ago` : `${d}d ago`;
}

function formatSpan(ms: number): string {
  const m = Math.round(ms / 60_000);
  if (m < 60) return `${m}m`;
  const h = Math.round(ms / 3_600_000);
  if (h < 48) return `${h}h`;
  return `${Math.round(ms / 86_400_000)}d`;
}

function formatMetricScalar(v: number): string {
  return formatNumber(v, { maxDecimals: Math.abs(v) >= 100 ? 1 : 2 });
}

function formatMetricUnit(rawUnit: string, value: number): string {
  const u = rawUnit.trim();
  if (!u) return '';
  if (u.toLowerCase() === 'loc') return 'LOC';
  if (u.toLowerCase() === 'est_tokens') return Math.abs(value) === 1 ? 'est. token' : 'est. tokens';
  if (Math.abs(value) === 1) {
    const sg = SINGULAR_UNITS[u.toLowerCase()];
    if (sg) return sg;
  }
  return u;
}

function formatMetricValue(v: number, rawUnit: string): string {
  const num = formatMetricScalar(v);
  const u = formatMetricUnit(rawUnit, v);
  if (!u) return num;
  if (u === '%' || u === 'x') return `${num}${u}`;
  return `${num} ${u}`;
}

function formatBoundValue(v: number, rawUnit: string): string {
  const u = rawUnit.trim();
  const num = formatMetricScalar(v);
  return u === '%' || u === 'x' ? `${num}${u}` : num;
}

/** Formats a goal-to-limit percentage without falsely rounding 99.9% up to 100% or 100.01% down to 100%. */
export function formatHealthUsedPct(pct: number): string {
  if (!Number.isFinite(pct) || pct < 0) return MISSING_VALUE;
  if (pct === 0) return '0%';
  if (pct < 0.5) return '<1%';
  if (pct >= 99.5 && pct < 100) {
    const floored = Math.min(99.9, Math.floor(pct * 10) / 10);
    return `${formatNumber(floored, { decimals: 1 })}%`;
  }
  if (pct === 100) return '100%';
  if (pct > 100 && pct < 100.1) return '>100%';
  if (pct > 100 && pct < 101) return `${formatNumber(pct, { decimals: 1 })}%`;
  return `${formatNumber(Math.round(pct), { maxDecimals: 0 })}%`;
}

function pad2(n: number): string {
  return n < 10 ? `0${n}` : String(n);
}

/** Translates common 5-field UTC cron expressions into concise plain English. */
export function formatHealthCron(expr: string | null | undefined): string | null {
  const raw = cleanStr(expr);
  if (!raw) return null;
  const parts = raw.split(/\s+/);
  if (parts.length !== 5) return `UTC schedule (${raw})`;
  const [min, hour, dom, month, dow] = parts as [string, string, string, string, string];
  if (dom === '*' && month === '*') {
    const minStep = /^\*\/(\d+)$/.exec(min);
    if (minStep && hour === '*' && dow === '*') {
      const n = Number(minStep[1]);
      return n === 1 ? 'every minute' : `every ${n} min`;
    }
    const minNum = /^\d+$/.test(min) ? Number(min) : null;
    if (minNum !== null && hour === '*' && dow === '*') {
      return minNum === 0 ? 'hourly (UTC)' : `hourly at :${pad2(minNum)} UTC`;
    }
    const hrStep = /^\*\/(\d+)$/.exec(hour);
    if (minNum !== null && hrStep && dow === '*') {
      const n = Number(hrStep[1]);
      if (n === 1) return minNum === 0 ? 'hourly (UTC)' : `hourly at :${pad2(minNum)} UTC`;
      return minNum === 0 ? `every ${n}h (UTC)` : `every ${n}h at :${pad2(minNum)} UTC`;
    }
    const hrNum = /^\d+$/.test(hour) ? Number(hour) : null;
    if (minNum !== null && hrNum !== null) {
      const clock = `${pad2(hrNum)}:${pad2(minNum)} UTC`;
      if (dow === '*') return `daily at ${clock}`;
      if (/^[0-7]$/.test(dow)) {
        const day = WEEKDAYS[Number(dow) % 7]!;
        return `${day} at ${clock}`;
      }
      if (dow === '1-5') return `weekdays at ${clock}`;
    }
  }
  return `UTC cron ${raw}`;
}

/** Estimates the nominal interval (ms) for common 5-field UTC cron schedules. */
export function estimateHealthCronIntervalMs(expr: string | null | undefined): number | null {
  const raw = cleanStr(expr);
  if (!raw) return null;
  const parts = raw.split(/\s+/);
  if (parts.length !== 5) return null;
  const [min, hour, dom, month, dow] = parts as [string, string, string, string, string];
  if (dom !== '*' || month !== '*') return null;
  const minStep = /^\*\/(\d+)$/.exec(min);
  if (minStep && hour === '*' && dow === '*') {
    const n = Number(minStep[1]);
    return n > 0 ? n * 60_000 : null;
  }
  if (/^\d+$/.test(min)) {
    if (hour === '*' && dow === '*') return 3_600_000;
    const hrStep = /^\*\/(\d+)$/.exec(hour);
    if (hrStep && dow === '*') {
      const n = Number(hrStep[1]);
      return n > 0 ? n * 3_600_000 : null;
    }
    if (/^\d+$/.test(hour)) {
      if (dow === '*') return 86_400_000;
      if (dow === '1-5') return 3 * 86_400_000;
      if (/^[0-7]$/.test(dow)) return 7 * 86_400_000;
    }
  }
  return null;
}

export function formatHealthTrigger(trigger: string | null | undefined): string {
  switch (cleanStr(trigger).toLowerCase()) {
    case 'manual':
      return 'Manual run';
    case 'initial':
      return 'Initial startup';
    case 'path_change':
      return 'Path change';
    case 'schedule':
      return 'Scheduled';
    case 'triage_backfill':
      return 'Triage sync';
    case '':
      return 'Trigger not recorded';
    default:
      return cleanStr(trigger).replace(/_/g, ' ');
  }
}

export function getEffectiveHealthStatus(
  suite: Pick<FlywheelHealthSuite, 'last_status' | 'ratchet_ok' | 'last_error'>,
): HealthEffectiveStatus {
  const raw = cleanStr(suite.last_status).toLowerCase();
  if (raw === 'error' || (cleanStr(suite.last_error) !== '' && raw !== 'pass' && raw !== 'warn')) {
    return 'error';
  }
  if (raw === 'fail' || !suite.ratchet_ok) return 'fail';
  if (raw === 'warn' || raw === 'warning') return 'warn';
  if (raw === 'pass') return 'pass';
  return 'pending';
}

function getHistoryPointStatus(pt: FlywheelHealthHistoryPoint): HealthEffectiveStatus {
  const raw = cleanStr(pt.status).toLowerCase();
  if (raw === 'error') return 'error';
  if (raw === 'fail' || !pt.ratchet_ok) return 'fail';
  if (raw === 'warn' || raw === 'warning') return 'warn';
  if (raw === 'pass') return 'pass';
  return 'pending';
}

function statusLabel(st: HealthEffectiveStatus): string {
  switch (st) {
    case 'error':
      return 'Run error';
    case 'fail':
      return 'Failed';
    case 'warn':
      return 'Warning';
    case 'pass':
      return 'Passing';
    case 'pending':
      return 'Not run';
  }
}

function statusTone(st: HealthEffectiveStatus): HealthTone {
  switch (st) {
    case 'error':
    case 'fail':
      return 'danger';
    case 'warn':
      return 'warn';
    case 'pass':
      return 'ok';
    case 'pending':
      return 'neutral';
  }
}

function statusIcon(st: HealthEffectiveStatus): string {
  switch (st) {
    case 'error':
      return 'alert-circle';
    case 'fail':
      return 'x-circle';
    case 'warn':
      return 'alert-triangle';
    case 'pass':
      return 'check-circle';
    case 'pending':
      return 'info';
  }
}

export function isHealthSuiteConfigured(suite: Pick<FlywheelHealthSuite, 'configured'>): boolean {
  return suite.configured !== false;
}

export function isHealthSuiteActive(
  suite: Pick<FlywheelHealthSuite, 'enabled' | 'configured'>,
): boolean {
  return suite.configured !== false && suite.enabled !== false;
}

function formatSuiteTitle(suite: FlywheelHealthSuite): string {
  const cat = SUITE_CATALOG[suite.suite_id];
  const raw = cleanStr(suite.label) || suite.suite_id;
  if (cat?.title) {
    if (
      raw === suite.suite_id ||
      /^Arch\s*\(/i.test(raw) ||
      /\(§[^)]+\)/.test(raw) ||
      raw.startsWith('Runtime Efficiency (')
    ) {
      return cat.title;
    }
  }
  const archParen = /^Arch\s*\(([^)]+)\)$/i.exec(raw);
  if (archParen && archParen[1]?.trim()) {
    return `${archParen[1].trim()} Architecture`;
  }
  return raw.replace(/\s*\(§[^)]+\)\s*$/, '').trim() || suite.suite_id;
}

function formatTriggerPaths(paths: readonly string[] | undefined): string | null {
  if (!paths || paths.length === 0) return null;
  const cleaned = paths.map((p) => p.trim()).filter(Boolean);
  if (cleaned.length === 0) return null;
  if (cleaned.length <= 2) return cleaned.join(', ');
  return `${cleaned[0]}, ${cleaned[1]} +${cleaned.length - 2} more`;
}

/** Builds plain-English title, scope description, gate impact, and trigger cadence for a suite. */
export function describeHealthSuite(suite: FlywheelHealthSuite): HealthSuiteDescriptor {
  const kind = cleanStr(suite.kind).toLowerCase();
  const gate = cleanStr(suite.gate).toLowerCase();
  const active = isHealthSuiteActive(suite);
  const configured = isHealthSuiteConfigured(suite);
  const explicitDesc = cleanStr(suite.description);
  const cat = SUITE_CATALOG[suite.suite_id];

  let description = explicitDesc || cat?.desc || '';
  if (!description) {
    if (suite.suite_id.startsWith('arch-') && kind === 'static') {
      description =
        'Checks adapter architecture rules, build dependency cycles, export hygiene, and code-size limits against ratchet ceilings.';
    } else if (kind === 'semantic') {
      description =
        'Cross-cutting architecture review checking structural rules and new regressions across watched paths.';
    } else if (kind === 'runtime') {
      description =
        'Runtime telemetry audit evaluating operational metrics and thresholds from recorded Store history.';
    } else {
      description =
        'Static code and policy check comparing repository metrics and rule findings against configured limits.';
    }
  }

  const kindLabel =
    kind === 'static'
      ? 'Static code check'
      : kind === 'semantic'
        ? 'Semantic review'
        : kind === 'runtime'
          ? 'Runtime telemetry audit'
          : kind
            ? `${kind} check`
            : 'Health check';

  const blocksLanding = active && gate === 'blocking';
  let gateLabel: string;
  let gateImpactShort: string;
  let gateImpactLong: string;
  if (!configured) {
    gateLabel = 'Retired';
    gateImpactShort = 'inactive';
    gateImpactLong = 'Removed from config; kept for history only and excluded from active status';
  } else if (!active) {
    gateLabel = 'Disabled';
    gateImpactShort = 'inactive';
    gateImpactLong = 'Disabled in config; skipped on automatic runs and excluded from active status';
  } else if (gate === 'blocking') {
    gateLabel = 'Blocks landing';
    gateImpactShort = 'blocking';
    gateImpactLong = 'Blocks closing tasks as done on failure';
  } else if (gate === 'triage') {
    gateLabel = 'Opens triage';
    gateImpactShort = 'non-blocking';
    gateImpactLong = 'Does not block landing; queues error findings for human triage';
  } else {
    gateLabel = 'Advisory';
    gateImpactShort = 'non-blocking';
    gateImpactLong = 'Does not block landing or open triage items';
  }

  const cronText = formatHealthCron(suite.schedule_cron);
  const pathText = formatTriggerPaths(suite.trigger_paths);
  let cadenceText: string;
  if (!configured) {
    cadenceText = 'No longer scheduled';
  } else if (!active) {
    cadenceText = 'Paused (manual only)';
  } else if (cronText && pathText) {
    cadenceText = `Runs ${cronText} or on changes to ${pathText}`;
  } else if (cronText) {
    cadenceText = `Runs ${cronText}`;
  } else if (pathText) {
    cadenceText = `Runs on changes to ${pathText}`;
  } else if (gate === 'blocking') {
    cadenceText = 'Runs at startup or on demand';
  } else {
    cadenceText = 'Runs on demand';
  }

  return {
    title: formatSuiteTitle(suite),
    description,
    kindLabel,
    gateLabel,
    gateImpactShort,
    gateImpactLong,
    blocksLanding,
    cadenceText,
  };
}

function formatRevisionText(
  revision: string | null | undefined,
  promotedRev: number | null | undefined,
): string {
  const rev = cleanStr(revision);
  if (rev) {
    const short = rev.length > 14 ? rev.slice(0, 12) : rev;
    return `rev ${short}`;
  }
  const pRev = posRevOrNull(promotedRev);
  if (pRev !== null) return `promoted rev ${pRev}`;
  return 'rev not recorded';
}

/** Evaluates whether a suite's latest snapshot is current, recent, stale, disabled, retired, or unrun. */
export function evaluateHealthFreshness(
  suite: FlywheelHealthSuite,
  nowMs: number,
  currentPromotedRev: number | null,
): HealthFreshness {
  const revisionText = formatRevisionText(suite.last_revision, suite.last_promoted_rev);
  if (!isHealthSuiteConfigured(suite)) {
    return {
      state: 'retired',
      label: 'Retired',
      tone: 'neutral',
      detail: 'Removed from config; kept for history only.',
      revisionText,
    };
  }
  if (suite.enabled === false) {
    return {
      state: 'disabled',
      label: 'Disabled',
      tone: 'neutral',
      detail: 'Disabled in config; not running automatically.',
      revisionText,
    };
  }
  const runAt = finiteOrNull(suite.last_run_at_ms);
  if (runAt === null || runAt <= 0) {
    return {
      state: 'never',
      label: 'Not run',
      tone: 'neutral',
      detail: 'No run recorded yet.',
      revisionText: 'no run yet',
    };
  }
  const ageMs = Math.max(0, nowMs - runAt);
  const ageTxt = formatAge(ageMs);
  const runRev = posRevOrNull(suite.last_promoted_rev);
  const liveRev = posRevOrNull(currentPromotedRev);
  if (runRev !== null && liveRev !== null && runRev < liveRev) {
    return {
      state: 'stale',
      label: 'Stale',
      tone: 'warn',
      detail: `Ran at promoted rev ${runRev}; live promoted rev is ${liveRev}.`,
      revisionText,
    };
  }
  const cronInterval = estimateHealthCronIntervalMs(suite.schedule_cron);
  const staleAfterMs =
    cronInterval !== null
      ? Math.max(MIN_CRON_STALE_AFTER_MS, cronInterval * 2)
      : DEFAULT_STALE_AFTER_MS;
  const isTimeSensitive =
    cronInterval !== null || cleanStr(suite.kind).toLowerCase() === 'runtime';
  if (runRev !== null && liveRev !== null && runRev >= liveRev && (!isTimeSensitive || ageMs <= staleAfterMs)) {
    return {
      state: 'current',
      label: 'Current rev',
      tone: 'ok',
      detail: `Matches live promoted rev ${liveRev} (ran ${ageTxt}).`,
      revisionText,
    };
  }
  if (ageMs > staleAfterMs) {
    return {
      state: 'stale',
      label: 'Stale',
      tone: 'warn',
      detail: `Last ran ${ageTxt} (older than ${formatSpan(staleAfterMs)} freshness window).`,
      revisionText,
    };
  }
  const hasExplicitRev = cleanStr(suite.last_revision) !== '' || runRev !== null;
  return {
    state: 'recent',
    label: 'Recent',
    tone: 'neutral',
    detail: hasExplicitRev
      ? `Ran ${ageTxt} at ${revisionText}.`
      : `Ran ${ageTxt}; revision was not recorded on this run.`,
    revisionText,
  };
}

function describeMetric(metric: FlywheelHealthMetric): HealthMetricMeta {
  const rawLabel = cleanStr(metric.label) || metric.id;
  const gateMatch = /^(.*?)\s*\((G\d+(?:\/G\d+)*)\)$/.exec(rawLabel);
  const strippedLabel = gateMatch ? gateMatch[1]!.trim() : rawLabel;
  const gate = gateMatch ? gateMatch[2]! : null;
  const explicitDesc = cleanStr(metric.description);
  const direct = METRIC_CATALOG[metric.id];
  if (direct) {
    return { title: direct.title, gate, description: explicitDesc || direct.desc };
  }
  for (const [suffix, entry] of METRIC_SUFFIX_CATALOG) {
    if (metric.id.endsWith(suffix)) {
      return { title: entry.title, gate, description: explicitDesc || entry.desc };
    }
  }
  const hasBase = finiteOrNull(metric.baseline) !== null;
  const hasTarget = finiteOrNull(metric.target) !== null;
  const isUp = cleanStr(metric.direction).toLowerCase() === 'up';
  let fallback: string;
  if (!hasBase && !hasTarget) {
    fallback = 'Observed measurement for this run (no limit or goal configured).';
  } else if (isUp) {
    fallback =
      hasBase && hasTarget
        ? 'Higher is better; must stay at or above the floor while moving toward the goal.'
        : hasBase
          ? 'Higher is better; must stay at or above the minimum floor.'
          : 'Higher is better; tracked against the target goal with no hard floor.';
  } else {
    fallback =
      hasBase && hasTarget
        ? 'Lower is better; must stay at or below the ratchet limit while shrinking toward the goal.'
        : hasBase
          ? 'Lower is better; must stay at or below the ratchet limit.'
          : 'Lower is better; tracked against the target goal with no hard limit.';
  }
  return {
    title: strippedLabel || metric.id,
    gate,
    description: explicitDesc || fallback,
  };
}

function normalizeWarnPct(raw: number): number {
  return Number.isFinite(raw) && raw > 0 && raw <= 100 ? raw : 80;
}

/** Classifies a single health metric using the same monotonic ratchet rules as `health.rs`. */
export function classifyHealthMetric(
  metric: FlywheelHealthMetric,
  warnPctRaw: number,
): ClassifiedHealthMetric {
  const meta = describeMetric(metric);
  const warnPct = normalizeWarnPct(warnPctRaw);
  const hasWarnBand = warnPct > 0 && warnPct < 100;
  const isUp = cleanStr(metric.direction).toLowerCase() === 'up';
  const val = finiteOrNull(metric.value);
  const base = finiteOrNull(metric.baseline);
  const target = finiteOrNull(metric.target);
  const unit = metric.unit ?? '';

  const boundParts: string[] = [];
  if (target !== null) boundParts.push(`goal ${formatBoundValue(target, unit)}`);
  if (base !== null) boundParts.push(`${isUp ? 'floor' : 'limit'} ${formatBoundValue(base, unit)}`);

  if (val === null) {
    const boundsText = boundParts.length > 0 ? boundParts.join(' · ') : 'no limit set';
    return {
      metric,
      meta,
      state: 'unbounded',
      tone: 'neutral',
      valueText: MISSING_VALUE,
      statusText: 'No value',
      boundsText,
      usedPct: null,
      usedPctText: null,
      showMeter: false,
      warnTickPct: null,
      meterLabel: `${meta.title}: no value recorded`,
      failureSentence: null,
    };
  }

  const valueText = formatMetricValue(val, unit);
  let state: HealthMetricState = 'unbounded';
  let tone: HealthTone = 'neutral';
  let statusText = 'Observed';
  let usedPct: number | null = null;
  let failureSentence: string | null = null;
  let showMeter = false;
  let warnTickPct: number | null = null;

  if (!isUp) {
    const spanFloor = target ?? 0;
    const hasSpan = base !== null && base > spanFloor;
    if (hasSpan) {
      usedPct = Math.max(0, ((val - spanFloor) / (base - spanFloor)) * 100);
      showMeter = true;
      if (target !== null && hasWarnBand) warnTickPct = warnPct;
    }
    if (base !== null && val > base) {
      const delta = val - base;
      state = 'over_limit';
      tone = 'danger';
      statusText = `Over limit (+${formatBoundValue(delta, unit)})`;
      failureSentence = `${meta.title} is ${valueText}, ${formatMetricValue(delta, unit)} over its ${formatBoundValue(base, unit)} limit`;
      if (!showMeter) {
        usedPct = null;
      }
    } else if (target !== null && val <= target) {
      state = 'at_goal';
      tone = 'ok';
      statusText = 'At goal';
      if (hasSpan) usedPct = 0;
    } else if (base !== null && val === base) {
      if (target === null && base === 0) {
        state = 'at_goal';
        tone = 'ok';
        statusText = 'At goal';
      } else {
        state = 'at_limit';
        tone = 'warn';
        statusText = 'At limit (0 left)';
        if (hasSpan) usedPct = 100;
      }
    } else if (base !== null) {
      const left = base - val;
      if (target !== null && hasWarnBand && usedPct !== null && usedPct >= warnPct) {
        state = 'near_limit';
        tone = 'warn';
        statusText = `Near limit (${formatBoundValue(left, unit)} left)`;
      } else {
        state = 'within_limit';
        tone = 'ok';
        statusText = `Within limit (${formatBoundValue(left, unit)} left)`;
      }
    } else if (target !== null) {
      state = 'within_limit';
      tone = 'info';
      statusText = `Above goal (+${formatBoundValue(val - target, unit)})`;
    }
  } else {
    const hasSpan = base !== null && target !== null && target > base;
    if (hasSpan) {
      usedPct = Math.max(0, ((target - val) / (target - base)) * 100);
      showMeter = true;
      if (hasWarnBand) warnTickPct = warnPct;
    }
    if (base !== null && val < base) {
      const delta = base - val;
      state = 'over_limit';
      tone = 'danger';
      statusText = `Below floor (−${formatBoundValue(delta, unit)})`;
      failureSentence = `${meta.title} is ${valueText}, ${formatMetricValue(delta, unit)} below its ${formatBoundValue(base, unit)} floor`;
    } else if (target !== null && val >= target) {
      state = 'at_goal';
      tone = 'ok';
      statusText = 'At goal';
      if (hasSpan) usedPct = 0;
    } else if (base !== null && val === base) {
      state = 'at_limit';
      tone = 'warn';
      statusText = 'At floor (0 margin)';
      if (hasSpan) usedPct = 100;
    } else if (base !== null) {
      const margin = val - base;
      if (target !== null && hasWarnBand && usedPct !== null && usedPct >= warnPct) {
        state = 'near_limit';
        tone = 'warn';
        statusText = `Near floor (${formatBoundValue(margin, unit)} margin)`;
      } else {
        state = 'within_limit';
        tone = 'ok';
        statusText = `Above floor (${formatBoundValue(margin, unit)} margin)`;
      }
    } else if (target !== null) {
      state = 'within_limit';
      tone = 'info';
      statusText = `Below goal (−${formatBoundValue(target - val, unit)})`;
    }
  }

  const usedPctText = usedPct !== null ? formatHealthUsedPct(usedPct) : null;
  if (usedPctText !== null && showMeter) {
    boundParts.push(isUp ? `${usedPctText} toward floor` : `${usedPctText} used`);
  }
  const boundsText = boundParts.length > 0 ? boundParts.join(' · ') : 'no limit set';
  const meterLabel = `${meta.title}: ${valueText}, ${statusText} (${boundsText})`;
  return {
    metric,
    meta,
    state,
    tone,
    valueText,
    statusText,
    boundsText,
    usedPct,
    usedPctText,
    showMeter,
    warnTickPct,
    meterLabel,
    failureSentence,
  };
}

function sortClassifiedMetrics(items: ClassifiedHealthMetric[]): ClassifiedHealthMetric[] {
  return items
    .map((item, idx) => ({ item, idx }))
    .sort((a, b) => {
      const ra = METRIC_STATE_RANK[a.item.state];
      const rb = METRIC_STATE_RANK[b.item.state];
      if (ra !== rb) return ra - rb;
      const pa = a.item.usedPct ?? -1;
      const pb = b.item.usedPct ?? -1;
      if (pa !== pb) return pb - pa;
      return a.idx - b.idx;
    })
    .map((x) => x.item);
}

function normalizeSeverity(raw: string | null | undefined): 'error' | 'warning' | 'info' {
  const s = cleanStr(raw).toLowerCase();
  if (s === 'error') return 'error';
  if (s === 'warning' || s === 'warn') return 'warning';
  return 'info';
}

function severityRank(sev: 'error' | 'warning' | 'info'): number {
  return sev === 'error' ? 0 : sev === 'warning' ? 1 : 2;
}

function formatGateLabel(gateId: string): string {
  const g = cleanStr(gateId);
  if (!g || g === 'general') return 'General';
  const friendly = GATE_LABELS[g];
  return friendly ? `${g} · ${friendly}` : g;
}

/** Parses a violation into severity, rule ID, clean summary, and exact `file:line` location. */
export function parseHealthViolation(v: FlywheelHealthViolation): ParsedHealthViolation {
  const severity = normalizeSeverity(v.severity);
  const severityLabel = severity === 'error' ? 'Error' : severity === 'warning' ? 'Warning' : 'Info';
  const tone: HealthTone = severity === 'error' ? 'danger' : severity === 'warning' ? 'warn' : 'info';

  let summary = cleanStr(v.summary) || cleanStr(v.title) || cleanStr(v.fingerprint) || 'Unnamed finding';
  let inlineRule = '';
  const ruleMatch = /^\[([A-Za-z0-9_.:-]+)\]\s+([\s\S]+)$/.exec(summary);
  if (ruleMatch) {
    inlineRule = ruleMatch[1]!;
    summary = ruleMatch[2]!.trim();
  }

  let location: string | null = null;
  const rawPath = cleanStr(v.path);
  const rawLine = finiteOrNull(v.line);
  const locMatch = /^([^\s:]+\/[^\s:]+):(\d+):\s+([\s\S]+)$/.exec(summary);
  if (locMatch && rawLine === null && (!rawPath || !rawPath.includes('/'))) {
    location = `${locMatch[1]}:${locMatch[2]}`;
    summary = locMatch[3]!.trim();
  } else if (rawPath) {
    location = rawLine !== null && rawLine > 0 ? `${rawPath}:${Math.trunc(rawLine)}` : rawPath;
  }

  const gate = cleanStr(v.gate_id);
  const ruleParts: string[] = [];
  if (gate) ruleParts.push(inlineRule ? gate : formatGateLabel(gate));
  if (inlineRule && inlineRule !== gate) ruleParts.push(inlineRule);
  const ruleText = ruleParts.join(' · ');

  const detail = cleanStr(v.detail) || null;
  const firstSeen = finiteOrNull(v.first_seen_ms);
  const occ = finiteOrNull(v.occurrence);
  return {
    severity,
    severityLabel,
    tone,
    ruleText,
    summary,
    location,
    detail,
    firstSeenMs: firstSeen !== null && firstSeen > 0 ? firstSeen : null,
    occurrence: occ !== null && occ > 1 ? Math.trunc(occ) : 1,
  };
}

function getExactViolationCounts(
  suite: FlywheelHealthSuite,
  total: number,
): FlywheelHealthSeverityCounts | null {
  if (total === 0) return { error: 0, warning: 0, info: 0 };
  const vc = suite.violation_counts;
  if (vc && Number.isFinite(vc.error) && Number.isFinite(vc.warning) && Number.isFinite(vc.info)) {
    if (vc.error + vc.warning + vc.info > 0) return vc;
  }
  if (suite.open_violations.length >= total) {
    let error = 0;
    let warning = 0;
    let info = 0;
    for (const v of suite.open_violations) {
      const s = normalizeSeverity(v.severity);
      if (s === 'error') error += 1;
      else if (s === 'warning') warning += 1;
      else info += 1;
    }
    return { error, warning, info };
  }
  return null;
}

function formatSeverityBreakdown(c: FlywheelHealthSeverityCounts): string {
  const parts: string[] = [];
  if (c.error > 0) parts.push(plural(c.error, 'error'));
  if (c.warning > 0) parts.push(plural(c.warning, 'warning'));
  if (c.info > 0) parts.push(`${formatNumber(c.info, { maxDecimals: 0 })} info`);
  return parts.join(' · ');
}

function getTotalViolations(suite: FlywheelHealthSuite): number {
  const explicit = finiteOrNull(suite.open_violations_count);
  return explicit !== null && explicit >= 0
    ? Math.max(Math.trunc(explicit), suite.open_violations.length)
    : suite.open_violations.length;
}

function firstErrorLine(raw: string): { preview: string; hasMore: boolean } {
  const lines = raw
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  const first = lines[0] ?? raw.trim();
  if (first.length > MAX_ERROR_PREVIEW_CHARS) {
    return { preview: `${first.slice(0, MAX_ERROR_PREVIEW_CHARS)}…`, hasMore: true };
  }
  return { preview: first, hasMore: lines.length > 1 };
}

/** Produces a concrete, plain-English explanation of why a suite is in its current state. */
export function explainHealthSuite(
  suite: FlywheelHealthSuite,
  classified: readonly ClassifiedHealthMetric[],
  desc: HealthSuiteDescriptor,
  freshness: HealthFreshness,
  warnPctRaw: number,
): HealthSuiteExplanation {
  const warnPct = normalizeWarnPct(warnPctRaw);
  const status = getEffectiveHealthStatus(suite);
  const totalV = getTotalViolations(suite);
  const counts = getExactViolationCounts(suite, totalV);
  const sevTxt = counts ? formatSeverityBreakdown(counts) : '';
  const failing = classified.filter((m) => m.state === 'over_limit');
  const atLimit = classified.filter((m) => m.state === 'at_limit');
  const nearLimit = classified.filter((m) => m.state === 'near_limit');
  const limitedCount = classified.filter((m) => finiteOrNull(m.metric.baseline) !== null).length;
  const offGoalCount = classified.filter(
    (m) => m.state === 'within_limit' && finiteOrNull(m.metric.baseline) === null,
  ).length;
  const rawErr = cleanStr(suite.last_error);
  const errInfo = rawErr ? firstErrorLine(rawErr) : null;

  const failingIds = new Set(failing.map((m) => m.metric.id));
  const extraFailures: string[] = [];
  for (const rf of suite.ratchet_failures ?? []) {
    const t = cleanStr(rf);
    if (!t || t === rawErr) continue;
    if (/^health suite '.*' reported status='fail'$/.test(t)) continue;
    const regMatch = /^metric '([^']+)' regressed /.exec(t);
    if (regMatch && failingIds.has(regMatch[1]!)) continue;
    extraFailures.push(t);
  }

  const staleSuffix =
    freshness.state === 'stale'
      ? ` ${freshness.detail} Results may not reflect current code.`
      : freshness.state === 'retired'
        ? ' This is a historical snapshot from a suite removed from config.'
        : freshness.state === 'disabled'
          ? ' This suite is disabled in config and may not reflect current code.'
          : '';

  if (status === 'error') {
    const priorNote =
      totalV > 0
        ? ` The ${plural(totalV, 'finding')} listed below come from the last completed run and may be outdated.`
        : '';
    return {
      heading: `Why it failed (${desc.gateImpactShort})`,
      body: `The check command did not finish cleanly.${priorNote}${staleSuffix}`,
      tone: 'danger',
      extraFailures,
      errorPreview: errInfo?.preview ?? null,
      errorFull: rawErr || null,
      hasMoreError: errInfo?.hasMore ?? false,
    };
  }

  if (status === 'fail') {
    const sentences: string[] = [];
    if (failing.length > 0) {
      const shown = failing
        .slice(0, 2)
        .map((m) => m.failureSentence!)
        .join('; ');
      const more = failing.length > 2 ? ` (+${failing.length - 2} more past limit)` : '';
      sentences.push(`${shown}${more}.`);
    }
    if (counts && counts.error > 0) {
      if (failing.length === 0 && limitedCount > 0) {
        const noun = limitedCount === classified.length ? 'tracked check' : 'ratcheted check';
        const limitWord = limitedCount === classified.length ? 'ratchet ' : '';
        const scope =
          limitedCount === 1
            ? `1 ${noun} stayed within its ${limitWord}limit`
            : `all ${plural(limitedCount, noun)} stayed within their ${limitWord}limits`;
        sentences.push(`${plural(counts.error, 'error finding')} reported; ${scope}.`);
      } else if (failing.length === 0 && offGoalCount > 0) {
        sentences.push(
          `${plural(counts.error, 'error finding')} reported; ${plural(offGoalCount, 'check')} ${offGoalCount === 1 ? 'is' : 'are'} not yet at goal (no hard ratchet limit set).`,
        );
      } else if (failing.length === 0) {
        sentences.push(`${plural(counts.error, 'error finding')} reported.`);
      } else {
        sentences.push(`${plural(counts.error, 'error finding')} also open.`);
      }
    } else if (failing.length === 0 && extraFailures.length === 0) {
      if (totalV > 0) {
        sentences.push(`Suite reported a failure with ${plural(totalV, 'open finding')}.`);
      } else {
        sentences.push('Suite reported a failure status without listing individual findings.');
      }
    }
    return {
      heading: `Why it failed (${desc.gateImpactShort})`,
      body: `${sentences.join(' ')}${staleSuffix}`.trim(),
      tone: 'danger',
      extraFailures,
      errorPreview: errInfo?.preview ?? null,
      errorFull: rawErr || null,
      hasMoreError: errInfo?.hasMore ?? false,
    };
  }

  if (status === 'warn') {
    const warnN = atLimit.length + nearLimit.length;
    const sentences: string[] = [];
    if (warnN > 0) {
      const split: string[] = [];
      if (atLimit.length > 0) split.push(`${atLimit.length} at limit`);
      if (nearLimit.length > 0) split.push(`${nearLimit.length} near limit`);
      if (nearLimit.length > 0) {
        sentences.push(
          `No check regressed past its limit, but ${plural(warnN, 'check')} ${warnN === 1 ? 'is' : 'are'} at ≥${warnPct}% of the goal-to-limit span (${split.join(', ')}).`,
        );
      } else {
        sentences.push(
          `No check regressed past its limit, but ${plural(atLimit.length, 'check')} ${atLimit.length === 1 ? 'is' : 'are'} right at the ratchet limit with zero headroom left.`,
        );
      }
    }
    if (totalV > 0) {
      const detail = sevTxt ? ` (${sevTxt})` : '';
      const hasBaseline =
        limitedCount > 0 || classified.length === 0 || cleanStr(suite.ratchet_file) !== '';
      sentences.push(
        hasBaseline
          ? `${plural(totalV, 'open finding')}${detail} ${totalV === 1 ? 'remains' : 'remain'} tracked within the current baseline (only worsening past a limit fails the ratchet).`
          : `${plural(totalV, 'open finding')}${detail} ${totalV === 1 ? 'remains' : 'remain'} open (no hard ratchet limits configured).`,
      );
    }
    if (sentences.length === 0) {
      sentences.push('Suite reported a warning with no metric regressions or open findings.');
    }
    return {
      heading: `Why it is warning (${desc.gateImpactShort})`,
      body: `${sentences.join(' ')}${staleSuffix}`.trim(),
      tone: 'warn',
      extraFailures,
      errorPreview: errInfo?.preview ?? null,
      errorFull: rawErr || null,
      hasMoreError: errInfo?.hasMore ?? false,
    };
  }

  if (status === 'pass') {
    const findingTail =
      totalV > 0 ? ` (${plural(totalV, 'open finding')}${sevTxt ? `: ${sevTxt}` : ''})` : '';
    const baseMsg =
      classified.length > 0 && limitedCount === classified.length
        ? `All ${plural(classified.length, 'check')} passed within limits${findingTail}.`
        : classified.length > 0
          ? `Passed with no failing findings across ${plural(classified.length, 'tracked check')}${findingTail}.`
          : 'Passed with no metric regressions or failing findings.';
    return {
      heading: 'Passing',
      body: `${baseMsg}${staleSuffix}`,
      tone: 'ok',
      extraFailures,
      errorPreview: errInfo?.preview ?? null,
      errorFull: rawErr || null,
      hasMoreError: errInfo?.hasMore ?? false,
    };
  }

  return {
    heading: 'Waiting for first run',
    body: isHealthSuiteConfigured(suite)
      ? 'No checks or findings have been recorded yet. Use Run to execute it now.'
      : 'No checks or findings were recorded before this suite was removed from config.',
    tone: 'neutral',
    extraFailures: [],
    errorPreview: errInfo?.preview ?? null,
    errorFull: rawErr || null,
    hasMoreError: errInfo?.hasMore ?? false,
  };
}

/** Partitions suites into active status groups vs. retired/disabled history and computes the overall verdict. */
export function summarizeHealthOverview(
  suites: readonly FlywheelHealthSuite[],
  hasBannerError: boolean,
  engineEnabled = true,
): HealthOverviewSummary {
  const active: FlywheelHealthSuite[] = [];
  const attention: FlywheelHealthSuite[] = [];
  const passing: FlywheelHealthSuite[] = [];
  const pending: FlywheelHealthSuite[] = [];
  const inactive: FlywheelHealthSuite[] = [];

  let failCount = 0;
  let errorCount = 0;
  let blockingFailCount = 0;
  let warnCount = 0;
  let passCount = 0;
  let pendingCount = 0;
  let retiredCount = 0;
  let disabledCount = 0;
  let latestRunAtMs: number | null = null;
  let oldestRunAtMs: number | null = null;

  for (const s of suites) {
    if (!isHealthSuiteActive(s)) {
      inactive.push(s);
      if (!isHealthSuiteConfigured(s)) retiredCount += 1;
      else disabledCount += 1;
      continue;
    }
    active.push(s);
    const runAt = finiteOrNull(s.last_run_at_ms);
    if (runAt !== null && runAt > 0) {
      latestRunAtMs = latestRunAtMs === null ? runAt : Math.max(latestRunAtMs, runAt);
      oldestRunAtMs = oldestRunAtMs === null ? runAt : Math.min(oldestRunAtMs, runAt);
    }
    const st = getEffectiveHealthStatus(s);
    if (st === 'error' || st === 'fail') {
      failCount += 1;
      if (st === 'error') errorCount += 1;
      if (cleanStr(s.gate).toLowerCase() === 'blocking') blockingFailCount += 1;
      attention.push(s);
    } else if (st === 'warn') {
      warnCount += 1;
      attention.push(s);
    } else if (st === 'pass') {
      passCount += 1;
      passing.push(s);
    } else {
      pendingCount += 1;
      pending.push(s);
    }
  }

  attention.sort((a, b) => {
    const sa = getEffectiveHealthStatus(a);
    const sb = getEffectiveHealthStatus(b);
    const ba = (sa === 'fail' || sa === 'error') && cleanStr(a.gate).toLowerCase() === 'blocking' ? 0 : 1;
    const bb = (sb === 'fail' || sb === 'error') && cleanStr(b.gate).toLowerCase() === 'blocking' ? 0 : 1;
    if (ba !== bb) return ba - bb;
    return STATUS_RANK[sa] - STATUS_RANK[sb];
  });

  inactive.sort((a, b) => {
    const da = isHealthSuiteConfigured(a) ? 0 : 1;
    const db = isHealthSuiteConfigured(b) ? 0 : 1;
    if (da !== db) return da - db;
    return STATUS_RANK[getEffectiveHealthStatus(a)] - STATUS_RANK[getEffectiveHealthStatus(b)];
  });

  const hasIssue = failCount > 0 || warnCount > 0 || hasBannerError;
  let badgeText: string;
  let badgeTone: HealthTone;
  let verdictText: string;

  if (active.length === 0) {
    const inactLabel =
      retiredCount > 0 && disabledCount === 0
        ? `${retiredCount} retired`
        : disabledCount > 0 && retiredCount === 0
          ? `${disabledCount} disabled`
          : `${inactive.length} inactive`;
    badgeText = inactive.length > 0 ? `0 active · ${inactLabel}` : 'No suites';
    badgeTone = 'neutral';
    verdictText =
      inactive.length > 0
        ? `No active health suites are enabled. ${plural(inactive.length, 'inactive snapshot')} ${inactive.length === 1 ? 'is' : 'are'} kept below for history only.`
        : 'No health suites are configured.';
  } else if (blockingFailCount > 0) {
    badgeText = plural(blockingFailCount, 'blocking failure');
    badgeTone = 'danger';
    const extra = failCount > blockingFailCount ? ` (${failCount - blockingFailCount} more non-blocking)` : '';
    verdictText = `${plural(blockingFailCount, 'active suite')} failed and ${blockingFailCount === 1 ? 'blocks' : 'block'} closing tasks as done${extra}.`;
  } else if (failCount > 0) {
    badgeText = `${failCount} failed · non-blocking`;
    badgeTone = 'danger';
    const warnPart = warnCount > 0 ? ` and ${warnCount} ${warnCount === 1 ? 'is' : 'are'} warning` : '';
    verdictText = `${failCount} of ${plural(active.length, 'active suite')} failed${warnPart} — none block landing (advisory or triage-only).`;
  } else if (warnCount > 0) {
    badgeText = `${warnCount} warning · non-blocking`;
    badgeTone = 'warn';
    verdictText = `${warnCount} of ${plural(active.length, 'active suite')} ${warnCount === 1 ? 'is' : 'are'} warning — no failures and nothing blocks landing.`;
  } else if (passCount > 0 && pendingCount === 0) {
    badgeText = `All ${passCount} passing`;
    badgeTone = 'ok';
    verdictText = `All ${plural(passCount, 'active suite')} passed within their limits — nothing blocks landing.`;
  } else if (passCount > 0) {
    badgeText = `${passCount} passing · ${pendingCount} not run`;
    badgeTone = 'ok';
    verdictText = `${passCount} of ${plural(active.length, 'active suite')} passed; ${pendingCount} ${pendingCount === 1 ? 'has' : 'have'} not run yet.`;
  } else {
    badgeText = `${pendingCount} not run yet`;
    badgeTone = 'accent';
    verdictText = `${plural(pendingCount, 'active suite')} configured, waiting for ${pendingCount === 1 ? 'its' : 'their'} first run.`;
  }

  if (!engineEnabled && active.length > 0) {
    verdictText = `Health engine is paused in config. ${verdictText}`;
  }

  return {
    active,
    attention,
    passing,
    pending,
    inactive,
    failCount,
    errorCount,
    blockingFailCount,
    warnCount,
    passCount,
    pendingCount,
    retiredCount,
    disabledCount,
    hasIssue,
    badgeText,
    badgeTone,
    verdictText,
    latestRunAtMs,
    oldestRunAtMs,
  };
}

function summarizeRunCounts(points: readonly FlywheelHealthHistoryPoint[]): string {
  let pass = 0;
  let warn = 0;
  let fail = 0;
  let err = 0;
  for (const pt of points) {
    const st = getHistoryPointStatus(pt);
    if (st === 'pass') pass += 1;
    else if (st === 'warn') warn += 1;
    else if (st === 'error') err += 1;
    else if (st === 'fail') fail += 1;
  }
  const parts: string[] = [];
  if (pass > 0 || fail > 0 || err > 0 || warn > 0) parts.push(`${pass} pass`);
  if (warn > 0) parts.push(`${warn} warn`);
  if (fail > 0) parts.push(`${fail} fail`);
  if (err > 0) parts.push(`${err} error`);
  return parts.join(' · ');
}

function formatRunDuration(ms: number | null | undefined): string {
  const n = finiteOrNull(ms);
  if (n === null || n < 0) return MISSING_VALUE;
  return formatDuration(n, { maxDecimals: n < 10_000 ? 1 : 0 });
}

// ── DOM helpers (pure, synchronous, keyed, zero raw HTML) ──────────────────────

function el<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
}

function makeIcon(doc: Document, name: string, cls?: string): HTMLElement {
  const ic = doc.createElement('imp-icon');
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  ic.setAttribute('aria-hidden', 'true');
  if (cls) ic.className = cls;
  return ic;
}

function setText(node: Node, text: string): void {
  if (node.textContent !== text) node.textContent = text;
}

function setAttr(node: Element, name: string, val: string): void {
  if (node.getAttribute(name) !== val) node.setAttribute(name, val);
}

function setBoolAttr(node: Element, name: string, on: boolean): void {
  if (node.hasAttribute(name) !== on) node.toggleAttribute(name, on);
}

function setDataAttr(node: HTMLElement, key: string, val: string | null): void {
  if (val === null) {
    if (key in node.dataset) delete node.dataset[key];
  } else if (node.dataset[key] !== val) {
    node.dataset[key] = val;
  }
}

function setChipTone(node: HTMLElement, tone: HealthTone): void {
  setDataAttr(node, 'tone', tone === 'neutral' ? null : tone);
}

function syncChildren(parent: HTMLElement, next: readonly HTMLElement[]): void {
  const cur = parent.children;
  if (cur.length === next.length) {
    let same = true;
    for (let i = 0; i < next.length; i++) {
      if (cur[i] !== next[i]) {
        same = false;
        break;
      }
    }
    if (same) return;
  }
  const keep = new Set<Element>(next);
  for (let i = cur.length - 1; i >= 0; i--) {
    const ch = cur[i]!;
    if (!keep.has(ch)) ch.remove();
  }
  for (let i = 0; i < next.length; i++) {
    const want = next[i]!;
    const at = parent.children[i] ?? null;
    if (at !== want) parent.insertBefore(want, at);
  }
}

interface DisclosureBtn {
  readonly btn: HTMLButtonElement;
  readonly chev: HTMLElement;
  readonly label: HTMLSpanElement;
}

function makeDisclosureBtn(
  doc: Document,
  cls: string,
  action: string,
  onClick: () => void,
): DisclosureBtn {
  const btn = el(doc, 'button', cls);
  btn.type = 'button';
  btn.dataset['healthToggle'] = action;
  const chev = makeIcon(doc, 'chevron-right');
  const label = el(doc, 'span', 'fw-health-disc-label');
  btn.append(chev, label);
  btn.addEventListener('click', onClick);
  return { btn, chev, label };
}

function setDisclosure(d: DisclosureBtn, expanded: boolean, text: string, controlsId?: string): void {
  setAttr(d.btn, 'aria-expanded', String(expanded));
  if (controlsId) setAttr(d.btn, 'aria-controls', controlsId);
  else if (d.btn.hasAttribute('aria-controls')) d.btn.removeAttribute('aria-controls');
  setAttr(d.chev, 'name', expanded ? 'chevron-down' : 'chevron-right');
  setText(d.label, text);
}

interface SuiteUiState {
  detailsExpanded: boolean;
  errorExpanded: boolean;
  findingsExpanded: boolean;
  findingsLimit: number;
  warnChecksExpanded: boolean;
  passChecksExpanded: boolean;
  runsExpanded: boolean;
  runsShowAll: boolean;
}

function defaultSuiteUiState(): SuiteUiState {
  return {
    detailsExpanded: false,
    errorExpanded: false,
    findingsExpanded: false,
    findingsLimit: FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE,
    warnChecksExpanded: false,
    passChecksExpanded: false,
    runsExpanded: false,
    runsShowAll: false,
  };
}

interface HealthGroupRefs {
  readonly wrap: HTMLElement;
  readonly title: HTMLElement;
  readonly grid: HTMLElement;
}

interface HealthShellRefs {
  readonly emptyHead: HTMLElement;
  readonly emptyMeta: HTMLElement;
  readonly head: HTMLElement;
  readonly toggleBtn: HTMLButtonElement;
  readonly chev: HTMLElement;
  readonly summary: HTMLElement;
  readonly triageChip: HTMLElement;
  readonly runAllBtn: HTMLElement;
  readonly runAllLabel: Text;
  readonly errBanner: HTMLElement;
  readonly overview: HTMLElement;
  readonly verdictEl: HTMLElement;
  readonly scopeEl: HTMLElement;
  readonly metaEl: HTMLElement;
  readonly segBar: HTMLElement;
  readonly segFail: HTMLElement;
  readonly segWarn: HTMLElement;
  readonly segPass: HTMLElement;
  readonly segPending: HTMLElement;
  readonly legend: HTMLElement;
  readonly legFail: HTMLElement;
  readonly legWarn: HTMLElement;
  readonly legPass: HTMLElement;
  readonly legPending: HTMLElement;
  readonly legTotal: HTMLElement;
  readonly keyEl: HTMLElement;
  readonly attentionGroup: HealthGroupRefs;
  readonly passingGroup: HealthGroupRefs;
  readonly pendingGroup: HealthGroupRefs;
  readonly inactiveWrap: HTMLElement;
  readonly inactiveToggle: DisclosureBtn;
  readonly inactiveNote: HTMLElement;
  readonly inactiveGrid: HTMLElement;
}

interface HealthSuiteRefs {
  readonly domId: string;
  readonly box: HTMLElement;
  readonly head: HTMLElement;
  readonly icon: HTMLElement;
  readonly title: HTMLElement;
  readonly badges: HTMLElement;
  readonly stChip: HTMLElement;
  readonly gateChip: HTMLElement;
  readonly freshChip: HTMLElement;
  readonly sub: HTMLElement;
  readonly desc: HTMLElement;
  readonly whyBox: HTMLElement;
  readonly whyHead: HTMLElement;
  readonly whyBody: HTMLElement;
  readonly whyExtras: HTMLElement;
  readonly errPreview: HTMLElement;
  readonly errToggle: DisclosureBtn;
  readonly errRaw: HTMLElement;
  readonly passDetailsToggle: DisclosureBtn;
  readonly findingsSec: HTMLElement;
  readonly findingsHead: HTMLElement;
  readonly findingsRules: HTMLElement;
  readonly findingsList: HTMLElement;
  readonly findingsStatus: HTMLElement;
  readonly findingsActions: HTMLElement;
  readonly findingsToggle: DisclosureBtn;
  readonly findingsMoreBtn: HTMLButtonElement;
  readonly checksSec: HTMLElement;
  readonly checksHead: HTMLElement;
  readonly checksList: HTMLElement;
  readonly warnChecksToggle: DisclosureBtn;
  readonly passChecksToggle: DisclosureBtn;
  readonly passChecksList: HTMLElement;
  readonly runsSec: HTMLElement;
  readonly runsHeadLeft: HTMLElement;
  readonly runsHeadRight: HTMLElement;
  readonly runsStrip: HTMLElement;
  readonly runsAxisLeft: HTMLElement;
  readonly runsAxisRight: HTMLElement;
  readonly runsToggle: DisclosureBtn;
  readonly runsLog: HTMLElement;
  readonly runsMoreBtn: HTMLButtonElement;
  readonly foot: HTMLElement;
  readonly footMeta: HTMLElement;
  readonly runBtn: HTMLElement;
  readonly runLabel: Text;
  sig: string;
  lastStripFirst: FlywheelHealthHistoryPoint | null;
  lastStripLast: FlywheelHealthHistoryPoint | null;
  lastStripLen: number;
  lastTotalViolations: number;
}

let nextHealthDomSeq = 1;

function computeSuiteSig(
  suite: FlywheelHealthSuite,
  ui: SuiteUiState,
  warnPct: number,
  freshness: HealthFreshness,
  detailFull: boolean,
  detailLoading: boolean,
  minuteBucket: number,
): string {
  const vc = suite.violation_counts;
  let sig = [
    suite.suite_id,
    suite.label,
    suite.description ?? '',
    suite.kind,
    suite.gate,
    suite.enabled === false ? 0 : 1,
    suite.configured === false ? 0 : 1,
    suite.schedule_cron ?? '',
    (suite.trigger_paths ?? []).join('\x1d'),
    suite.ratchet_file ?? '',
    suite.timeout_secs ?? '',
    suite.last_run_at_ms ?? '',
    suite.last_duration_ms ?? '',
    suite.last_trigger ?? '',
    suite.last_revision ?? '',
    suite.last_promoted_rev ?? '',
    suite.last_status,
    suite.ratchet_ok ? 1 : 0,
    suite.last_error ?? '',
    (suite.ratchet_failures ?? []).join('\x1d'),
    suite.open_triage_count ?? '',
    suite.open_violations_count ?? '',
    vc ? `${vc.error},${vc.warning},${vc.info}` : '',
    suite.history_count ?? '',
    warnPct,
    freshness.state,
    freshness.detail,
    freshness.revisionText,
    detailFull ? 1 : 0,
    detailLoading ? 1 : 0,
    minuteBucket,
    ui.detailsExpanded ? 1 : 0,
    ui.errorExpanded ? 1 : 0,
    ui.findingsExpanded ? 1 : 0,
    ui.findingsLimit,
    ui.warnChecksExpanded ? 1 : 0,
    ui.passChecksExpanded ? 1 : 0,
    ui.runsExpanded ? 1 : 0,
    ui.runsShowAll ? 1 : 0,
  ].join('\x1f');

  sig += `\x1eM${suite.metrics.length}`;
  for (const m of suite.metrics) {
    sig += `\x1f${m.id}:${m.label}:${m.description ?? ''}:${m.value}:${m.unit}:${m.direction}:${m.baseline ?? ''}:${m.target ?? ''}`;
  }
  const gates = suite.violation_gates ?? [];
  sig += `\x1eG${gates.length}`;
  for (const g of gates) {
    sig += `\x1f${g.gate_id}:${g.total}:${g.error}:${g.warning}:${g.info}`;
  }
  sig += `\x1eV${suite.open_violations.length}`;
  for (const v of suite.open_violations) {
    sig += `\x1f${v.fingerprint}:${v.severity}:${v.gate_id ?? ''}:${v.summary ?? v.title ?? ''}:${v.path ?? ''}:${v.line ?? ''}:${v.detail ?? ''}:${v.first_seen_ms ?? ''}:${v.occurrence ?? ''}`;
  }
  sig += `\x1eH${suite.history.length}`;
  for (const pt of suite.history) {
    const sc = pt.severity_counts;
    sig += `\x1f${pt.ts_ms}:${pt.status}:${pt.ratchet_ok ? 1 : 0}:${pt.violation_count}:${pt.duration_ms}:${pt.trigger ?? ''}:${pt.revision ?? ''}:${pt.promoted_rev ?? ''}:${pt.error_summary ?? ''}:${sc ? `${sc.error},${sc.warning},${sc.info}` : ''}`;
  }
  return sig;
}

function buildMetricRow(doc: Document, cm: ClassifiedHealthMetric): HTMLElement {
  const row = el(doc, 'div', 'fw-health-metric');
  row.dataset['state'] = cm.state;

  const top = el(doc, 'div', 'fw-health-metric-top');
  const nameWrap = el(doc, 'div', 'fw-health-metric-name');
  nameWrap.append(el(doc, 'span', 'fw-health-metric-title', cm.meta.title));
  if (cm.meta.gate) {
    const gate = el(doc, 'span', 'fw-health-code', cm.meta.gate);
    gate.setAttribute('translate', 'no');
    nameWrap.append(gate);
  }
  const valWrap = el(doc, 'div', 'fw-health-metric-readout');
  valWrap.append(el(doc, 'span', 'fw-health-metric-val', cm.valueText));
  const st = el(doc, 'span', 'fw-health-metric-state', cm.statusText);
  setChipTone(st, cm.tone);
  valWrap.append(st);
  top.append(nameWrap, valWrap);

  const desc = el(doc, 'p', 'fw-health-metric-desc', cm.meta.description);
  row.append(top, desc);

  if (cm.showMeter && cm.usedPct !== null) {
    const meter = el(doc, 'div', 'fw-health-meter');
    meter.setAttribute('role', 'meter');
    meter.setAttribute('aria-label', cm.meta.title);
    meter.setAttribute('aria-valuemin', '0');
    meter.setAttribute('aria-valuemax', '100');
    const clamped = Math.max(0, Math.min(100, cm.usedPct));
    meter.setAttribute('aria-valuenow', String(Math.round(clamped * 10) / 10));
    meter.setAttribute('aria-valuetext', cm.meterLabel);
    setChipTone(meter, cm.tone);
    const fill = el(doc, 'span', 'fw-health-meter-fill');
    fill.style.setProperty('--_fill', `${clamped.toFixed(2)}%`);
    meter.append(fill);
    if (cm.warnTickPct !== null) {
      const tick = el(doc, 'span', 'fw-health-meter-tick');
      tick.style.setProperty('--_warn', `${cm.warnTickPct.toFixed(2)}%`);
      tick.setAttribute('aria-hidden', 'true');
      meter.append(tick);
    }
    row.append(meter);
  }

  row.append(el(doc, 'div', 'fw-health-metric-bounds', cm.boundsText));
  return row;
}

function buildViolationRow(doc: Document, pv: ParsedHealthViolation, nowMs: number): HTMLElement {
  const li = el(doc, 'li', 'fw-health-finding');
  li.dataset['severity'] = pv.severity;
  const head = el(doc, 'div', 'fw-health-finding-head');
  const chip = el(doc, 'span', 'fw-chip', pv.severityLabel);
  setChipTone(chip, pv.tone);
  head.append(chip);
  if (pv.ruleText) {
    const rule = el(doc, 'span', 'fw-health-finding-rule', pv.ruleText);
    rule.setAttribute('translate', 'no');
    head.append(rule);
  }
  if (pv.occurrence > 1) {
    head.append(el(doc, 'span', 'fw-health-finding-meta', `re-opened ×${pv.occurrence}`));
  }
  li.append(head, el(doc, 'div', 'fw-health-finding-summary', pv.summary));
  if (pv.detail) {
    li.append(el(doc, 'div', 'fw-health-finding-detail', pv.detail));
  }
  if (pv.location || pv.firstSeenMs !== null) {
    const foot = el(doc, 'div', 'fw-health-finding-foot');
    if (pv.location) {
      const loc = el(doc, 'code', 'fw-health-loc', pv.location);
      loc.setAttribute('translate', 'no');
      foot.append(loc);
    }
    if (pv.firstSeenMs !== null) {
      foot.append(
        el(doc, 'span', 'fw-health-finding-meta', `first seen ${formatAge(Math.max(0, nowMs - pv.firstSeenMs))}`),
      );
    }
    li.append(foot);
  }
  return li;
}

function buildRunLogRow(
  doc: Document,
  pt: FlywheelHealthHistoryPoint,
  nowMs: number,
  isLatest: boolean,
  fallbackFailSummary: string | null,
  totalOpenViolations: number,
): HTMLElement {
  const st = getHistoryPointStatus(pt);
  const li = el(doc, 'li', 'fw-health-run-row');
  li.dataset['status'] = st;

  const top = el(doc, 'div', 'fw-health-run-top');
  const chip = el(doc, 'span', 'fw-chip', statusLabel(st));
  setChipTone(chip, statusTone(st));
  const when = `${formatAge(Math.max(0, nowMs - pt.ts_ms))} (${formatDate(pt.ts_ms, { style: 'time' })})`;
  const dur = formatRunDuration(pt.duration_ms);
  top.append(
    chip,
    el(doc, 'span', 'fw-health-run-when', isLatest ? `Latest · ${when}` : when),
    el(doc, 'span', 'fw-health-run-dur', dur),
  );

  const countLabel =
    isLatest && pt.violation_count !== totalOpenViolations
      ? `${formatNumber(pt.violation_count, { maxDecimals: 0 })} reported (${formatNumber(totalOpenViolations, { maxDecimals: 0 })} unique)`
      : plural(pt.violation_count, 'finding');
  const sev = pt.severity_counts ? formatSeverityBreakdown(pt.severity_counts) : '';
  const metaParts = [
    formatHealthTrigger(pt.trigger),
    formatRevisionText(pt.revision, pt.promoted_rev),
    sev ? `${countLabel} (${sev})` : countLabel,
  ];
  li.append(top, el(doc, 'div', 'fw-health-run-meta', metaParts.join(' · ')));

  const summary =
    cleanStr(pt.error_summary) ||
    (isLatest && (st === 'fail' || st === 'error') ? (fallbackFailSummary ?? '') : '');
  if (summary) {
    li.append(el(doc, 'div', 'fw-health-run-note', summary));
  }
  return li;
}

function makeLegendItem(doc: Document, status: string): { wrap: HTMLElement; text: HTMLElement } {
  const wrap = el(doc, 'span', 'fw-health-legend-item');
  const swatch = el(doc, 'span', 'fw-health-swatch');
  swatch.dataset['status'] = status;
  swatch.setAttribute('aria-hidden', 'true');
  const text = el(doc, 'span', '');
  wrap.append(swatch, text);
  return { wrap, text };
}

function makeGroup(doc: Document, kind: string): HealthGroupRefs {
  const wrap = el(doc, 'div', 'fw-health-group');
  wrap.dataset['group'] = kind;
  const title = el(doc, 'h3', 'fw-health-group-title');
  const grid = el(doc, 'div', 'fw-health-grid');
  wrap.append(title, grid);
  return { wrap, title, grid };
}

/** Stateful, keyed, pure-synchronous DOM renderer for the Project Health card. */
export class FlywheelHealthRenderer {
  private _shell: HealthShellRefs | null = null;
  private _suiteRefs = new Map<string, HealthSuiteRefs>();
  private _suiteUi = new Map<string, SuiteUiState>();
  private _expanded: boolean | null = null;
  private _inactiveExpanded = false;
  private _lastInput: FlywheelHealthRenderInput | null = null;

  private _rerender(): void {
    if (this._lastInput) this.render(this._lastInput);
  }

  private _uiFor(sid: string): SuiteUiState {
    let st = this._suiteUi.get(sid);
    if (!st) {
      st = defaultSuiteUiState();
      this._suiteUi.set(sid, st);
    }
    return st;
  }

  private _maybeRequestFull(needFull: boolean): void {
    const inp = this._lastInput;
    if (!inp || !needFull || inp.detailLoading || inp.data?.detail_full === true) return;
    inp.onLoadFullHealth?.();
  }

  private _ensureShell(doc: Document): HealthShellRefs {
    if (this._shell) return this._shell;
    const emptyHead = el(doc, 'div', 'fw-card-head');
    const emptyMeta = el(doc, 'span', 'fw-inline-meta');
    emptyHead.append(el(doc, 'h2', 'fw-card-title', 'Project Health'), emptyMeta);

    const head = el(doc, 'div', 'fw-card-head fw-health-head');
    const hLeft = el(doc, 'div', 'fw-health-head-left');
    const toggleBtn = el(doc, 'button', 'fw-health-toggle');
    toggleBtn.type = 'button';
    const chev = makeIcon(doc, 'chevron-right');
    toggleBtn.append(chev, el(doc, 'h2', 'fw-card-title', 'Project Health'));
    toggleBtn.addEventListener('click', () => {
      this._expanded = toggleBtn.getAttribute('aria-expanded') !== 'true';
      this._rerender();
    });
    const summary = el(doc, 'span', 'fw-chip fw-health-verdict-chip');
    const triageChip = el(doc, 'span', 'fw-chip');
    triageChip.dataset['tone'] = 'warn';
    triageChip.hidden = true;
    const scopeTag = el(doc, 'span', 'fw-scope-tag fw-health-scope-tag', 'Latest runs');
    scopeTag.dataset['scope'] = 'snapshot';
    scopeTag.title =
      "Shows each suite's latest saved run and recent run count. Not affected by the pipeline time window or filters.";
    hLeft.append(toggleBtn, summary, triageChip, scopeTag);

    const hRight = el(doc, 'div', 'fw-health-actions');
    const runAllBtn = doc.createElement('imp-button');
    runAllBtn.setAttribute('size', 'sm');
    runAllBtn.setAttribute('variant', 'ghost');
    const runAllLabel = doc.createTextNode('Run All');
    runAllBtn.append(runAllLabel);
    runAllBtn.addEventListener('click', () => {
      this._lastInput?.onRunHealth?.();
    });
    hRight.append(runAllBtn);
    head.append(hLeft, hRight);

    const errBanner = el(doc, 'div', 'fw-health-err');
    errBanner.setAttribute('role', 'alert');

    const overview = el(doc, 'div', 'fw-health-overview');
    const verdictEl = el(doc, 'p', 'fw-health-verdict');
    const scopeEl = el(
      doc,
      'p',
      'fw-health-scope',
      'Latest saved snapshots from automated architecture and runtime health suites — not affected by the pipeline time window or filters (separate from per-change build and unit test runs).',
    );
    const metaEl = el(doc, 'div', 'fw-health-meta');

    const segBar = el(doc, 'div', 'fw-health-segbar');
    segBar.setAttribute('role', 'img');
    const segFail = el(doc, 'span', 'fw-health-seg');
    segFail.dataset['status'] = 'fail';
    const segWarn = el(doc, 'span', 'fw-health-seg');
    segWarn.dataset['status'] = 'warn';
    const segPass = el(doc, 'span', 'fw-health-seg');
    segPass.dataset['status'] = 'pass';
    const segPending = el(doc, 'span', 'fw-health-seg');
    segPending.dataset['status'] = 'pending';
    segBar.append(segFail, segWarn, segPass, segPending);

    const legend = el(doc, 'div', 'fw-health-legend');
    const lf = makeLegendItem(doc, 'fail');
    const lw = makeLegendItem(doc, 'warn');
    const lp = makeLegendItem(doc, 'pass');
    const ln = makeLegendItem(doc, 'pending');
    const legTotal = el(doc, 'span', 'fw-health-legend-total');
    legend.append(lf.wrap, lw.wrap, lp.wrap, ln.wrap, legTotal);

    const keyEl = el(doc, 'p', 'fw-health-key');
    overview.append(verdictEl, scopeEl, metaEl, segBar, legend, keyEl);

    const inactiveId = `fw-health-inactive-${nextHealthDomSeq++}`;
    const inactiveWrap = el(doc, 'div', 'fw-health-group fw-health-inactive');
    inactiveWrap.dataset['group'] = 'inactive';
    const inactiveToggle = makeDisclosureBtn(doc, 'fw-health-disc fw-health-inactive-toggle', 'inactive', () => {
      this._inactiveExpanded = !this._inactiveExpanded;
      this._rerender();
    });
    const inactiveNote = el(
      doc,
      'p',
      'fw-health-inactive-note',
      'These suites are removed or disabled in config. Their saved snapshots are excluded from active counts above and do not block landing.',
    );
    const inactiveGrid = el(doc, 'div', 'fw-health-grid');
    inactiveGrid.id = inactiveId;

    this._shell = {
      emptyHead,
      emptyMeta,
      head,
      toggleBtn,
      chev,
      summary,
      triageChip,
      runAllBtn,
      runAllLabel,
      errBanner,
      overview,
      verdictEl,
      scopeEl,
      metaEl,
      segBar,
      segFail,
      segWarn,
      segPass,
      segPending,
      legend,
      legFail: lf.text,
      legWarn: lw.text,
      legPass: lp.text,
      legPending: ln.text,
      legTotal,
      keyEl,
      attentionGroup: makeGroup(doc, 'attention'),
      passingGroup: makeGroup(doc, 'passing'),
      pendingGroup: makeGroup(doc, 'pending'),
      inactiveWrap,
      inactiveToggle,
      inactiveNote,
      inactiveGrid,
    };
    return this._shell;
  }

  private _ensureSuiteRef(doc: Document, sid: string): HealthSuiteRefs {
    const existing = this._suiteRefs.get(sid);
    if (existing) return existing;
    const domId = `fw-hs-${nextHealthDomSeq++}`;
    const box = el(doc, 'article', 'fw-health-suite');
    box.dataset['suiteId'] = sid;

    const head = el(doc, 'div', 'fw-health-suite-head');
    const titleRow = el(doc, 'div', 'fw-health-title-row');
    const icon = makeIcon(doc, 'info', 'fw-health-status-icon');
    const title = el(doc, 'h4', 'fw-health-suite-title');
    titleRow.append(icon, title);
    const badges = el(doc, 'div', 'fw-health-badges');
    const stChip = el(doc, 'span', 'fw-chip');
    const gateChip = el(doc, 'span', 'fw-chip');
    const freshChip = el(doc, 'span', 'fw-chip');
    badges.append(stChip, gateChip, freshChip);
    head.append(titleRow, badges);

    const sub = el(doc, 'div', 'fw-health-suite-sub');
    const desc = el(doc, 'p', 'fw-health-suite-desc');

    const whyBox = el(doc, 'div', 'fw-health-why');
    const whyHead = el(doc, 'div', 'fw-health-why-head');
    const whyBody = el(doc, 'p', 'fw-health-why-body');
    const whyExtras = el(doc, 'ul', 'fw-health-why-extras');
    const errPreview = el(doc, 'div', 'fw-health-err-preview');
    const errRaw = el(doc, 'pre', 'fw-health-raw');
    errRaw.id = `${domId}-err`;
    const errToggle = makeDisclosureBtn(doc, 'fw-health-disc', 'error', () => {
      const ui = this._uiFor(sid);
      ui.errorExpanded = !ui.errorExpanded;
      this._rerender();
    });

    const passDetailsToggle = makeDisclosureBtn(doc, 'fw-health-disc', 'details', () => {
      const ui = this._uiFor(sid);
      ui.detailsExpanded = !ui.detailsExpanded;
      this._rerender();
    });

    const findingsSec = el(doc, 'div', 'fw-health-section fw-health-violations');
    const findingsHead = el(doc, 'div', 'fw-health-sec-head');
    const findingsRules = el(doc, 'div', 'fw-health-rules');
    const findingsList = el(doc, 'ul', 'fw-health-finding-list');
    findingsList.id = `${domId}-findings`;
    const findingsStatus = el(doc, 'div', 'fw-health-sec-note');
    findingsStatus.setAttribute('aria-live', 'polite');
    const findingsActions = el(doc, 'div', 'fw-health-sec-actions');
    const findingsToggle = makeDisclosureBtn(doc, 'fw-health-disc', 'findings', () => {
      const ui = this._uiFor(sid);
      ui.findingsExpanded = !ui.findingsExpanded;
      if (ui.findingsExpanded) {
        ui.findingsLimit = FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE;
        const s = this._lastInput?.data?.suites.find((x) => x.suite_id === sid);
        if (s) this._maybeRequestFull(s.open_violations.length < getTotalViolations(s));
      }
      this._rerender();
    });
    const findingsMoreBtn = el(doc, 'button', 'fw-link-btn fw-health-more-btn');
    findingsMoreBtn.type = 'button';
    findingsMoreBtn.dataset['healthMore'] = 'findings';
    findingsMoreBtn.addEventListener('click', () => {
      const ui = this._uiFor(sid);
      ui.findingsLimit += FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE;
      const s = this._lastInput?.data?.suites.find((x) => x.suite_id === sid);
      if (s) this._maybeRequestFull(s.open_violations.length < getTotalViolations(s));
      this._rerender();
    });

    const checksSec = el(doc, 'div', 'fw-health-section fw-health-metrics');
    const checksHead = el(doc, 'div', 'fw-health-sec-head');
    const checksList = el(doc, 'div', 'fw-health-metric-list');
    checksList.id = `${domId}-checks`;
    const warnChecksToggle = makeDisclosureBtn(doc, 'fw-health-disc', 'warn-checks', () => {
      const ui = this._uiFor(sid);
      ui.warnChecksExpanded = !ui.warnChecksExpanded;
      this._rerender();
    });
    const passChecksList = el(doc, 'div', 'fw-health-metric-list');
    passChecksList.id = `${domId}-pass-checks`;
    const passChecksToggle = makeDisclosureBtn(doc, 'fw-health-disc', 'pass-checks', () => {
      const ui = this._uiFor(sid);
      ui.passChecksExpanded = !ui.passChecksExpanded;
      this._rerender();
    });

    const runsSec = el(doc, 'div', 'fw-health-section fw-health-runs');
    const runsHead = el(doc, 'div', 'fw-health-runs-head');
    const runsHeadLeft = el(doc, 'span', 'fw-health-sec-head');
    const runsHeadRight = el(doc, 'span', 'fw-health-runs-counts');
    runsHead.append(runsHeadLeft, runsHeadRight);
    const runsStrip = el(doc, 'div', 'fw-health-spark');
    runsStrip.setAttribute('role', 'img');
    const runsAxis = el(doc, 'div', 'fw-health-runs-axis');
    const runsAxisLeft = el(doc, 'span', '');
    const runsAxisRight = el(doc, 'span', '');
    runsAxis.append(runsAxisLeft, runsAxisRight);
    const runsLog = el(doc, 'ol', 'fw-health-run-log');
    runsLog.id = `${domId}-runs`;
    const runsToggle = makeDisclosureBtn(doc, 'fw-health-disc', 'runs', () => {
      const ui = this._uiFor(sid);
      ui.runsExpanded = !ui.runsExpanded;
      if (!ui.runsExpanded) ui.runsShowAll = false;
      this._rerender();
    });
    const runsMoreBtn = el(doc, 'button', 'fw-link-btn fw-health-more-btn');
    runsMoreBtn.type = 'button';
    runsMoreBtn.dataset['healthMore'] = 'runs';
    runsMoreBtn.addEventListener('click', () => {
      const ui = this._uiFor(sid);
      ui.runsShowAll = true;
      const s = this._lastInput?.data?.suites.find((x) => x.suite_id === sid);
      const totalH = s ? Math.max(s.history_count ?? 0, s.history.length) : 0;
      if (s) this._maybeRequestFull(s.history.length < totalH);
      this._rerender();
    });
    runsSec.append(runsHead, runsStrip, runsAxis, runsToggle.btn, runsLog, runsMoreBtn);

    const foot = el(doc, 'div', 'fw-health-foot');
    const footMeta = el(doc, 'span', 'fw-health-foot-meta');
    const runBtn = doc.createElement('imp-button');
    runBtn.setAttribute('size', 'sm');
    runBtn.setAttribute('variant', 'ghost');
    const runLabel = doc.createTextNode('Run');
    runBtn.append(runLabel);
    runBtn.addEventListener('click', () => {
      const s = this._lastInput?.data?.suites.find((x) => x.suite_id === sid);
      const force = s !== undefined && isHealthSuiteConfigured(s) && s.enabled === false;
      if (force) this._lastInput?.onRunHealth?.(sid, true);
      else this._lastInput?.onRunHealth?.(sid);
    });
    foot.append(footMeta, runBtn);

    const ref: HealthSuiteRefs = {
      domId,
      box,
      head,
      icon,
      title,
      badges,
      stChip,
      gateChip,
      freshChip,
      sub,
      desc,
      whyBox,
      whyHead,
      whyBody,
      whyExtras,
      errPreview,
      errToggle,
      errRaw,
      passDetailsToggle,
      findingsSec,
      findingsHead,
      findingsRules,
      findingsList,
      findingsStatus,
      findingsActions,
      findingsToggle,
      findingsMoreBtn,
      checksSec,
      checksHead,
      checksList,
      warnChecksToggle,
      passChecksToggle,
      passChecksList,
      runsSec,
      runsHeadLeft,
      runsHeadRight,
      runsStrip,
      runsAxisLeft,
      runsAxisRight,
      runsToggle,
      runsLog,
      runsMoreBtn,
      foot,
      footMeta,
      runBtn,
      runLabel,
      sig: '',
      lastStripFirst: null,
      lastStripLast: null,
      lastStripLen: 0,
      lastTotalViolations: 0,
    };
    this._suiteRefs.set(sid, ref);
    return ref;
  }

  private _renderSuite(
    doc: Document,
    suite: FlywheelHealthSuite,
    nowMs: number,
    warnPct: number,
    currentPromotedRev: number | null,
    detailFull: boolean,
    detailLoading: boolean,
    running: string | null,
  ): HTMLElement {
    const sid = suite.suite_id;
    const ref = this._ensureSuiteRef(doc, sid);
    const ui = this._uiFor(sid);
    const freshness = evaluateHealthFreshness(suite, nowMs, currentPromotedRev);
    const minuteBucket = Math.floor(nowMs / 60_000);
    const sig = computeSuiteSig(suite, ui, warnPct, freshness, detailFull, detailLoading, minuteBucket);
    const configured = isHealthSuiteConfigured(suite);
    const active = isHealthSuiteActive(suite);

    if (sig !== ref.sig) {
      ref.sig = sig;
      const status = getEffectiveHealthStatus(suite);
      const desc = describeHealthSuite(suite);
      const classified = sortClassifiedMetrics(
        suite.metrics.map((m) => classifyHealthMetric(m, warnPct)),
      );
      const expl = explainHealthSuite(suite, classified, desc, freshness, warnPct);
      const totalV = getTotalViolations(suite);
      const counts = getExactViolationCounts(suite, totalV);
      ref.lastTotalViolations = totalV;

      setDataAttr(ref.box, 'status', status);
      setDataAttr(ref.box, 'active', active ? 'true' : 'false');
      setAttr(ref.icon, 'name', statusIcon(status));
      setChipTone(ref.icon, active ? statusTone(status) : 'neutral');
      setText(ref.title, desc.title);
      setAttr(ref.runBtn, 'aria-label', `${active ? 'Run' : 'Run once'} ${desc.title}`);

      setText(ref.stChip, statusLabel(status));
      setChipTone(ref.stChip, statusTone(status));
      setText(ref.gateChip, desc.gateLabel);
      setChipTone(ref.gateChip, desc.blocksLanding ? 'danger' : active && cleanStr(suite.gate).toLowerCase() === 'triage' ? 'info' : 'neutral');
      const showFreshChip = active && status !== 'pending';
      ref.freshChip.hidden = !showFreshChip;
      if (showFreshChip) {
        setText(ref.freshChip, freshness.label);
        setChipTone(ref.freshChip, freshness.tone);
        ref.freshChip.title = freshness.detail;
      }

      setText(ref.sub, `${desc.kindLabel} · ${desc.gateImpactLong} · ${desc.cadenceText} · ${sid}`);
      setText(ref.desc, desc.description);

      // Why callout + always-visible last_error
      setChipTone(ref.whyBox, expl.tone);
      setText(ref.whyHead, expl.heading);
      setText(ref.whyBody, expl.body);
      const whyNodes: HTMLElement[] = [ref.whyHead, ref.whyBody];
      if (expl.extraFailures.length > 0) {
        ref.whyExtras.replaceChildren(...expl.extraFailures.map((f) => el(doc, 'li', '', f)));
        whyNodes.push(ref.whyExtras);
      }
      if (expl.errorPreview) {
        setText(ref.errPreview, `Command error: ${expl.errorPreview}`);
        whyNodes.push(ref.errPreview);
        if (expl.hasMoreError && expl.errorFull) {
          setDisclosure(
            ref.errToggle,
            ui.errorExpanded,
            ui.errorExpanded ? 'Hide full error output' : 'Show full error output',
            ui.errorExpanded ? ref.errRaw.id : undefined,
          );
          whyNodes.push(ref.errToggle.btn);
          if (ui.errorExpanded) {
            setText(ref.errRaw, expl.errorFull);
            whyNodes.push(ref.errRaw);
          }
        }
      }
      syncChildren(ref.whyBox, whyNodes);

      const parts: HTMLElement[] = [ref.head, ref.sub, ref.desc, ref.whyBox];
      const isCompactPass = active && status === 'pass' && (classified.length > 0 || totalV > 0 || suite.history.length > 0);
      const showBody = !isCompactPass || ui.detailsExpanded;
      if (isCompactPass) {
        const summaryBits: string[] = [];
        if (classified.length > 0) summaryBits.push(plural(classified.length, 'check'));
        if (suite.history.length > 0) summaryBits.push(plural(suite.history.length, 'recent run'));
        if (totalV > 0) summaryBits.push(plural(totalV, 'finding'));
        const passTargetId = !ui.detailsExpanded
          ? undefined
          : classified.length > 0
            ? ref.checksList.id
            : totalV > 0
              ? ref.findingsList.id
              : ref.runsLog.id;
        setDisclosure(
          ref.passDetailsToggle,
          ui.detailsExpanded,
          ui.detailsExpanded ? 'Hide suite details' : `Inspect ${summaryBits.join(', ')}`,
          passTargetId,
        );
        parts.push(ref.passDetailsToggle.btn);
      }

      // Findings (promoted before checks on fail/error/warn so root cause is immediate)
      if (showBody && totalV > 0) {
        const sevTxt = counts
          ? formatSeverityBreakdown(counts)
          : `${formatNumber(suite.open_violations.length, { maxDecimals: 0 })} previewed`;
        const triageN = finiteOrNull(suite.open_triage_count) ?? 0;
        const triagePart =
          triageN > 0 || cleanStr(suite.gate).toLowerCase() === 'triage'
            ? ` · ${formatNumber(triageN, { maxDecimals: 0 })} in triage`
            : '';
        setText(ref.findingsHead, `Findings · ${formatNumber(totalV, { maxDecimals: 0 })} open (${sevTxt})${triagePart}`);

        const fNodes: HTMLElement[] = [ref.findingsHead];
        const gates = suite.violation_gates ?? [];
        if (gates.length > 1) {
          const shownGates = ui.findingsExpanded ? gates : gates.slice(0, 4);
          const gateTxt = shownGates
            .map((g) => `${formatGateLabel(g.gate_id)} (${g.total})`)
            .join(' · ');
          const extraG = gates.length - shownGates.length;
          setText(
            ref.findingsRules,
            `By rule: ${gateTxt}${extraG > 0 ? ` · +${plural(extraG, 'more rule')}` : ''}`,
          );
          fNodes.push(ref.findingsRules);
        }

        const parsed = suite.open_violations
          .map((v, idx) => ({ pv: parseHealthViolation(v), idx }))
          .sort((a, b) => severityRank(a.pv.severity) - severityRank(b.pv.severity) || a.idx - b.idx)
          .map((x) => x.pv);
        const initialN = status === 'fail' || status === 'error' ? INITIAL_FAIL_FINDINGS : status === 'warn' ? INITIAL_WARN_FINDINGS : 0;
        const wantN = ui.findingsExpanded ? ui.findingsLimit : initialN;
        const visible = parsed.slice(0, wantN);
        if (visible.length > 0) {
          ref.findingsList.replaceChildren(...visible.map((pv) => buildViolationRow(doc, pv, nowMs)));
          fNodes.push(ref.findingsList);
        }

        if (ui.findingsExpanded && visible.length < totalV) {
          const note =
            detailLoading && parsed.length < totalV
              ? `Loading all ${formatNumber(totalV, { maxDecimals: 0 })} findings…`
              : parsed.length < totalV
                ? `Showing ${visible.length} of ${totalV} findings (${parsed.length} loaded in preview).`
                : `Showing ${visible.length} of ${totalV} findings.`;
          setText(ref.findingsStatus, note);
          fNodes.push(ref.findingsStatus);
        }

        const actionBtns: HTMLElement[] = [];
        if (totalV > initialN) {
          const openLabel = counts
            ? `Show all ${plural(totalV, 'finding')} (${sevTxt})`
            : `Show all ${plural(totalV, 'finding')}`;
          setDisclosure(
            ref.findingsToggle,
            ui.findingsExpanded,
            ui.findingsExpanded ? 'Collapse findings' : openLabel,
            visible.length > 0 ? ref.findingsList.id : undefined,
          );
          actionBtns.push(ref.findingsToggle.btn);
        }
        if (ui.findingsExpanded && visible.length < totalV && !(detailLoading && parsed.length <= visible.length)) {
          const rem = Math.min(FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE, totalV - visible.length);
          const needLoad = parsed.length <= visible.length && parsed.length < totalV;
          setText(
            ref.findingsMoreBtn,
            needLoad ? `Load remaining ${totalV - parsed.length}` : `Show ${rem} more`,
          );
          actionBtns.push(ref.findingsMoreBtn);
        }
        if (actionBtns.length > 0) {
          syncChildren(ref.findingsActions, actionBtns);
          fNodes.push(ref.findingsActions);
        }
        syncChildren(ref.findingsSec, fNodes);
        parts.push(ref.findingsSec);
      }

      // Checks (failing always shown first, warning next, passing compactly expandable)
      if (showBody && classified.length > 0) {
        const failM = classified.filter((m) => m.state === 'over_limit');
        const warnM = classified.filter((m) => m.state === 'at_limit' || m.state === 'near_limit');
        const passM = classified.filter(
          (m) => m.state === 'within_limit' || m.state === 'at_goal' || m.state === 'unbounded',
        );
        const atLimitN = warnM.filter((m) => m.state === 'at_limit').length;
        const nearLimitN = warnM.length - atLimitN;
        const atGoalN = passM.filter((m) => m.state === 'at_goal').length;
        const offGoalN = passM.filter(
          (m) => m.state === 'within_limit' && finiteOrNull(m.metric.baseline) === null,
        ).length;
        const observedN = passM.filter((m) => m.state === 'unbounded').length;
        const withinLimitN = passM.length - atGoalN - offGoalN - observedN;
        const allPassBounded = offGoalN === 0 && observedN === 0;

        const cBits: string[] = [];
        if (failM.length > 0) cBits.push(`${failM.length} past limit`);
        if (atLimitN > 0) cBits.push(`${atLimitN} at limit`);
        if (nearLimitN > 0) cBits.push(`${nearLimitN} near limit`);
        if (passM.length > 0) {
          if (allPassBounded) {
            cBits.push(atGoalN === passM.length ? `${passM.length} at goal` : `${passM.length} passing`);
          } else {
            if (offGoalN > 0) cBits.push(`${offGoalN} off goal`);
            if (withinLimitN > 0) cBits.push(`${withinLimitN} within limit`);
            if (atGoalN > 0) cBits.push(`${atGoalN} at goal`);
            if (observedN > 0) cBits.push(`${observedN} observed`);
          }
        }
        setText(ref.checksHead, `Checks · ${classified.length} total (${cBits.join(' · ')})`);

        const cNodes: HTMLElement[] = [ref.checksHead];
        if (failM.length + warnM.length > 0) {
          const warnCap = ui.warnChecksExpanded
            ? warnM.length
            : Math.max(0, INITIAL_CHECKS_SHOWN - failM.length);
          const primary = [...failM, ...warnM.slice(0, warnCap)];
          ref.checksList.replaceChildren(...primary.map((cm) => buildMetricRow(doc, cm)));
          cNodes.push(ref.checksList);

          const hiddenWarn = warnM.length - Math.max(0, INITIAL_CHECKS_SHOWN - failM.length);
          if (hiddenWarn > 0) {
            setDisclosure(
              ref.warnChecksToggle,
              ui.warnChecksExpanded,
              ui.warnChecksExpanded
                ? `Hide ${plural(hiddenWarn, 'check')} near/at limit`
                : `Show ${plural(hiddenWarn, 'more check')} near/at limit`,
              ref.checksList.id,
            );
            cNodes.push(ref.warnChecksToggle.btn);
          }
          if (passM.length > 0) {
            const previewNames = passM
              .slice(0, 2)
              .map((m) => m.meta.title)
              .join(', ');
            const nameTail = passM.length > 2 ? ', …' : '';
            const passLabel = allPassBounded ? 'passing check' : 'other check';
            setDisclosure(
              ref.passChecksToggle,
              ui.passChecksExpanded,
              ui.passChecksExpanded
                ? `Hide ${plural(passM.length, passLabel)}`
                : `Show ${plural(passM.length, passLabel)}: ${previewNames}${nameTail}`,
              ui.passChecksExpanded ? ref.passChecksList.id : undefined,
            );
            cNodes.push(ref.passChecksToggle.btn);
            if (ui.passChecksExpanded) {
              ref.passChecksList.replaceChildren(...passM.map((cm) => buildMetricRow(doc, cm)));
              cNodes.push(ref.passChecksList);
            }
          }
        } else {
          const shown = ui.passChecksExpanded ? passM : passM.slice(0, INITIAL_CHECKS_SHOWN);
          ref.checksList.replaceChildren(...shown.map((cm) => buildMetricRow(doc, cm)));
          cNodes.push(ref.checksList);
          if (passM.length > INITIAL_CHECKS_SHOWN) {
            const extra = passM.length - INITIAL_CHECKS_SHOWN;
            const extraLabel = allPassBounded ? 'passing check' : 'check';
            setDisclosure(
              ref.passChecksToggle,
              ui.passChecksExpanded,
              ui.passChecksExpanded
                ? `Hide ${plural(extra, extraLabel)}`
                : `Show ${plural(extra, `more ${extraLabel}`)}`,
              ref.checksList.id,
            );
            cNodes.push(ref.passChecksToggle.btn);
          }
        }
        syncChildren(ref.checksSec, cNodes);
        parts.push(ref.checksSec);
      }

      // Recent runs strip (uniform-height status cells) + expandable run log
      if (showBody && suite.history.length > 0) {
        const totalH = Math.max(finiteOrNull(suite.history_count) ?? 0, suite.history.length);
        const strip = suite.history.slice(-FLYWHEEL_HEALTH_RUN_STRIP_COUNT);
        ref.lastStripFirst = strip[0] ?? null;
        ref.lastStripLast = strip[strip.length - 1] ?? null;
        ref.lastStripLen = strip.length;

        const countsTxt = summarizeRunCounts(strip);
        const headTxt =
          strip.length === 1
            ? 'Recent runs · 1 run recorded'
            : totalH > strip.length
              ? `Recent runs · last ${strip.length} of ${totalH} (oldest → latest)`
              : `Recent runs · last ${strip.length} (oldest → latest)`;
        setText(ref.runsHeadLeft, headTxt);
        setText(ref.runsHeadRight, countsTxt);
        setAttr(ref.runsStrip, 'aria-label', `${desc.title}: ${headTxt}, ${countsTxt}`);

        const bars: HTMLElement[] = [];
        for (let i = 0; i < strip.length; i++) {
          const pt = strip[i]!;
          const pst = getHistoryPointStatus(pt);
          const bar = el(doc, 'span', 'fw-health-bar');
          bar.dataset['status'] = pst;
          if (i === strip.length - 1) bar.dataset['latest'] = 'true';
          bar.title = `${statusLabel(pst)} · ${formatAge(Math.max(0, nowMs - pt.ts_ms))} · ${plural(pt.violation_count, 'finding')} · ${formatRunDuration(pt.duration_ms)} · ${formatHealthTrigger(pt.trigger)}`;
          bars.push(bar);
        }
        ref.runsStrip.replaceChildren(...bars);

        const logCount = ui.runsShowAll ? suite.history.length : strip.length;
        setDisclosure(
          ref.runsToggle,
          ui.runsExpanded,
          ui.runsExpanded ? 'Hide run history' : `Inspect ${plural(strip.length, 'recent run')}`,
          ref.runsLog.id,
        );
        ref.runsLog.hidden = !ui.runsExpanded;
        if (ui.runsExpanded) {
          const slice = suite.history.slice(-logCount).reverse();
          const fallbackNote = expl.errorPreview || (status === 'fail' ? expl.body : null);
          ref.runsLog.replaceChildren(
            ...slice.map((pt, idx) =>
              buildRunLogRow(doc, pt, nowMs, idx === 0, fallbackNote, totalV),
            ),
          );
        }
        const canShowMoreRuns = ui.runsExpanded && logCount < totalH;
        ref.runsMoreBtn.hidden = !canShowMoreRuns;
        if (canShowMoreRuns) {
          setText(
            ref.runsMoreBtn,
            detailLoading && suite.history.length <= logCount
              ? `Loading ${totalH} runs…`
              : `Show all ${totalH} saved runs`,
          );
          setBoolAttr(ref.runsMoreBtn, 'disabled', detailLoading && suite.history.length <= logCount);
        }
        parts.push(ref.runsSec);
      } else {
        ref.lastStripFirst = null;
        ref.lastStripLast = null;
        ref.lastStripLen = 0;
      }

      parts.push(ref.foot);
      syncChildren(ref.box, parts);
    }

    // Cheap, no-op-when-unchanged live age & button updates.
    if (ref.lastStripFirst && ref.lastStripLast) {
      const first = ref.lastStripFirst;
      const last = ref.lastStripLast;
      const lastCount =
        last.violation_count !== ref.lastTotalViolations
          ? `${formatNumber(last.violation_count, { maxDecimals: 0 })} reported`
          : plural(last.violation_count, 'finding');
      const lastTxt = `${formatAge(Math.max(0, nowMs - last.ts_ms))} · ${lastCount} · ${formatRunDuration(last.duration_ms)}`;
      if (ref.lastStripLen === 1) {
        setText(ref.runsAxisLeft, `Latest: ${lastTxt}`);
        setText(ref.runsAxisRight, '');
      } else {
        setText(
          ref.runsAxisLeft,
          `${formatAge(Math.max(0, nowMs - first.ts_ms))} · ${plural(first.violation_count, 'finding')}`,
        );
        setText(ref.runsAxisRight, `Latest ${lastTxt}`);
      }
    }

    const footParts: string[] = [];
    const runAt = finiteOrNull(suite.last_run_at_ms);
    if (runAt !== null && runAt > 0) {
      footParts.push(`Ran ${formatAge(Math.max(0, nowMs - runAt))}`);
      const durMs =
        finiteOrNull(suite.last_duration_ms) ??
        finiteOrNull(suite.history[suite.history.length - 1]?.duration_ms);
      if (durMs !== null) footParts.push(`took ${formatRunDuration(durMs)}`);
      if (cleanStr(suite.last_trigger)) footParts.push(formatHealthTrigger(suite.last_trigger));
      footParts.push(freshness.revisionText);
    } else {
      footParts.push('Never run');
    }
    if (configured && finiteOrNull(suite.timeout_secs) !== null) {
      footParts.push(`timeout ${suite.timeout_secs}s`);
    }
    setText(ref.footMeta, footParts.join(' · '));

    ref.runBtn.hidden = !configured;
    if (configured) {
      const idleLabel = active ? 'Run' : 'Run once';
      const wantLabel = running === sid ? 'Running…' : idleLabel;
      if (ref.runLabel.data !== wantLabel) ref.runLabel.data = wantLabel;
      setBoolAttr(ref.runBtn, 'disabled', running !== null);
    }
    return ref.box;
  }

  render(input: FlywheelHealthRenderInput): void {
    this._lastInput = input;
    const { card, doc, nowMs, data: h, unavailable, error, runningSuite, detailLoading } = input;
    if (unavailable && !h && !error) {
      card.hidden = true;
      return;
    }
    card.hidden = false;

    const sh = this._ensureShell(doc);
    const suites: readonly FlywheelHealthSuite[] = h && Array.isArray(h.suites) ? h.suites : [];
    const hasErr = Boolean(error);
    if (hasErr) setText(sh.errBanner, error!);

    if (suites.length === 0) {
      setDataAttr(card, 'priority', hasErr ? 'high' : null);
      setDataAttr(card, 'collapsed', hasErr ? 'false' : 'true');
      setText(sh.emptyMeta, h ? 'No suites configured' : 'Loading…');
      syncChildren(card, hasErr ? [sh.emptyHead, sh.errBanner] : [sh.emptyHead]);
      return;
    }

    const warnPct = normalizeWarnPct(h?.ratchet_warn_pct ?? 80);
    const currentPromotedRev =
      posRevOrNull(h?.current_promoted_rev) ?? posRevOrNull(input.fallbackPromotedRev);
    const detailFull = h?.detail_full === true;
    const ov = summarizeHealthOverview(suites, hasErr, h?.enabled !== false);

    setDataAttr(card, 'priority', ov.hasIssue ? 'high' : null);
    const expanded = this._expanded !== null ? this._expanded : ov.hasIssue;
    setDataAttr(card, 'collapsed', expanded ? 'false' : 'true');
    setAttr(sh.toggleBtn, 'aria-expanded', String(expanded));
    setAttr(sh.chev, 'name', expanded ? 'chevron-down' : 'chevron-right');
    setText(sh.summary, ov.badgeText);
    setChipTone(sh.summary, ov.badgeTone);

    if (h && h.open_triage_count > 0) {
      setText(sh.triageChip, `${h.open_triage_count} open triage`);
      sh.triageChip.hidden = false;
    } else {
      sh.triageChip.hidden = true;
    }

    const allTxt = runningSuite === '__all__' ? 'Running…' : 'Run All';
    if (sh.runAllLabel.data !== allTxt) sh.runAllLabel.data = allTxt;
    setBoolAttr(sh.runAllBtn, 'disabled', runningSuite !== null || ov.active.length === 0);

    if (!expanded) {
      syncChildren(card, hasErr ? [sh.head, sh.errBanner] : [sh.head]);
      return;
    }

    // Overview verdict, freshness/revision, segmented status bar, and explicit legend/key.
    setText(sh.verdictEl, ov.verdictText);
    const metaParts: string[] = [];
    if (ov.latestRunAtMs !== null) {
      metaParts.push(`Last checked ${formatAge(Math.max(0, nowMs - ov.latestRunAtMs))}`);
      if (ov.oldestRunAtMs !== null && ov.latestRunAtMs - ov.oldestRunAtMs >= 120_000) {
        metaParts.push(`oldest active run ${formatAge(Math.max(0, nowMs - ov.oldestRunAtMs))}`);
      }
    } else if (ov.active.length > 0) {
      metaParts.push('No active suite has run yet');
    }
    if (currentPromotedRev !== null) {
      metaParts.push(`Live promoted rev ${currentPromotedRev}`);
    }
    if (ov.inactive.length > 0) {
      const inactParts: string[] = [];
      if (ov.retiredCount > 0) inactParts.push(`${ov.retiredCount} retired`);
      if (ov.disabledCount > 0) inactParts.push(`${ov.disabledCount} disabled`);
      metaParts.push(`${inactParts.join(', ')} excluded`);
    }
    setText(sh.metaEl, metaParts.join(' · '));
    sh.metaEl.hidden = metaParts.length === 0;

    const hasActive = ov.active.length > 0;
    sh.segBar.hidden = !hasActive;
    sh.legend.hidden = !hasActive;
    if (hasActive) {
      const setSeg = (seg: HTMLElement, n: number): void => {
        seg.hidden = n === 0;
        if (n > 0) seg.style.setProperty('--_weight', String(n));
      };
      setSeg(sh.segFail, ov.failCount);
      setSeg(sh.segWarn, ov.warnCount);
      setSeg(sh.segPass, ov.passCount);
      setSeg(sh.segPending, ov.pendingCount);
      const failLbl =
        ov.errorCount > 0 && ov.errorCount === ov.failCount
          ? plural(ov.failCount, 'run error')
          : `${ov.failCount} failed`;
      setText(sh.legFail, failLbl);
      setText(sh.legWarn, `${ov.warnCount} warning`);
      setText(sh.legPass, `${ov.passCount} passing`);
      setText(sh.legPending, `${ov.pendingCount} not run`);
      setText(sh.legTotal, `(${plural(ov.active.length, 'active suite')})`);
      setAttr(
        sh.segBar,
        'aria-label',
        `Active suite breakdown: ${failLbl}, ${ov.warnCount} warning, ${ov.passCount} passing, ${ov.pendingCount} not run out of ${ov.active.length}.`,
      );
    }

    const warnRule =
      warnPct < 100
        ? `Warn = ≥${warnPct}% of goal-to-limit span (tick mark on each bar) or open warnings`
        : 'Warn = open warnings reported';
    setText(
      sh.keyEl,
      `How to read: Fail = past limit, failing rule check, or run error (striped cell) · ${warnRule} · Pass = within limit & clean · Limit = ratchet cap (must not worsen) · Goal = long-term target.`,
    );

    const seen = new Set<string>();
    const renderList = (list: readonly FlywheelHealthSuite[]): HTMLElement[] =>
      list.map((s) => {
        seen.add(s.suite_id);
        return this._renderSuite(
          doc,
          s,
          nowMs,
          warnPct,
          currentPromotedRev,
          detailFull,
          detailLoading,
          runningSuite,
        );
      });

    const cardNodes: HTMLElement[] = [sh.head];
    if (hasErr) cardNodes.push(sh.errBanner);
    cardNodes.push(sh.overview);

    const mountGroup = (grp: HealthGroupRefs, label: string, list: readonly FlywheelHealthSuite[]): void => {
      if (list.length === 0) return;
      setText(grp.title, `${label} (${list.length})`);
      setDataAttr(grp.grid, 'single', list.length === 1 ? 'true' : null);
      syncChildren(grp.grid, renderList(list));
      cardNodes.push(grp.wrap);
    };

    mountGroup(sh.attentionGroup, 'Needs attention', ov.attention);
    mountGroup(sh.passingGroup, 'Passing', ov.passing);
    mountGroup(sh.pendingGroup, 'Not run yet', ov.pending);

    if (ov.inactive.length > 0) {
      for (const s of ov.inactive) seen.add(s.suite_id);
      const grpLabel =
        ov.retiredCount > 0 && ov.disabledCount === 0
          ? `Retired suites (${ov.retiredCount}) — excluded from active status`
          : ov.disabledCount > 0 && ov.retiredCount === 0
            ? `Disabled suites (${ov.disabledCount}) — excluded from active status`
            : `Retired & disabled suites (${ov.inactive.length}) — excluded from active status`;
      setDisclosure(
        sh.inactiveToggle,
        this._inactiveExpanded,
        grpLabel,
        this._inactiveExpanded ? sh.inactiveGrid.id : undefined,
      );
      if (this._inactiveExpanded) {
        setDataAttr(sh.inactiveGrid, 'single', ov.inactive.length === 1 ? 'true' : null);
        syncChildren(sh.inactiveGrid, renderList(ov.inactive));
        syncChildren(sh.inactiveWrap, [sh.inactiveToggle.btn, sh.inactiveNote, sh.inactiveGrid]);
      } else {
        syncChildren(sh.inactiveWrap, [sh.inactiveToggle.btn]);
      }
      cardNodes.push(sh.inactiveWrap);
    }

    if (this._suiteRefs.size > MAX_CACHED_SUITE_REFS) {
      for (const k of this._suiteRefs.keys()) {
        if (!seen.has(k)) {
          this._suiteRefs.delete(k);
          this._suiteUi.delete(k);
        }
      }
    }
    syncChildren(card, cardNodes);
  }
}
