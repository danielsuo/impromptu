// Shared DOM helpers, Run History detail view (with nested CallTraceEntry tree),
// and Create/Edit Automation form for packages/automations/ui (specs/automations.md).

import type { BadgeTone, BadgeVariant, ImpBadge } from '@imp/components/badge';
import type { ButtonTone, ButtonVariant, ImpButton } from '@imp/components/button';
import type { CalloutTone, ImpCallout } from '@imp/components/callout';
import type { ImpField } from '@imp/components/field';
import type { IconName, ImpIcon } from '@imp/components/icon';
import type { ImpInput, InputType, InputValueDetail } from '@imp/components/input';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import type { ImpStateCard, StateCardKind } from '@imp/components/state_card';
import type { ImpSwitch, SwitchChangeDetail } from '@imp/components/switch';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import type { ImpTextarea, TextareaValueDetail } from '@imp/components/textarea';
import {
  MISSING_VALUE,
  formatCount,
  formatDate,
  formatDuration,
  formatRelativeTime,
} from '@imp/core/format';
import {
  type AutomationDraft,
  type AutomationRecord,
  type AutomationRunRecord,
  type AutomationValidationError,
  type BudgetUsage,
  type CallError,
  type CallTraceEntry,
  type CallableKind,
  MAX_DEPTH,
  MAX_TIMEOUT_S,
  MAX_TITLE_CHARS,
  MIN_TIMEOUT_S,
  type SourceKind,
  callStatusMeta,
  classifyDoMode,
  classifyWhenMode,
  formatJsonPreview,
  hasNonDefaultAdvanced,
  sourceLabel,
  sourceTone,
  summarizeSource,
  whenDecisionMeta,
} from './automations_model.js';

const SOURCE_OPTIONS: readonly SelectOption[] = [
  { value: 'cron', label: 'Cron schedule (cron)', description: '5-field timer with IANA time zone' },
  { value: 'store_event', label: 'Store event (store_event)', description: 'Live SSE / store.emit push' },
  { value: 'git_commit', label: 'Git commit (git_commit)', description: 'Repository push or commit hook' },
  { value: 'webhook', label: 'Webhook (webhook)', description: 'Authenticated inbound signal' },
  { value: 'conversation', label: 'Conversation (conversation)', description: 'In-turn trigger invoked by the live agent' },
  { value: 'manual', label: 'Manual (manual)', description: 'Run now from Chat, UI, or CLI only' },
];

export function mkEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const el = doc.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
}

export function mkIcon(doc: Document, name: IconName, size: 'sm' | 'md' = 'sm'): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('size', size);
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

export function mkBadge(
  doc: Document,
  text: string,
  opts?: {
    readonly tone?: BadgeTone;
    readonly variant?: BadgeVariant;
    readonly dot?: boolean;
    readonly part?: string;
    readonly cls?: string;
    readonly title?: string;
  },
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('size', 'sm');
  b.setAttribute('variant', opts?.variant ?? 'soft');
  b.setAttribute('tone', opts?.tone ?? 'neutral');
  if (opts?.dot) b.setAttribute('dot', '');
  if (opts?.part) b.dataset['part'] = opts.part;
  if (opts?.cls) b.className = opts.cls;
  if (opts?.title) b.setAttribute('title', opts.title);
  b.textContent = text;
  return b;
}

export function mkButton(
  doc: Document,
  label: string,
  opts: {
    readonly variant?: ButtonVariant;
    readonly tone?: ButtonTone;
    readonly action?: string;
    readonly cls?: string;
    readonly disabled?: boolean;
    readonly loading?: boolean;
    readonly title?: string;
    readonly ariaLabel?: string;
    readonly onPress: () => void;
  },
): ImpButton {
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.setAttribute('size', 'sm');
  btn.setAttribute('variant', opts.variant ?? 'secondary');
  if (opts.tone) btn.setAttribute('tone', opts.tone);
  if (opts.action) btn.dataset['action'] = opts.action;
  if (opts.cls) btn.className = opts.cls;
  if (opts.disabled) btn.setAttribute('disabled', '');
  if (opts.loading) btn.setAttribute('loading', '');
  if (opts.title) btn.setAttribute('title', opts.title);
  if (opts.ariaLabel) btn.setAttribute('aria-label', opts.ariaLabel);
  btn.textContent = label;
  btn.addEventListener('imp-action', (ev) => {
    ev.stopPropagation();
    if (!btn.hasAttribute('disabled') && !btn.hasAttribute('loading')) opts.onPress();
  });
  return btn;
}

export function mkStateCard(
  doc: Document,
  kind: StateCardKind,
  title: string,
  description: string,
  opts?: { readonly icon?: IconName; readonly action?: ImpButton },
): ImpStateCard {
  const sc = doc.createElement('imp-state-card') as ImpStateCard;
  sc.setAttribute('kind', kind);
  sc.setAttribute('title', title);
  sc.setAttribute('description', description);
  if (opts?.icon) sc.setAttribute('icon', opts.icon);
  if (opts?.action) {
    const wrap = mkEl(doc, 'div', 'auto-state-actions');
    wrap.dataset['slot'] = 'actions';
    wrap.append(opts.action);
    sc.append(wrap);
  }
  return sc;
}

export function mkCallout(
  doc: Document,
  tone: CalloutTone,
  title: string,
  bodyText: string,
  action?: ImpButton,
): ImpCallout {
  const c = doc.createElement('imp-callout') as ImpCallout;
  c.setAttribute('tone', tone);
  c.setAttribute('title', title);
  const row = mkEl(doc, 'div', 'auto-callout-row');
  row.append(mkEl(doc, 'span', 'auto-callout-text', bodyText));
  if (action) row.append(action);
  c.append(row);
  return c;
}

function mkField(
  doc: Document,
  label: string,
  control: HTMLElement,
  opts?: {
    readonly hint?: string;
    readonly error?: string;
    readonly required?: boolean;
    readonly fieldKey?: string;
  },
): ImpField {
  const f = doc.createElement('imp-field') as ImpField;
  f.setAttribute('label', label);
  if (opts?.hint) f.setAttribute('hint', opts.hint);
  if (opts?.error) f.setAttribute('error', opts.error);
  if (opts?.required) f.setAttribute('required', '');
  if (opts?.fieldKey) f.dataset['field'] = opts.fieldKey;
  f.append(control);
  return f;
}

function mkInput(
  doc: Document,
  opts: {
    readonly name: string;
    readonly value: string;
    readonly type?: InputType;
    readonly placeholder?: string;
    readonly min?: number;
    readonly max?: number;
    readonly maxLength?: number;
    readonly disabled?: boolean;
    readonly invalid?: boolean;
    readonly initialFocus?: boolean;
    readonly ariaLabel?: string;
    readonly onInput: (value: string) => void;
  },
): ImpInput {
  const inp = doc.createElement('imp-input') as ImpInput;
  inp.setAttribute('size', 'sm');
  inp.setAttribute('name', opts.name);
  inp.setAttribute('type', opts.type ?? 'text');
  inp.setAttribute('value', opts.value);
  inp.value = opts.value;
  if (opts.placeholder) inp.setAttribute('placeholder', opts.placeholder);
  if (opts.min !== undefined) inp.setAttribute('min', String(opts.min));
  if (opts.max !== undefined) inp.setAttribute('max', String(opts.max));
  if (opts.maxLength !== undefined) inp.setAttribute('maxlength', String(opts.maxLength));
  if (opts.disabled) inp.setAttribute('disabled', '');
  if (opts.invalid) inp.setAttribute('invalid', '');
  if (opts.initialFocus) inp.dataset['initialFocus'] = '';
  if (opts.ariaLabel) inp.setAttribute('aria-label', opts.ariaLabel);
  inp.addEventListener('imp-input', (ev) => {
    const val = (ev as CustomEvent<InputValueDetail>).detail?.value;
    opts.onInput(typeof val === 'string' ? val : inp.value);
  });
  return inp;
}

function mkTextarea(
  doc: Document,
  opts: {
    readonly name: string;
    readonly value: string;
    readonly rows?: number;
    readonly placeholder?: string;
    readonly mono?: boolean;
    readonly disabled?: boolean;
    readonly invalid?: boolean;
    readonly ariaLabel?: string;
    readonly onInput: (value: string) => void;
  },
): ImpTextarea {
  const ta = doc.createElement('imp-textarea') as ImpTextarea;
  ta.setAttribute('name', opts.name);
  ta.setAttribute('rows', String(opts.rows ?? 4));
  ta.setAttribute('value', opts.value);
  ta.value = opts.value;
  if (opts.placeholder) ta.setAttribute('placeholder', opts.placeholder);
  if (opts.mono) {
    ta.className = 'auto-mono-input';
    ta.setAttribute('spellcheck', 'false');
  }
  if (opts.disabled) ta.setAttribute('disabled', '');
  if (opts.invalid) ta.setAttribute('invalid', '');
  if (opts.ariaLabel) ta.setAttribute('aria-label', opts.ariaLabel);
  ta.addEventListener('imp-input', (ev) => {
    const val = (ev as CustomEvent<TextareaValueDetail>).detail?.value;
    opts.onInput(typeof val === 'string' ? val : ta.value);
  });
  return ta;
}

function mkSwitchRow(
  doc: Document,
  opts: {
    readonly name: string;
    readonly label: string;
    readonly hint: string;
    readonly checked: boolean;
    readonly disabled?: boolean;
    readonly onChange: (checked: boolean) => void;
  },
): HTMLElement {
  const row = mkEl(doc, 'div', 'auto-switch-row');
  const text = mkEl(doc, 'div', 'auto-switch-text');
  text.append(
    mkEl(doc, 'span', 'auto-switch-label', opts.label),
    mkEl(doc, 'span', 'auto-switch-hint', opts.hint),
  );
  const sw = doc.createElement('imp-switch') as ImpSwitch;
  sw.setAttribute('size', 'sm');
  sw.setAttribute('name', opts.name);
  sw.setAttribute('aria-label', opts.label);
  sw.checked = opts.checked;
  if (opts.checked) sw.setAttribute('checked', '');
  if (opts.disabled) sw.setAttribute('disabled', '');
  sw.addEventListener('imp-change', (ev) => {
    const detail = (ev as CustomEvent<SwitchChangeDetail>).detail;
    opts.onChange(typeof detail?.checked === 'boolean' ? detail.checked : Boolean(sw.checked));
  });
  row.append(text, sw);
  return row;
}

function formatUsageSummary(u: BudgetUsage): string {
  const parts: string[] = [];
  if (u.tokens > 0) parts.push(`${formatCount(u.tokens)} tok`);
  if (u.steps > 0) parts.push(`${formatCount(u.steps)} ${u.steps === 1 ? 'step' : 'steps'}`);
  if (u.agents > 0) parts.push(`${formatCount(u.agents)} ${u.agents === 1 ? 'agent' : 'agents'}`);
  if (u.repairs > 0) parts.push(`${formatCount(u.repairs)} ${u.repairs === 1 ? 'repair' : 'repairs'}`);
  return parts.join(' · ');
}

function renderCallError(doc: Document, label: string, err: CallError): HTMLElement {
  const box = mkEl(doc, 'div', 'auto-run-error');
  box.dataset['part'] = 'call-error';
  const head = mkEl(doc, 'div', 'auto-run-error-head');
  head.append(
    mkEl(doc, 'span', 'auto-run-error-label', label),
    mkEl(doc, 'code', 'auto-mono', err.code),
  );
  box.append(head, mkEl(doc, 'p', 'auto-run-error-msg', err.message));
  if (err.denied_tools.length > 0) {
    box.append(
      mkEl(doc, 'p', 'auto-run-error-msg', `Denied tools: ${err.denied_tools.join(', ')}`),
    );
  }
  return box;
}

function countTraceNodes(entries: readonly CallTraceEntry[]): number {
  let total = 0;
  for (const entry of entries) total += 1 + countTraceNodes(entry.children);
  return total;
}

function renderTraceList(doc: Document, entries: readonly CallTraceEntry[], depth: number): HTMLElement {
  const list = mkEl(doc, 'ul', depth === 0 ? 'auto-trace-list' : 'auto-trace-list is-nested');
  for (const entry of entries) {
    const li = mkEl(doc, 'li', 'auto-trace-item');
    li.dataset['part'] = 'trace-node';
    li.dataset['runId'] = entry.run_id;
    li.dataset['depth'] = String(depth);

    const line = mkEl(doc, 'div', 'auto-trace-line');
    const st = callStatusMeta(entry.status);
    line.append(
      mkIcon(doc, entry.kind === 'agent' ? 'bot' : 'code', 'sm'),
      mkBadge(doc, entry.kind === 'agent' ? 'Agent' : 'Program', {
        tone: entry.kind === 'agent' ? 'info' : 'neutral',
        variant: 'soft',
      }),
      mkBadge(doc, st.label, { tone: st.tone, variant: 'outline' }),
      mkEl(doc, 'span', 'auto-trace-dur', formatDuration(entry.duration_ms)),
      mkEl(doc, 'span', 'auto-trace-meta', `rem depth ${entry.remaining_depth}`),
    );
    if (entry.error_code) {
      line.append(mkEl(doc, 'code', 'auto-trace-err', entry.error_code));
    }
    line.append(mkEl(doc, 'code', 'auto-trace-id', entry.run_id));
    li.append(line);

    if (entry.children.length > 0) {
      li.append(renderTraceList(doc, entry.children, depth + 1));
    }
    if (entry.truncated) {
      li.append(mkEl(doc, 'p', 'auto-trace-trunc', 'Nested trace truncated at depth limit.'));
    }
    list.append(li);
  }
  return list;
}

function renderRunCard(doc: Document, run: AutomationRunRecord, nowMs: number): HTMLElement {
  const b = run.body;
  const card = mkEl(doc, 'article', 'auto-run-card');
  card.dataset['part'] = 'run-card';
  card.dataset['runId'] = b.run_id;
  card.dataset['whenDecision'] = b.when_decision;
  card.dataset['doStatus'] = b.do_status;

  const head = mkEl(doc, 'div', 'auto-run-head');
  const badges = mkEl(doc, 'div', 'auto-run-badges');
  const wm = whenDecisionMeta(b.when_decision);
  const dm = callStatusMeta(b.do_status);
  badges.append(
    mkBadge(doc, `when: ${wm.label}`, { tone: wm.tone, part: 'run-when-badge' }),
    mkBadge(doc, `do: ${dm.label}`, {
      tone: dm.tone,
      variant: b.do_status === 'skipped' ? 'outline' : 'soft',
      part: 'run-do-badge',
    }),
  );
  if (b.disabled_after_run) {
    badges.append(mkBadge(doc, 'Auto-paused', { tone: 'warn', variant: 'outline' }));
  }

  const timing = mkEl(doc, 'div', 'auto-run-timing');
  const dur = mkEl(doc, 'span', 'auto-run-dur', formatDuration(b.duration_ms));
  dur.dataset['field'] = 'duration-ms';
  dur.setAttribute('title', `${b.duration_ms} ms`);
  const ts = b.finished_at_ms || b.started_at_ms;
  const when = mkEl(doc, 'time', 'auto-run-time', formatRelativeTime(ts, { now: nowMs }));
  when.setAttribute('datetime', formatDate(ts, { style: 'iso' }));
  when.setAttribute('title', formatDate(ts, { style: 'iso' }));
  timing.append(dur, mkEl(doc, 'span', 'auto-sep', '·'), when);
  head.append(badges, timing);
  card.append(head);

  // `when` evaluation verdict (always auditable, including skipped runs).
  if (b.when_verdict || b.when_decision === 'skipped_self_run') {
    const whenBlock = mkEl(doc, 'div', 'auto-run-block');
    whenBlock.dataset['part'] = 'run-when';
    const reasonText =
      b.when_verdict?.reason ||
      (b.when_decision === 'skipped_self_run'
        ? 'Skipped self-originated event (ignore_self_runs).'
        : MISSING_VALUE);
    const reason = mkEl(doc, 'p', 'auto-run-reason', reasonText);
    reason.dataset['field'] = 'when-reason';
    whenBlock.append(reason);

    if (b.when_verdict && !b.when_verdict.fire && b.when_verdict.next_check_after_s !== undefined) {
      const secs = b.when_verdict.next_check_after_s;
      const backoff = mkEl(
        doc,
        'p',
        'auto-run-backoff',
        `Next check after ${formatCount(secs)}s (${formatDuration(secs * 1000)})`,
      );
      backoff.dataset['field'] = 'next-check-after-s';
      whenBlock.append(backoff);
    }
    card.append(whenBlock);
  }
  if (b.when_error) {
    card.append(renderCallError(doc, 'when error', b.when_error));
  }

  // `do` outcome (never fabricated on skipped runs).
  if (b.do_error) {
    card.append(renderCallError(doc, 'do error', b.do_error));
  }
  if (b.do_output !== undefined) {
    const outWrap = mkEl(doc, 'div', 'auto-run-block');
    outWrap.dataset['part'] = 'run-do-output';
    outWrap.append(mkEl(doc, 'span', 'auto-run-label', 'Output'));
    const pre = mkEl(doc, 'pre', 'auto-code', formatJsonPreview(b.do_output));
    pre.dataset['field'] = 'do-output';
    outWrap.append(pre);
    card.append(outWrap);
  }

  if (b.evidence_blobs.length > 0) {
    const evWrap = mkEl(doc, 'div', 'auto-run-evidence');
    evWrap.dataset['field'] = 'evidence-blobs';
    evWrap.append(mkEl(doc, 'span', 'auto-run-label', 'Evidence:'));
    for (const blob of b.evidence_blobs) {
      evWrap.append(mkEl(doc, 'code', 'auto-mono', blob));
    }
    card.append(evWrap);
  }

  // Nested CallTraceEntry tree.
  if (b.children.length > 0) {
    const traceWrap = mkEl(doc, 'div', 'auto-run-block');
    traceWrap.dataset['part'] = 'run-trace';
    const totalCalls = countTraceNodes(b.children);
    traceWrap.append(
      mkEl(
        doc,
        'span',
        'auto-run-label',
        `Call trace (${formatCount(totalCalls)} ${totalCalls === 1 ? 'call' : 'calls'})`,
      ),
      renderTraceList(doc, b.children, 0),
    );
    card.append(traceWrap);
  }

  // Compact metadata footer: trace_id, run_id, source, usage.
  const meta = mkEl(doc, 'div', 'auto-run-meta');
  const traceSpan = mkEl(doc, 'span', 'auto-meta-kv');
  traceSpan.append(mkEl(doc, 'span', undefined, 'trace '));
  const traceCode = mkEl(doc, 'code', 'auto-mono', b.trace_id || MISSING_VALUE);
  traceCode.dataset['field'] = 'trace-id';
  traceSpan.append(traceCode);
  meta.append(traceSpan);

  const srcSpan = mkEl(doc, 'span', 'auto-meta-kv', `source ${sourceLabel(b.source_kind)}`);
  meta.append(srcSpan);

  const usageStr = formatUsageSummary(b.usage);
  if (usageStr) {
    const uSpan = mkEl(doc, 'span', 'auto-meta-kv', usageStr);
    uSpan.dataset['field'] = 'usage';
    meta.append(uSpan);
  }
  card.append(meta);
  return card;
}

export interface HistoryDrawerProps {
  readonly record: AutomationRecord;
  readonly runs: readonly AutomationRunRecord[];
  readonly loading: boolean;
  readonly error: string | null;
  readonly running: boolean;
  readonly toggling: boolean;
  readonly deleting: boolean;
  readonly nowMs: number;
  readonly onRunNow: () => void;
  readonly onToggleEnabled: () => void;
  readonly onEdit: () => void;
  readonly onDelete: () => void;
  readonly onRetryRuns: () => void;
}

export function renderHistoryDrawer(
  doc: Document,
  bodyEl: HTMLElement,
  footerEl: HTMLElement,
  props: HistoryDrawerProps,
): void {
  const { record, runs, nowMs } = props;
  const b = record.body;
  const g = b.guardrails;
  const hasNested = runs.some((r) => r.body.children.length > 0);
  const wm = classifyWhenMode(b.when);
  const dm = classifyDoMode(b.do, hasNested);

  const frag = doc.createDocumentFragment();

  // Rule summary strip.
  const summary = mkEl(doc, 'section', 'auto-detail-summary');
  summary.dataset['part'] = 'detail-summary';
  const badgeRow = mkEl(doc, 'div', 'auto-badge-row');
  badgeRow.append(
    mkBadge(doc, b.enabled ? 'Enabled' : 'Paused', {
      tone: b.enabled ? 'ok' : 'neutral',
      dot: true,
      part: 'detail-status',
    }),
    mkBadge(doc, sourceLabel(b.source.kind), {
      variant: 'outline',
      tone: sourceTone(b.source.kind),
      part: 'detail-source',
    }),
    mkBadge(doc, `when: ${wm.label}`, { tone: wm.tone, part: 'detail-when' }),
    mkBadge(doc, `do: ${dm.label}`, { tone: dm.tone, part: 'detail-do' }),
  );
  if (g.one_shot) {
    badgeRow.append(mkBadge(doc, 'One-shot', { variant: 'outline', part: 'detail-one-shot' }));
  }
  summary.append(badgeRow);

  summary.append(mkEl(doc, 'p', 'auto-detail-source', summarizeSource(b.source)));

  const guardParts = [
    `cooldown ${g.cooldown_s}s`,
    `max ${g.max_fires_per_hour}/hr`,
    `depth ${g.max_depth}`,
    `timeout ${b.timeout_s}s`,
    g.ignore_self_runs ? 'ignores self' : 'allows self',
  ];
  if (g.dedup_key) guardParts.push(`dedup ${g.dedup_key}`);
  summary.append(mkEl(doc, 'p', 'auto-detail-meta', guardParts.join(' · ')));

  if (b.next_check_at_ms !== undefined) {
    const nc = mkEl(
      doc,
      'p',
      'auto-run-backoff',
      `Next check ${formatRelativeTime(b.next_check_at_ms, { now: nowMs })} (${formatDate(b.next_check_at_ms, { style: 'iso' })})`,
    );
    nc.dataset['field'] = 'next-check-at';
    summary.append(nc);
  }
  if (b.consecutive_failures > 0) {
    summary.append(
      mkCallout(
        doc,
        'warning',
        'Consecutive failures',
        `${formatCount(b.consecutive_failures)} of ${formatCount(g.max_consecutive_failures)} before auto-pause. Resuming resets the counter.`,
      ),
    );
  }

  const actions = mkEl(doc, 'div', 'auto-detail-actions');
  actions.append(
    mkButton(doc, 'Run now', {
      variant: 'primary',
      action: 'drawer-run-now',
      loading: props.running,
      disabled: props.deleting,
      onPress: props.onRunNow,
    }),
    mkButton(doc, b.enabled ? 'Pause' : 'Resume', {
      variant: 'secondary',
      action: 'drawer-toggle',
      disabled: props.toggling || props.deleting,
      onPress: props.onToggleEnabled,
    }),
    mkButton(doc, 'Edit', {
      variant: 'secondary',
      action: 'drawer-edit',
      disabled: props.deleting,
      onPress: props.onEdit,
    }),
    mkButton(doc, 'Delete', {
      variant: 'ghost',
      tone: 'danger',
      action: 'drawer-delete',
      loading: props.deleting,
      onPress: props.onDelete,
    }),
  );
  summary.append(actions);

  // L2 collapsed rule definition.
  const def = mkEl(doc, 'details', 'auto-details');
  def.append(mkEl(doc, 'summary', 'auto-details-summary', 'Rule definition'));
  const defBody = mkEl(doc, 'div', 'auto-details-body');
  defBody.append(
    mkEl(doc, 'span', 'auto-run-label', `When (${wm.label})`),
    mkEl(doc, 'pre', 'auto-code', b.when.kind === 'program' ? b.when.code : b.when.prompt),
    mkEl(doc, 'span', 'auto-run-label', `Do (${dm.label})`),
    mkEl(doc, 'pre', 'auto-code', b.do.kind === 'program' ? b.do.code : b.do.prompt),
    mkEl(
      doc,
      'p',
      'auto-detail-meta',
      `ID: ${b.id} · v${record.version} · tools: ${b.allowed_tools.length > 0 ? b.allowed_tools.join(', ') : 'none'}`,
    ),
  );
  def.append(defBody);
  summary.append(def);
  frag.append(summary);

  // Run history section.
  const hist = mkEl(doc, 'section', 'auto-history');
  hist.dataset['part'] = 'run-history';
  const histHead = mkEl(doc, 'div', 'auto-history-head');
  histHead.append(
    mkEl(doc, 'h3', 'auto-section-title', 'Run history'),
    mkEl(
      doc,
      'span',
      'auto-detail-meta',
      props.loading && runs.length === 0
        ? 'Loading…'
        : `${formatCount(runs.length)} ${runs.length === 1 ? 'run' : 'runs'}`,
    ),
  );
  hist.append(histHead);

  if (props.error) {
    hist.append(
      mkCallout(
        doc,
        'danger',
        'Could not load run history',
        props.error,
        mkButton(doc, 'Retry', {
          variant: 'secondary',
          action: 'retry-runs',
          onPress: props.onRetryRuns,
        }),
      ),
    );
  } else if (props.loading && runs.length === 0) {
    const loading = mkEl(doc, 'p', 'auto-muted-note', 'Loading linked automation runs…');
    loading.dataset['part'] = 'runs-loading';
    hist.append(loading);
  } else if (runs.length === 0) {
    hist.append(
      mkStateCard(
        doc,
        'empty',
        'No runs yet',
        'Every fired and skipped trigger evaluation appears here. Use Run now to queue a manual check.',
        { icon: 'hourglass' },
      ),
    );
  } else {
    const list = mkEl(doc, 'div', 'auto-run-list');
    for (const run of runs) list.append(renderRunCard(doc, run, nowMs));
    hist.append(list);
  }
  frag.append(hist);

  bodyEl.replaceChildren(frag);
  footerEl.replaceChildren();
  footerEl.hidden = true;
}

export interface FormDrawerProps {
  readonly mode: 'create' | 'edit';
  readonly draft: AutomationDraft;
  readonly errors: readonly AutomationValidationError[];
  readonly bannerError: string | null;
  readonly conflict: boolean;
  readonly saving: boolean;
  readonly onSubmit: () => void;
  readonly onCancel: () => void;
  readonly onReloadLatest?: () => void;
}

export function renderFormDrawer(
  doc: Document,
  bodyEl: HTMLElement,
  footerEl: HTMLElement,
  props: FormDrawerProps,
): void {
  const { draft, saving } = props;
  const errByField = new Map<string, string>();
  for (const e of props.errors) {
    if (!errByField.has(e.field)) errByField.set(e.field, e.message);
  }
  const errOf = (k: string): string | undefined => errByField.get(k);

  const form = mkEl(doc, 'form', 'auto-form');
  form.dataset['part'] = 'automation-form';
  form.dataset['mode'] = props.mode;
  form.noValidate = true;
  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (!saving) props.onSubmit();
  });

  if (props.bannerError) {
    form.append(
      mkCallout(
        doc,
        props.conflict ? 'warning' : 'danger',
        props.conflict ? 'Automation changed elsewhere' : 'Could not save automation',
        props.bannerError,
        props.conflict && props.onReloadLatest
          ? mkButton(doc, 'Reload latest', {
              variant: 'secondary',
              action: 'reload-latest',
              onPress: props.onReloadLatest,
            })
          : undefined,
      ),
    );
  } else if (props.errors.length > 0) {
    form.append(
      mkCallout(
        doc,
        'danger',
        'Check required fields',
        props.errors.map((e) => e.message).join(' '),
      ),
    );
  }

  // Title.
  const titleErr = errOf('title');
  form.append(
    mkField(
      doc,
      'Title',
      mkInput(doc, {
        name: 'title',
        value: draft.title,
        placeholder: 'e.g. Watch release build status',
        maxLength: MAX_TITLE_CHARS,
        disabled: saving,
        invalid: Boolean(titleErr),
        initialFocus: true,
        onInput: (v) => { draft.title = v; },
      }),
      { required: true, fieldKey: 'title', ...(titleErr ? { error: titleErr } : {}) },
    ),
  );

  // Source selector + dynamic config.
  const srcSec = mkEl(doc, 'section', 'auto-form-section');
  const srcSelect = doc.createElement('imp-select') as ImpSelect;
  srcSelect.setAttribute('size', 'sm');
  srcSelect.setAttribute('name', 'source_kind');
  srcSelect.setAttribute('aria-label', 'Trigger source');
  srcSelect.options = SOURCE_OPTIONS;
  srcSelect.value = draft.sourceKind;
  if (saving) srcSelect.setAttribute('disabled', '');

  const srcConfig = mkEl(doc, 'div', 'auto-source-config');
  srcConfig.dataset['part'] = 'source-config';

  const paintSourceConfig = (): void => {
    srcConfig.dataset['sourceKind'] = draft.sourceKind;
    const nodes: HTMLElement[] = [];
    if (draft.sourceKind === 'cron') {
      const grid = mkEl(doc, 'div', 'auto-grid-2');
      const ce = errOf('cronExpr');
      const te = errOf('cronTz');
      grid.append(
        mkField(
          doc,
          'Cron expression',
          mkInput(doc, {
            name: 'cron_expr',
            value: draft.cronExpr,
            placeholder: '*/15 * * * *',
            disabled: saving,
            invalid: Boolean(ce),
            onInput: (v) => { draft.cronExpr = v; },
          }),
          {
            required: true,
            hint: 'min hour dom month dow',
            fieldKey: 'cronExpr',
            ...(ce ? { error: ce } : {}),
          },
        ),
        mkField(
          doc,
          'Time zone',
          mkInput(doc, {
            name: 'cron_tz',
            value: draft.cronTz,
            placeholder: 'UTC',
            disabled: saving,
            invalid: Boolean(te),
            onInput: (v) => { draft.cronTz = v; },
          }),
          {
            hint: 'IANA (default UTC)',
            fieldKey: 'cronTz',
            ...(te ? { error: te } : {}),
          },
        ),
      );
      nodes.push(grid);
    } else if (draft.sourceKind === 'store_event') {
      const ee = errOf('eventKind');
      nodes.push(
        mkField(
          doc,
          'Event kind',
          mkInput(doc, {
            name: 'event_kind',
            value: draft.eventKind,
            placeholder: 'e.g. task.updated or store.emit',
            disabled: saving,
            invalid: Boolean(ee),
            onInput: (v) => { draft.eventKind = v; },
          }),
          { required: true, fieldKey: 'eventKind', ...(ee ? { error: ee } : {}) },
        ),
      );
      const grid = mkEl(doc, 'div', 'auto-grid-2');
      grid.append(
        mkField(
          doc,
          'Channel',
          mkInput(doc, {
            name: 'event_channel',
            value: draft.eventChannel,
            placeholder: 'Optional',
            disabled: saving,
            onInput: (v) => { draft.eventChannel = v; },
          }),
          { fieldKey: 'eventChannel' },
        ),
        mkField(
          doc,
          'Topic',
          mkInput(doc, {
            name: 'event_topic',
            value: draft.eventTopic,
            placeholder: 'Optional',
            disabled: saving,
            onInput: (v) => { draft.eventTopic = v; },
          }),
          { fieldKey: 'eventTopic' },
        ),
      );
      nodes.push(grid);
    } else if (draft.sourceKind === 'git_commit') {
      const re = errOf('gitRepo');
      nodes.push(
        mkField(
          doc,
          'Repository',
          mkInput(doc, {
            name: 'git_repo',
            value: draft.gitRepo,
            placeholder: 'e.g. org/repo',
            disabled: saving,
            invalid: Boolean(re),
            onInput: (v) => { draft.gitRepo = v; },
          }),
          { required: true, fieldKey: 'gitRepo', ...(re ? { error: re } : {}) },
        ),
      );
      const grid = mkEl(doc, 'div', 'auto-grid-2');
      grid.append(
        mkField(
          doc,
          'Branch',
          mkInput(doc, {
            name: 'git_branch',
            value: draft.gitBranch,
            placeholder: 'Optional (e.g. main)',
            disabled: saving,
            onInput: (v) => { draft.gitBranch = v; },
          }),
          { fieldKey: 'gitBranch' },
        ),
        mkField(
          doc,
          'Path glob',
          mkInput(doc, {
            name: 'git_path_glob',
            value: draft.gitPathGlob,
            placeholder: 'Optional (e.g. src/**)',
            disabled: saving,
            onInput: (v) => { draft.gitPathGlob = v; },
          }),
          { fieldKey: 'gitPathGlob' },
        ),
      );
      nodes.push(grid);
    } else if (draft.sourceKind === 'webhook') {
      const grid = mkEl(doc, 'div', 'auto-grid-2');
      const pe = errOf('webhookProvider');
      grid.append(
        mkField(
          doc,
          'Provider',
          mkInput(doc, {
            name: 'webhook_provider',
            value: draft.webhookProvider,
            placeholder: 'e.g. github',
            disabled: saving,
            invalid: Boolean(pe),
            onInput: (v) => { draft.webhookProvider = v; },
          }),
          { required: true, fieldKey: 'webhookProvider', ...(pe ? { error: pe } : {}) },
        ),
        mkField(
          doc,
          'Event',
          mkInput(doc, {
            name: 'webhook_event',
            value: draft.webhookEvent,
            placeholder: 'Optional (e.g. push)',
            disabled: saving,
            onInput: (v) => { draft.webhookEvent = v; },
          }),
          { fieldKey: 'webhookEvent' },
        ),
      );
      nodes.push(grid);
    } else if (draft.sourceKind === 'conversation') {
      const he = errOf('conversationHint');
      const ce = errOf('conversationChannel');
      nodes.push(
        mkField(
          doc,
          'Trigger hint',
          mkInput(doc, {
            name: 'conversation_hint',
            value: draft.conversationHint,
            placeholder: 'Optional (e.g. When discussing a UI change)',
            disabled: saving,
            invalid: Boolean(he),
            onInput: (v) => { draft.conversationHint = v; },
          }),
          { fieldKey: 'conversationHint', ...(he ? { error: he } : {}) },
        ),
        mkField(
          doc,
          'Channel',
          mkInput(doc, {
            name: 'conversation_channel',
            value: draft.conversationChannel,
            placeholder: 'Optional (all channels if empty)',
            disabled: saving,
            invalid: Boolean(ce),
            onInput: (v) => { draft.conversationChannel = v; },
          }),
          { fieldKey: 'conversationChannel', ...(ce ? { error: ce } : {}) },
        ),
        mkEl(
          doc,
          'p',
          'auto-muted-note',
          'Indexed into active chat turns with no polling. Fires when the agent calls automation.run_now or via Run now.',
        ),
      );
    } else {
      nodes.push(
        mkEl(doc, 'p', 'auto-muted-note', 'Fires only when triggered via Run now, Chat, or CLI.'),
      );
    }
    srcConfig.replaceChildren(...nodes);
  };

  srcSelect.addEventListener('imp-change', (ev) => {
    const val = (ev as CustomEvent<{ readonly value?: string }>).detail?.value ?? srcSelect.value;
    if (
      val === 'cron' ||
      val === 'store_event' ||
      val === 'git_commit' ||
      val === 'webhook' ||
      val === 'conversation' ||
      val === 'manual'
    ) {
      draft.sourceKind = val as SourceKind;
      paintSourceConfig();
    }
  });
  paintSourceConfig();
  srcSec.append(
    mkField(doc, 'Source', srcSelect, { required: true, fieldKey: 'sourceKind' }),
    srcConfig,
  );
  form.append(srcSec);

  // Reusable Callable section builder for `when` and `do`.
  const buildCallableSection = (phase: 'when' | 'do'): HTMLElement => {
    const isWhen = phase === 'when';
    const sec = mkEl(doc, 'section', 'auto-form-section');
    sec.dataset['part'] = `${phase}-section`;
    const head = mkEl(doc, 'div', 'auto-callable-head');
    head.append(
      mkEl(doc, 'h3', 'auto-section-title', isWhen ? 'When (trigger)' : 'Do (action)'),
    );
    const tabs = doc.createElement('imp-tabs') as ImpTabs;
    tabs.dataset['part'] = `${phase}-kind-tabs`;
    tabs.setAttribute('variant', 'pill');
    tabs.setAttribute('aria-label', isWhen ? 'When trigger mode' : 'Do action mode');
    tabs.tabs = [
      { id: 'program', label: 'Program' },
      { id: 'agent', label: 'Agent' },
    ];
    tabs.setAttribute('value', isWhen ? draft.whenKind : draft.doKind);
    if (saving) tabs.setAttribute('disabled', '');
    head.append(tabs);

    const slot = mkEl(doc, 'div', 'auto-callable-body');
    const paintBody = (): void => {
      const kind: CallableKind = isWhen ? draft.whenKind : draft.doKind;
      slot.dataset['kind'] = kind;
      const errKey = isWhen ? 'whenBody' : 'doBody';
      const err = errOf(errKey);
      const nodes: HTMLElement[] = [];
      if (kind === 'program') {
        nodes.push(
          mkField(
            doc,
            isWhen ? 'Program expression (JS)' : 'Program body (JS)',
            mkTextarea(doc, {
              name: `${phase}_code`,
              value: isWhen ? draft.whenCode : draft.doCode,
              rows: 4,
              mono: true,
              placeholder: isWhen
                ? 'return { fire: true, reason: "Condition met" };'
                : 'return await agent.invoke({ prompt: "Summarize", input });',
              disabled: saving,
              invalid: Boolean(err),
              onInput: (v) => {
                if (isWhen) draft.whenCode = v;
                else draft.doCode = v;
              },
            }),
            {
              required: true,
              hint: isWhen
                ? 'Returns { fire, reason, args?, next_check_after_s? }.'
                : 'Receives input = { event, reason, args }; may call await agent.invoke(...).',
              fieldKey: errKey,
              ...(err ? { error: err } : {}),
            },
          ),
        );
      } else {
        nodes.push(
          mkField(
            doc,
            isWhen ? 'Agent trigger prompt' : 'Agent action prompt',
            mkTextarea(doc, {
              name: `${phase}_prompt`,
              value: isWhen ? draft.whenPrompt : draft.doPrompt,
              rows: 4,
              placeholder: isWhen
                ? 'Decide whether this event needs action and explain why.'
                : 'Describe the action to execute when the trigger fires.',
              disabled: saving,
              invalid: Boolean(err),
              onInput: (v) => {
                if (isWhen) draft.whenPrompt = v;
                else draft.doPrompt = v;
              },
            }),
            {
              required: true,
              hint: isWhen
                ? 'Evaluated against WhenVerdict schema; zero tools unless allowed below.'
                : 'Runs with bounded depth, timeout, and explicit allowed tools.',
              fieldKey: errKey,
              ...(err ? { error: err } : {}),
            },
          ),
          mkField(
            doc,
            'Model hint',
            mkInput(doc, {
              name: `${phase}_model`,
              value: isWhen ? draft.whenModel : draft.doModel,
              placeholder: 'Optional (host default)',
              disabled: saving,
              onInput: (v) => {
                if (isWhen) draft.whenModel = v;
                else draft.doModel = v;
              },
            }),
            { fieldKey: `${phase}Model` },
          ),
        );
      }
      slot.replaceChildren(...nodes);
    };

    tabs.addEventListener('imp-change', (ev) => {
      const val = (ev as CustomEvent<TabsChangeDetail>).detail?.value;
      if (val === 'program' || val === 'agent') {
        if (isWhen) draft.whenKind = val;
        else draft.doKind = val;
        paintBody();
      }
    });
    paintBody();
    sec.append(head, slot);
    return sec;
  };

  form.append(buildCallableSection('when'), buildCallableSection('do'));

  // Guardrails.
  const guardSec = mkEl(doc, 'section', 'auto-form-section');
  guardSec.dataset['part'] = 'guardrails-section';
  guardSec.append(mkEl(doc, 'h3', 'auto-section-title', 'Guardrails'));
  guardSec.append(
    mkSwitchRow(doc, {
      name: 'ignore_self_runs',
      label: 'Ignore self runs',
      hint: 'Skip events emitted by this automation (0 tokens).',
      checked: draft.ignoreSelfRuns,
      disabled: saving,
      onChange: (v) => { draft.ignoreSelfRuns = v; },
    }),
    mkSwitchRow(doc, {
      name: 'one_shot',
      label: 'One-shot',
      hint: 'Auto-pause after the first successful do run.',
      checked: draft.oneShot,
      disabled: saving,
      onChange: (v) => { draft.oneShot = v; },
    }),
    mkSwitchRow(doc, {
      name: 'enabled',
      label: 'Enabled',
      hint: 'Paused rules keep their config and stop automatic wakes.',
      checked: draft.enabled,
      disabled: saving,
      onChange: (v) => { draft.enabled = v; },
    }),
  );

  const gGrid = mkEl(doc, 'div', 'auto-grid-3');
  const cdErr = errOf('cooldownS');
  const mfErr = errOf('maxFiresPerHour');
  const mdErr = errOf('maxDepth');
  gGrid.append(
    mkField(
      doc,
      'Cooldown (s)',
      mkInput(doc, {
        name: 'cooldown_s',
        type: 'number',
        value: draft.cooldownS,
        min: 0,
        disabled: saving,
        invalid: Boolean(cdErr),
        onInput: (v) => { draft.cooldownS = v; },
      }),
      { fieldKey: 'cooldownS', ...(cdErr ? { error: cdErr } : {}) },
    ),
    mkField(
      doc,
      'Max fires / hr',
      mkInput(doc, {
        name: 'max_fires_per_hour',
        type: 'number',
        value: draft.maxFiresPerHour,
        min: 0,
        disabled: saving,
        invalid: Boolean(mfErr),
        onInput: (v) => { draft.maxFiresPerHour = v; },
      }),
      { fieldKey: 'maxFiresPerHour', ...(mfErr ? { error: mfErr } : {}) },
    ),
    mkField(
      doc,
      'Max depth',
      mkInput(doc, {
        name: 'max_depth',
        type: 'number',
        value: draft.maxDepth,
        min: 0,
        max: MAX_DEPTH,
        disabled: saving,
        invalid: Boolean(mdErr),
        onInput: (v) => { draft.maxDepth = v; },
      }),
      { hint: `0–${MAX_DEPTH}`, fieldKey: 'maxDepth', ...(mdErr ? { error: mdErr } : {}) },
    ),
  );
  guardSec.append(gGrid);

  // Collapsible capabilities, timeout, dedup, and circuit breaker.
  const adv = mkEl(doc, 'details', 'auto-details');
  const hasAdvErr = Boolean(
    errOf('timeoutS') ||
      errOf('maxConsecutiveFailures') ||
      errOf('allowedTools') ||
      errOf('whenAllowedTools') ||
      errOf('doAllowedTools'),
  );
  if (hasAdvErr || hasNonDefaultAdvanced(draft)) adv.open = true;
  adv.append(mkEl(doc, 'summary', 'auto-details-summary', 'Capabilities, timeout & dedup'));
  const advBody = mkEl(doc, 'div', 'auto-details-body');
  const advGrid = mkEl(doc, 'div', 'auto-grid-2');
  const toErr = errOf('timeoutS');
  const cfErr = errOf('maxConsecutiveFailures');
  advGrid.append(
    mkField(
      doc,
      'Timeout (s)',
      mkInput(doc, {
        name: 'timeout_s',
        type: 'number',
        value: draft.timeoutS,
        min: MIN_TIMEOUT_S,
        max: MAX_TIMEOUT_S,
        disabled: saving,
        invalid: Boolean(toErr),
        onInput: (v) => { draft.timeoutS = v; },
      }),
      { hint: `${MIN_TIMEOUT_S}–${MAX_TIMEOUT_S}`, fieldKey: 'timeoutS', ...(toErr ? { error: toErr } : {}) },
    ),
    mkField(
      doc,
      'Max failures',
      mkInput(doc, {
        name: 'max_consecutive_failures',
        type: 'number',
        value: draft.maxConsecutiveFailures,
        min: 0,
        disabled: saving,
        invalid: Boolean(cfErr),
        onInput: (v) => { draft.maxConsecutiveFailures = v; },
      }),
      { hint: 'Auto-pause threshold', fieldKey: 'maxConsecutiveFailures', ...(cfErr ? { error: cfErr } : {}) },
    ),
  );
  const atErr = errOf('allowedTools');
  const wtErr = errOf('whenAllowedTools');
  const dtErr = errOf('doAllowedTools');
  advBody.append(
    advGrid,
    mkField(
      doc,
      'Dedup key',
      mkInput(doc, {
        name: 'dedup_key',
        value: draft.dedupKey,
        placeholder: 'Optional field path (e.g. commit.sha)',
        disabled: saving,
        onInput: (v) => { draft.dedupKey = v; },
      }),
      { fieldKey: 'dedupKey' },
    ),
    mkField(
      doc,
      'Rule allowed tools',
      mkInput(doc, {
        name: 'allowed_tools',
        value: draft.allowedTools,
        placeholder: 'Comma-separated (default: none)',
        disabled: saving,
        invalid: Boolean(atErr),
        onInput: (v) => { draft.allowedTools = v; },
      }),
      { hint: 'Root ceiling; no wildcards (*).', fieldKey: 'allowedTools', ...(atErr ? { error: atErr } : {}) },
    ),
    mkField(
      doc,
      'When allowed tools',
      mkInput(doc, {
        name: 'when_allowed_tools',
        value: draft.whenAllowedTools,
        placeholder: 'Subset of rule allowed tools',
        disabled: saving,
        invalid: Boolean(wtErr),
        onInput: (v) => { draft.whenAllowedTools = v; },
      }),
      { fieldKey: 'whenAllowedTools', ...(wtErr ? { error: wtErr } : {}) },
    ),
    mkField(
      doc,
      'Do allowed tools',
      mkInput(doc, {
        name: 'do_allowed_tools',
        value: draft.doAllowedTools,
        placeholder: 'Subset of rule allowed tools',
        disabled: saving,
        invalid: Boolean(dtErr),
        onInput: (v) => { draft.doAllowedTools = v; },
      }),
      { fieldKey: 'doAllowedTools', ...(dtErr ? { error: dtErr } : {}) },
    ),
  );
  adv.append(advBody);
  guardSec.append(adv);
  form.append(guardSec);

  bodyEl.replaceChildren(form);

  footerEl.hidden = false;
  footerEl.replaceChildren(
    mkButton(doc, 'Cancel', {
      variant: 'ghost',
      action: 'form-cancel',
      disabled: saving,
      onPress: props.onCancel,
    }),
    mkButton(doc, props.mode === 'create' ? 'Create automation' : 'Save changes', {
      variant: 'primary',
      action: 'form-submit',
      loading: saving,
      onPress: props.onSubmit,
    }),
  );
}
