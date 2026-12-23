// Live, non-focus-stealing one-tap network & tool-access approval card for Workbench.
// Zero cross-plugin imports; renders all untrusted strings strictly via textContent
// with ASCII control, bidi, and invisible format characters escaped.

import { formatDuration } from '@imp/core/format';
import { type ReadonlySignal, signal } from '@imp/core/reactive';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { type ToastOptions, toast } from '@imp/components/toast';

export const APPROVAL_CARD_ID = 'imp-wb-approval' as const;
export const TOOL_ACCESS_KIND = 'tool_access_request' as const;
export const TOOL_ACCESS_REQUESTED_EVENT = 'tool_access.requested' as const;
export const TOOL_ACCESS_RESOLVED_EVENT = 'tool_access.resolved' as const;
export const WORKBENCH_TOOL_ACCESS_EVENT = 'imp-tool-access-sync' as const;
export const DEFAULT_APPROVAL_TTL_SECS = 1800;
export const MAX_NET_APPROVAL_TTL_SECS = 14400;
export const SHELL_NET_SCOPE_NOTE =
  'Lifts shell network isolation for matching commands (other sandbox guards stay on).';

const DOMAIN_EXPAND_THRESHOLD = 48;
const REASON_EXPAND_THRESHOLD = 160;
const MAX_RECENTLY_RESOLVED = 128;

export type ApprovalDecision = 'allow_once' | 'allow_session' | 'amend' | 'deny';

export interface ToolAccessApprovalItem {
  readonly id: string;
  readonly nodeVersion: number;
  readonly status: string;
  readonly agent: string;
  readonly tool: string | null;
  readonly scope: string | null;
  readonly action: string | null;
  readonly target: string | null;
  readonly domain: string | null;
  readonly command: string | null;
  readonly reason: string;
  readonly ttlSecs: number | null;
  readonly choices: readonly string[];
  readonly decision: string | null;
  readonly grantKind: string | null;
  readonly oneShot: boolean | null;
  readonly grantId: string | null;
  readonly expiresAt: number | null;
  readonly taskId: string | null;
  readonly taskTitle: string | null;
  readonly updatedMs: number;
}

export interface ApprovalRespondInput {
  readonly id: string;
  readonly decision: ApprovalDecision;
  readonly amendedTarget?: string;
  readonly ttlSecs?: number;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
}

export type ApprovalRespondOutcome =
  | { readonly ok: true; readonly item: ToolAccessApprovalItem | null }
  | { readonly ok: false; readonly status: number; readonly conflict: boolean; readonly retryable: boolean; readonly error: string };

export interface ApprovalFetchResult {
  readonly ok: boolean;
  readonly status: number;
  readonly items: readonly ToolAccessApprovalItem[];
}

export interface ToolAccessSyncEventDetail {
  readonly kind: 'requested' | 'resolved' | 'changed';
  readonly id?: string;
  readonly storeId?: string;
  readonly source?: string;
}

export interface ApprovalNodeHint {
  readonly id: string;
  readonly tags: readonly string[];
  readonly body?: Readonly<Record<string, unknown>>;
  readonly deleted?: boolean;
}

export interface WorkbenchApprovalsOptions {
  readonly doc: Document;
  readonly signal: AbortSignal;
  readonly enabled?: boolean;
  readonly getStoreId?: () => string;
  readonly isOffline?: () => boolean;
  readonly canOpenTask?: () => boolean;
  readonly onOpenTask?: (taskId: string) => void;
  readonly fetchPending: (opts: { readonly storeId: string; readonly signal: AbortSignal }) => Promise<ApprovalFetchResult>;
  readonly respond: (input: ApprovalRespondInput) => Promise<ApprovalRespondOutcome>;
  readonly notify?: (opts: ToastOptions) => void;
}

export interface WorkbenchApprovalsController {
  readonly element: HTMLElement;
  readonly items: ReadonlySignal<readonly ToolAccessApprovalItem[]>;
  readonly activeId: ReadonlySignal<string | null>;
  refresh(opts?: { readonly forceProbe?: boolean }): Promise<void>;
  handleEvent(kind: string, target?: string, payload?: Readonly<Record<string, unknown>>): void;
  handleNode(node: ApprovalNodeHint): void;
  handleNodeDeleted(id: string): void;
  reset(): void;
  syncTaskLink(): void;
  step(delta: -1 | 1): void;
  submit(decision: ApprovalDecision, amendedTarget?: string): Promise<void>;
  dispose(): void;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function asTrimmed(v: unknown): string | null {
  if (typeof v !== 'string') return null;
  const t = v.trim();
  return t.length > 0 ? t : null;
}

function asFiniteInt(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? Math.trunc(v) : null;
}

function isInvisibleOrControlCodePoint(cp: number): boolean {
  return (
    cp <= 0x1f ||
    (cp >= 0x7f && cp <= 0x9f) ||
    cp === 0x00ad ||
    cp === 0x061c ||
    (cp >= 0x200b && cp <= 0x200f) ||
    (cp >= 0x2028 && cp <= 0x202e) ||
    (cp >= 0x2060 && cp <= 0x206f) ||
    cp === 0xfeff ||
    (cp >= 0xe0000 && cp <= 0xe007f)
  );
}

/** Escapes ASCII control, Unicode bidi, and invisible format characters for safe textContent display. */
export function escapeApprovalText(raw: string): string {
  if (!raw) return '';
  let out = '';
  let dirty = false;
  for (const ch of raw) {
    const cp = ch.codePointAt(0);
    if (cp === undefined || !isInvisibleOrControlCodePoint(cp)) {
      out += ch;
      continue;
    }
    dirty = true;
    if (cp === 0x09) out += '\\t';
    else if (cp === 0x0a) out += '\\n';
    else if (cp === 0x0d) out += '\\r';
    else out += `\\u{${cp.toString(16).toUpperCase()}}`;
  }
  return dirty ? out : raw;
}

export function isNetApproval(item: Pick<ToolAccessApprovalItem, 'action' | 'scope' | 'domain'>): boolean {
  if (item.action?.toLowerCase() === 'net') return true;
  if (item.scope && item.scope.toLowerCase().startsWith('net:')) return true;
  return Boolean(item.domain);
}

export function effectiveApprovalTtlSecs(ttlSecs: number | null | undefined, isNet: boolean): number {
  const raw = typeof ttlSecs === 'number' && Number.isFinite(ttlSecs) ? Math.floor(ttlSecs) : DEFAULT_APPROVAL_TTL_SECS;
  if (isNet) return Math.min(MAX_NET_APPROVAL_TTL_SECS, Math.max(1, raw));
  return Math.max(1, raw);
}

/** Formats an approval grant TTL using `@imp/core/format` (`1800` -> `'30m'`, `7200` -> `'2h'`). */
export function formatApprovalTtl(ttlSecs: number | null | undefined, isNet: boolean): string {
  return formatDuration(effectiveApprovalTtlSecs(ttlSecs, isNet) * 1000, { maxDecimals: 0 });
}

export function approvalSubject(item: ToolAccessApprovalItem): string {
  if (isNetApproval(item)) {
    const scopeDomain = item.scope && item.scope.toLowerCase().startsWith('net:')
      ? item.scope.slice(4).trim()
      : '';
    return item.domain ?? item.target ?? (scopeDomain || item.tool || 'network');
  }
  return item.target ?? item.scope ?? item.tool ?? 'tool';
}

export function formatApprovalAgent(raw: string): string {
  const trimmed = raw.trim().replace(/^@+/, '');
  const bare = trimmed.startsWith('agent:') ? trimmed.slice('agent:'.length) : trimmed;
  return `@${escapeApprovalText(bare || 'agent')}`;
}

export function buildPendingApprovalsUrl(storeId?: string): string {
  const base = `/api/inbox?status=pending&kind=${TOOL_ACCESS_KIND}`;
  const clean = (storeId ?? '').trim();
  if (!clean || clean === 'default') return base;
  return `${base}&store_id=${encodeURIComponent(clean)}`;
}

export function buildApprovalRespondUrl(id: string, storeId?: string): string {
  const base = `/api/inbox/${encodeURIComponent(id)}/respond`;
  const clean = (storeId ?? '').trim();
  if (!clean || clean === 'default') return base;
  return `${base}?store_id=${encodeURIComponent(clean)}`;
}

/** Parses one `/api/inbox` `tool_access_request` item (or returns `null` for other kinds). */
export function parseToolAccessApprovalItem(raw: unknown): ToolAccessApprovalItem | null {
  if (!isRecord(raw)) return null;
  const id = asTrimmed(raw['id']) ?? asTrimmed(raw['inbox_node_id']) ?? asTrimmed(raw['node_id']);
  if (!id) return null;
  const kind = (asTrimmed(raw['inbox_kind']) ?? asTrimmed(raw['kind']) ?? '').toLowerCase();
  if (kind !== TOOL_ACCESS_KIND) return null;
  const status = (asTrimmed(raw['status']) ?? 'pending').toLowerCase();
  const scope = asTrimmed(raw['scope']);
  const rawAction = asTrimmed(raw['action'])?.toLowerCase() ?? null;
  const scopeNet = scope && scope.toLowerCase().startsWith('net:') ? scope.slice(4).trim() : '';
  const action = rawAction ?? (scopeNet ? 'net' : null);
  const target = asTrimmed(raw['target']);
  const domain = asTrimmed(raw['domain']) ?? (action === 'net' ? (scopeNet || target) : null);
  const rawTtl = asFiniteInt(raw['ttl_secs']);
  const ttlSecs = rawTtl !== null && rawTtl >= 0 ? rawTtl : null;
  const choices = Array.isArray(raw['choices'])
    ? raw['choices'].filter((c): c is string => typeof c === 'string' && c.trim().length > 0).map((c) => c.trim())
    : [];
  return Object.freeze({
    id,
    nodeVersion: Math.max(0, asFiniteInt(raw['node_version']) ?? 0),
    status,
    agent: asTrimmed(raw['agent']) ?? asTrimmed(raw['principal']) ?? 'agent',
    tool: asTrimmed(raw['tool']),
    scope,
    action,
    target,
    domain,
    command: asTrimmed(raw['command']),
    reason: asTrimmed(raw['reason']) ?? asTrimmed(raw['prompt']) ?? '',
    ttlSecs,
    choices: Object.freeze(choices),
    decision: asTrimmed(raw['decision']),
    grantKind: asTrimmed(raw['grant_kind']),
    oneShot: typeof raw['one_shot'] === 'boolean' ? raw['one_shot'] : null,
    grantId: asTrimmed(raw['grant_id']),
    expiresAt: asFiniteInt(raw['expires_at']),
    taskId: asTrimmed(raw['task_id']),
    taskTitle: asTrimmed(raw['task_title']),
    updatedMs: asFiniteInt(raw['updated_ms']) ?? 0,
  });
}

export function parsePendingApprovalsPayload(raw: unknown): readonly ToolAccessApprovalItem[] {
  if (!isRecord(raw) || !Array.isArray(raw['items'])) return Object.freeze([]);
  const seen = new Set<string>();
  const out: ToolAccessApprovalItem[] = [];
  for (const entry of raw['items']) {
    const item = parseToolAccessApprovalItem(entry);
    if (!item || item.status !== 'pending' || seen.has(item.id)) continue;
    seen.add(item.id);
    out.push(item);
  }
  return Object.freeze(out);
}

export function isRetryableApprovalStatus(status: number): boolean {
  return status === 0 || status === 408 || status === 429 || status >= 500;
}

export async function fetchPendingApprovalsHttp(
  fetchImpl: (input: string, init?: RequestInit) => Promise<Response>,
  opts: { readonly storeId: string; readonly signal: AbortSignal },
): Promise<ApprovalFetchResult> {
  try {
    const res = await fetchImpl(buildPendingApprovalsUrl(opts.storeId), {
      method: 'GET',
      headers: { accept: 'application/json' },
      cache: 'no-store',
      signal: opts.signal,
    });
    if (!res.ok) return { ok: false, status: res.status, items: [] };
    const body: unknown = await res.json().catch(() => null);
    if (!isRecord(body) || !Array.isArray(body['items'])) {
      return { ok: false, status: res.status, items: [] };
    }
    return { ok: true, status: res.status, items: parsePendingApprovalsPayload(body) };
  } catch {
    return { ok: false, status: 0, items: [] };
  }
}

export async function respondApprovalHttp(
  fetchImpl: (input: string, init?: RequestInit) => Promise<Response>,
  input: ApprovalRespondInput,
): Promise<ApprovalRespondOutcome> {
  const payload: Record<string, unknown> = { decision: input.decision };
  if (input.decision === 'amend' && input.amendedTarget !== undefined) {
    payload['amended_target'] = input.amendedTarget;
  }
  if (typeof input.ttlSecs === 'number' && Number.isFinite(input.ttlSecs) && input.ttlSecs >= 0) {
    payload['ttl_secs'] = Math.floor(input.ttlSecs);
  }
  try {
    const res = await fetchImpl(buildApprovalRespondUrl(input.id, input.storeId), {
      method: 'POST',
      headers: { accept: 'application/json', 'content-type': 'application/json' },
      body: JSON.stringify(payload),
      ...(input.signal ? { signal: input.signal } : {}),
    });
    const body: unknown = await res.json().catch(() => null);
    if (res.ok) {
      const item = isRecord(body) ? parseToolAccessApprovalItem(body['item']) : null;
      return { ok: true, item };
    }
    const serverMsg = isRecord(body) ? asTrimmed(body['error']) ?? asTrimmed(body['message']) : null;
    if (res.status === 409) {
      return { ok: false, status: 409, conflict: true, retryable: false, error: serverMsg ?? 'Already resolved' };
    }
    return {
      ok: false,
      status: res.status,
      conflict: false,
      retryable: isRetryableApprovalStatus(res.status),
      error: serverMsg ?? `Could not submit approval (HTTP ${res.status}).`,
    };
  } catch (err: unknown) {
    const msg = err instanceof Error && err.message.trim()
      ? err.message.trim()
      : 'Network error while submitting approval. Check connection and retry.';
    return { ok: false, status: 0, conflict: false, retryable: true, error: msg };
  }
}

export function extractApprovalEventId(
  target?: string,
  payload?: Readonly<Record<string, unknown>>,
): string | null {
  const raw =
    (payload ? asTrimmed(payload['inbox_node_id']) ?? asTrimmed(payload['node_id']) ?? asTrimmed(payload['id']) : null) ??
    asTrimmed(target);
  if (!raw) return null;
  return raw.startsWith('node:') ? raw.slice('node:'.length) : raw;
}

export function formatApprovalToast(
  decision: ApprovalDecision,
  subject: string,
  ttlLabel: string,
): { readonly title: string; readonly tone: 'ok' | 'neutral' } {
  const clean = escapeApprovalText(subject);
  const short = clean.length > 64 ? `${clean.slice(0, 61)}\u2026` : clean;
  if (decision === 'allow_once') return { title: `Allowed ${short} once`, tone: 'ok' };
  if (decision === 'deny') return { title: `Denied ${short}`, tone: 'neutral' };
  return { title: `Allowed ${short} for ${ttlLabel}`, tone: 'ok' };
}

function setText(el: Element, next: string): void {
  if (el.textContent !== next) el.textContent = next;
}

function makeIcon(doc: Document, name: 'shield-alert' | 'chevron-left' | 'chevron-right'): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

/**
 * Mounts the Workbench one-tap approval card controller. Never calls `.focus()`
 * on mount, update, or queue advance so active composer/omnibox input stays intact.
 */
export function createWorkbenchApprovals(opts: WorkbenchApprovalsOptions): WorkbenchApprovalsController {
  const { doc } = opts;
  const enabled = opts.enabled !== false;
  const ac = new AbortController();
  const onOuterAbort = (): void => dispose();
  opts.signal.addEventListener('abort', onOuterAbort, { once: true });

  if (typeof customElements !== 'undefined') {
    defineButton();
    defineIcon();
  }

  const itemsSig = signal<readonly ToolAccessApprovalItem[]>(Object.freeze([]));
  const activeIdSig = signal<string | null>(null);
  const inFlightIds = new Set<string>();
  const resolvedGenById = new Map<string, number>();
  let mutationGen = 0;
  let fetchInFlight: Promise<void> | null = null;
  let fetchAc: AbortController | null = null;
  let queuedRefresh = false;
  let queuedForceProbe = false;
  let endpointMissing = false;
  let renderedId: string | null = null;
  let domainExpanded = false;
  let reasonExpanded = false;
  let disposed = false;

  const getStoreId = (): string => (opts.getStoreId?.() ?? 'default').trim() || 'default';
  const emitToast = (t: ToastOptions): void => {
    if (disposed) return;
    if (opts.notify) {
      opts.notify(t);
      return;
    }
    try {
      toast({ ...t, document: doc });
    } catch {
      /* ignore non-browser test documents */
    }
  };
  const dispatchSync = (detail: Omit<ToolAccessSyncEventDetail, 'source' | 'storeId'>): void => {
    if (disposed || typeof CustomEvent !== 'function' || typeof doc.dispatchEvent !== 'function') return;
    doc.dispatchEvent(new CustomEvent<ToolAccessSyncEventDetail>(WORKBENCH_TOOL_ACCESS_EVENT, {
      detail: { ...detail, storeId: getStoreId(), source: 'workbench' },
    }));
  };

  // Static DOM skeleton updated strictly in place via textContent (zero HTML sinks, zero focus theft).
  const root = doc.createElement('section');
  root.id = APPROVAL_CARD_ID;
  root.className = 'imp-wb-approval';
  root.setAttribute('role', 'region');
  root.setAttribute('aria-live', 'polite');
  root.setAttribute('aria-label', 'Pending access approval');
  root.dataset['ptrBlock'] = '';
  root.hidden = true;

  const head = doc.createElement('div');
  head.className = 'imp-wb-approval-head';
  const titleWrap = doc.createElement('div');
  titleWrap.className = 'imp-wb-approval-title-wrap';
  const headIcon = makeIcon(doc, 'shield-alert');
  headIcon.className = 'imp-wb-approval-icon';
  const titleEl = doc.createElement('h2');
  titleEl.className = 'imp-wb-approval-title';
  titleEl.id = `${APPROVAL_CARD_ID}-title`;
  root.setAttribute('aria-labelledby', titleEl.id);
  titleWrap.append(headIcon, titleEl);

  const pager = doc.createElement('div');
  pager.className = 'imp-wb-approval-pager';
  pager.dataset['part'] = 'pager';
  pager.hidden = true;
  const prevBtn = doc.createElement('button');
  prevBtn.type = 'button';
  prevBtn.className = 'imp-wb-approval-nav';
  prevBtn.dataset['part'] = 'prev';
  prevBtn.setAttribute('aria-label', 'Previous approval request');
  prevBtn.appendChild(makeIcon(doc, 'chevron-left'));
  const countEl = doc.createElement('span');
  countEl.className = 'imp-wb-approval-count';
  countEl.dataset['part'] = 'queue-count';
  const nextBtn = doc.createElement('button');
  nextBtn.type = 'button';
  nextBtn.className = 'imp-wb-approval-nav';
  nextBtn.dataset['part'] = 'next';
  nextBtn.setAttribute('aria-label', 'Next approval request');
  nextBtn.appendChild(makeIcon(doc, 'chevron-right'));
  pager.append(prevBtn, countEl, nextBtn);
  head.append(titleWrap, pager);

  const subjectBtn = doc.createElement('button');
  subjectBtn.type = 'button';
  subjectBtn.className = 'imp-wb-approval-domain';
  subjectBtn.dataset['part'] = 'domain';
  subjectBtn.setAttribute('aria-expanded', 'false');
  const subjectText = doc.createElement('span');
  subjectText.className = 'imp-wb-approval-domain-text';
  subjectBtn.appendChild(subjectText);

  const meta = doc.createElement('div');
  meta.className = 'imp-wb-approval-meta';
  const agentEl = doc.createElement('span');
  agentEl.className = 'imp-wb-approval-agent';
  agentEl.dataset['part'] = 'agent';
  const metaSep = doc.createElement('span');
  metaSep.className = 'imp-wb-approval-sep';
  metaSep.setAttribute('aria-hidden', 'true');
  metaSep.textContent = '\u00b7';
  metaSep.hidden = true;
  const taskBtn = doc.createElement('button');
  taskBtn.type = 'button';
  taskBtn.className = 'imp-wb-approval-task';
  taskBtn.dataset['part'] = 'task-link';
  taskBtn.hidden = true;
  const taskText = doc.createElement('span');
  taskText.className = 'imp-wb-approval-task-text';
  taskText.dataset['part'] = 'task-text';
  taskText.hidden = true;
  meta.append(agentEl, metaSep, taskBtn, taskText);

  const reasonEl = doc.createElement('p');
  reasonEl.className = 'imp-wb-approval-reason';
  reasonEl.dataset['part'] = 'reason';
  const reasonToggle = doc.createElement('button');
  reasonToggle.type = 'button';
  reasonToggle.className = 'imp-wb-approval-more';
  reasonToggle.dataset['part'] = 'reason-toggle';
  reasonToggle.hidden = true;

  const cmdEl = doc.createElement('pre');
  cmdEl.className = 'imp-wb-approval-cmd';
  cmdEl.dataset['part'] = 'command';
  cmdEl.hidden = true;

  const noteEl = doc.createElement('p');
  noteEl.className = 'imp-wb-approval-note';
  noteEl.dataset['part'] = 'scope-note';
  noteEl.textContent = SHELL_NET_SCOPE_NOTE;
  noteEl.hidden = true;

  const actions = doc.createElement('div');
  actions.className = 'imp-wb-approval-actions';
  actions.dataset['part'] = 'actions';
  const makeActionBtn = (
    decision: ApprovalDecision,
    variant: 'primary' | 'secondary' | 'danger',
    label: string,
  ): ImpButton => {
    const btn = doc.createElement('imp-button') as ImpButton;
    btn.variant = variant;
    btn.size = 'md';
    btn.dataset['decision'] = decision;
    btn.textContent = label;
    return btn;
  };
  const onceBtn = makeActionBtn('allow_once', 'primary', 'Allow once');
  const sessionBtn = makeActionBtn('allow_session', 'secondary', '');
  const sessionLabel = doc.createElement('span');
  sessionLabel.textContent = 'Allow 30m';
  sessionBtn.appendChild(sessionLabel);
  const denyBtn = makeActionBtn('deny', 'danger', 'Deny');
  actions.append(onceBtn, sessionBtn, denyBtn);

  const amendDetails = doc.createElement('details');
  amendDetails.className = 'imp-wb-approval-amend';
  amendDetails.dataset['part'] = 'amend';
  const amendSummary = doc.createElement('summary');
  amendSummary.className = 'imp-wb-approval-amend-summary';
  amendSummary.textContent = 'Edit domain';
  const amendForm = doc.createElement('form');
  amendForm.className = 'imp-wb-approval-amend-form';
  const amendInput = doc.createElement('input');
  amendInput.type = 'text';
  amendInput.className = 'imp-wb-approval-amend-input';
  amendInput.dataset['part'] = 'amend-input';
  amendInput.autocomplete = 'off';
  amendInput.setAttribute('autocapitalize', 'none');
  amendInput.setAttribute('spellcheck', 'false');
  amendInput.setAttribute('aria-label', 'Amended domain');
  const amendBtn = makeActionBtn('amend', 'secondary', 'Allow edited');
  amendForm.append(amendInput, amendBtn);
  amendDetails.append(amendSummary, amendForm);

  root.append(head, subjectBtn, meta, reasonEl, reasonToggle, cmdEl, noteEl, actions, amendDetails);

  function currentIndex(): number {
    const list = itemsSig.peek();
    if (list.length === 0) return -1;
    const aid = activeIdSig.peek();
    if (aid) {
      const idx = list.findIndex((it) => it.id === aid);
      if (idx >= 0) return idx;
    }
    return 0;
  }

  function currentItem(): ToolAccessApprovalItem | null {
    const idx = currentIndex();
    return idx >= 0 ? (itemsSig.peek()[idx] ?? null) : null;
  }

  function markResolved(id: string): void {
    mutationGen += 1;
    resolvedGenById.set(id, mutationGen);
    if (resolvedGenById.size > MAX_RECENTLY_RESOLVED) {
      const oldest = resolvedGenById.keys().next().value;
      if (oldest !== undefined) resolvedGenById.delete(oldest);
    }
  }

  function applyQueue(incoming: readonly ToolAccessApprovalItem[]): void {
    const prev = itemsSig.peek();
    const byId = new Map(incoming.map((it) => [it.id, it]));
    const next: ToolAccessApprovalItem[] = [];
    for (const old of prev) {
      const updated = byId.get(old.id);
      if (updated) {
        next.push(updated);
        byId.delete(old.id);
      }
    }
    for (const fresh of byId.values()) next.push(fresh);
    const prevId = activeIdSig.peek();
    const prevIdx = prevId ? prev.findIndex((it) => it.id === prevId) : -1;
    let nextActive: string | null = null;
    if (next.length > 0) {
      if (prevId && next.some((it) => it.id === prevId)) {
        nextActive = prevId;
      } else {
        const clamped = prevIdx >= 0 ? Math.min(prevIdx, next.length - 1) : 0;
        nextActive = next[clamped]?.id ?? null;
      }
    }
    itemsSig.value = Object.freeze(next);
    activeIdSig.value = nextActive;
    render();
  }

  function removeLocal(id: string): boolean {
    const prev = itemsSig.peek();
    const next = prev.filter((it) => it.id !== id);
    if (next.length === prev.length) return false;
    applyQueue(next);
    return true;
  }

  function render(): void {
    if (disposed) return;
    const list = itemsSig.peek();
    const idx = currentIndex();
    const item = idx >= 0 ? (list[idx] ?? null) : null;
    if (!item) {
      renderedId = null;
      domainExpanded = false;
      reasonExpanded = false;
      amendDetails.open = false;
      amendInput.value = '';
      delete root.dataset['approvalId'];
      delete root.dataset['action'];
      delete root.dataset['busy'];
      root.hidden = true;
      return;
    }

    const isNet = isNetApproval(item);
    const rawSubject = approvalSubject(item);
    const safeSubject = escapeApprovalText(rawSubject);
    if (renderedId !== item.id) {
      renderedId = item.id;
      domainExpanded = false;
      reasonExpanded = false;
      amendDetails.open = false;
      amendInput.value = rawSubject;
    }

    root.hidden = false;
    root.dataset['approvalId'] = item.id;
    root.dataset['action'] = isNet ? 'net' : (item.action ?? 'tool');
    const busy = inFlightIds.has(item.id);
    if (busy) root.dataset['busy'] = 'true';
    else delete root.dataset['busy'];

    setText(titleEl, isNet ? 'Network access' : 'Tool access');

    const multi = list.length > 1;
    pager.hidden = !multi;
    if (multi) {
      setText(countEl, `${idx + 1} of ${list.length}`);
      prevBtn.disabled = idx <= 0;
      nextBtn.disabled = idx >= list.length - 1;
    }

    const canExpandDomain = safeSubject.length > DOMAIN_EXPAND_THRESHOLD;
    setText(subjectText, safeSubject);
    subjectBtn.title = safeSubject;
    subjectBtn.dataset['expanded'] = domainExpanded ? 'true' : 'false';
    subjectBtn.dataset['expandable'] = canExpandDomain ? 'true' : 'false';
    subjectBtn.setAttribute('aria-expanded', domainExpanded ? 'true' : 'false');
    subjectBtn.disabled = !canExpandDomain;

    setText(agentEl, formatApprovalAgent(item.agent));
    if (item.taskId) {
      const safeId = escapeApprovalText(item.taskId);
      const label = item.taskTitle ? `${safeId} \u00b7 ${escapeApprovalText(item.taskTitle)}` : safeId;
      const clickable = Boolean(opts.onOpenTask) && (opts.canOpenTask ? opts.canOpenTask() : true);
      metaSep.hidden = false;
      taskBtn.hidden = !clickable;
      taskText.hidden = clickable;
      if (clickable) {
        setText(taskBtn, label);
        taskBtn.title = `Open ${label}`;
        taskBtn.dataset['taskId'] = item.taskId;
      } else {
        setText(taskText, label);
        taskText.title = label;
      }
    } else {
      metaSep.hidden = true;
      taskBtn.hidden = true;
      taskText.hidden = true;
    }

    const safeReason = escapeApprovalText(item.reason);
    reasonEl.hidden = safeReason.length === 0;
    setText(reasonEl, safeReason);
    reasonEl.dataset['expanded'] = reasonExpanded ? 'true' : 'false';
    const canExpandReason = safeReason.length > REASON_EXPAND_THRESHOLD;
    reasonToggle.hidden = !canExpandReason;
    if (canExpandReason) {
      setText(reasonToggle, reasonExpanded ? 'Show less' : 'Show more');
      reasonToggle.setAttribute('aria-expanded', reasonExpanded ? 'true' : 'false');
    }

    if (item.command) {
      const safeCmd = escapeApprovalText(item.command);
      cmdEl.hidden = false;
      setText(cmdEl, safeCmd);
    } else {
      cmdEl.hidden = true;
      setText(cmdEl, '');
    }

    noteEl.hidden = !(isNet && item.tool?.toLowerCase() === 'run_shell_command');

    const ttlLabel = formatApprovalTtl(item.ttlSecs, isNet);
    setText(sessionLabel, `Allow ${ttlLabel}`);
    sessionBtn.setAttribute('aria-label', `Allow session (${ttlLabel})`);
    sessionBtn.title = `Allow for session (${ttlLabel})`;

    onceBtn.disabled = busy;
    sessionBtn.disabled = busy;
    denyBtn.disabled = busy;

    const allowAmend = item.choices.length === 0 || item.choices.includes('amend');
    amendDetails.hidden = !allowAmend;
    setText(amendSummary, isNet ? 'Edit domain' : 'Edit target');
    amendInput.setAttribute('aria-label', isNet ? 'Amended domain' : 'Amended target');
    amendInput.placeholder = isNet ? 'api.example.com' : 'Scoped target';
    amendInput.disabled = busy;
    amendBtn.disabled = busy;
  }

  function step(delta: -1 | 1): void {
    const list = itemsSig.peek();
    if (list.length <= 1) return;
    const idx = currentIndex();
    const nextIdx = Math.max(0, Math.min(list.length - 1, idx + delta));
    const next = list[nextIdx];
    if (!next || next.id === activeIdSig.peek()) return;
    activeIdSig.value = next.id;
    render();
  }

  async function runRefresh(forceProbe: boolean): Promise<void> {
    if (disposed || !enabled) return;
    if (opts.isOffline?.()) return;
    if (endpointMissing && !forceProbe) return;
    const startedGen = mutationGen;
    const storeId = getStoreId();
    const reqAc = new AbortController();
    fetchAc = reqAc;
    let res: ApprovalFetchResult;
    try {
      res = await opts.fetchPending({ storeId, signal: reqAc.signal });
    } catch {
      res = { ok: false, status: 0, items: [] };
    } finally {
      if (fetchAc === reqAc) fetchAc = null;
    }
    if (disposed || reqAc.signal.aborted || storeId !== getStoreId()) return;
    if (!res.ok) {
      if (res.status === 404) endpointMissing = true;
      return;
    }
    endpointMissing = false;
    const filtered = res.items.filter((it) => {
      const rGen = resolvedGenById.get(it.id);
      return rGen === undefined || rGen <= startedGen;
    });
    for (const [id, rGen] of [...resolvedGenById.entries()]) {
      if (rGen <= startedGen) resolvedGenById.delete(id);
    }
    applyQueue(filtered);
  }

  function refresh(rOpts?: { readonly forceProbe?: boolean }): Promise<void> {
    if (disposed || !enabled) return Promise.resolve();
    const force = rOpts?.forceProbe === true;
    if (fetchInFlight) {
      queuedRefresh = true;
      if (force) queuedForceProbe = true;
      return fetchInFlight;
    }
    const job = (async (): Promise<void> => {
      let nextForce = force;
      do {
        queuedRefresh = false;
        queuedForceProbe = false;
        await runRefresh(nextForce);
        nextForce = queuedForceProbe;
      } while (queuedRefresh && !disposed);
    })().finally(() => {
      if (fetchInFlight === job) fetchInFlight = null;
    });
    fetchInFlight = job;
    return job;
  }

  async function submitFor(
    item: ToolAccessApprovalItem,
    decision: ApprovalDecision,
    amendedTarget?: string,
  ): Promise<void> {
    if (disposed || inFlightIds.has(item.id)) return;
    const isNet = isNetApproval(item);
    const cleanAmended = decision === 'amend' ? (amendedTarget ?? '').trim() : undefined;
    if (decision === 'amend' && !cleanAmended) {
      emitToast({
        title: isNet ? 'Enter a domain to allow.' : 'Enter a target to allow.',
        tone: 'warn',
        durationMs: 3500,
      });
      return;
    }
    inFlightIds.add(item.id);
    render();
    let outcome: ApprovalRespondOutcome;
    try {
      outcome = await opts.respond({
        id: item.id,
        decision,
        ...(cleanAmended !== undefined ? { amendedTarget: cleanAmended } : {}),
        storeId: getStoreId(),
        signal: ac.signal,
      });
    } catch (err: unknown) {
      const msg = err instanceof Error && err.message.trim()
        ? err.message.trim()
        : 'Network error while submitting approval. Check connection and retry.';
      outcome = { ok: false, status: 0, conflict: false, retryable: true, error: msg };
    } finally {
      inFlightIds.delete(item.id);
    }
    if (disposed || ac.signal.aborted) return;

    if (outcome.ok) {
      markResolved(item.id);
      removeLocal(item.id);
      const resolvedItem = outcome.item ?? item;
      const subj = outcome.item
        ? approvalSubject(outcome.item)
        : (cleanAmended ?? approvalSubject(item));
      const ttlLabel = formatApprovalTtl(resolvedItem.ttlSecs ?? item.ttlSecs, isNetApproval(resolvedItem));
      const msg = formatApprovalToast(decision, subj, ttlLabel);
      emitToast({ title: msg.title, tone: msg.tone, durationMs: 3000 });
      dispatchSync({ kind: 'resolved', id: item.id });
      return;
    }

    if (outcome.conflict) {
      markResolved(item.id);
      removeLocal(item.id);
      emitToast({ title: 'Already resolved', tone: 'neutral', durationMs: 2500 });
      dispatchSync({ kind: 'resolved', id: item.id });
      void refresh();
      return;
    }

    render();
    if (resolvedGenById.has(item.id)) return;
    emitToast({
      title: outcome.retryable ? 'Could not send approval' : 'Approval rejected',
      description: escapeApprovalText(outcome.error),
      tone: 'danger',
      durationMs: 5000,
      ...(outcome.retryable
        ? {
            action: {
              label: 'Retry',
              onAction: () => submitFor(item, decision, cleanAmended),
            },
          }
        : {}),
    });
  }

  function submit(decision: ApprovalDecision, amendedTarget?: string): Promise<void> {
    const item = currentItem();
    if (!item) return Promise.resolve();
    return submitFor(item, decision, amendedTarget ?? (decision === 'amend' ? amendInput.value : undefined));
  }

  function handleEvent(
    kind: string,
    target?: string,
    payload?: Readonly<Record<string, unknown>>,
  ): void {
    if (disposed) return;
    if (kind === TOOL_ACCESS_RESOLVED_EVENT) {
      const id = extractApprovalEventId(target, payload);
      if (id) {
        markResolved(id);
        removeLocal(id);
        dispatchSync({ kind: 'resolved', id });
      } else {
        dispatchSync({ kind: 'changed' });
        void refresh();
      }
      return;
    }
    if (kind === TOOL_ACCESS_REQUESTED_EVENT) {
      const id = extractApprovalEventId(target, payload);
      if (id) resolvedGenById.delete(id);
      dispatchSync({ kind: 'requested', ...(id ? { id } : {}) });
      if (enabled) {
        void refresh({ forceProbe: true });
      }
    }
  }

  function handleNode(node: ApprovalNodeHint): void {
    if (disposed || !node.id) return;
    const isTracked = itemsSig.peek().some((it) => it.id === node.id);
    if (!node.tags.includes('inbox') && !isTracked) return;
    if (node.deleted || !node.tags.includes('inbox')) {
      handleNodeDeleted(node.id);
      return;
    }
    const bodyKind = node.body
      ? (asTrimmed(node.body['inbox_kind']) ?? asTrimmed(node.body['kind']) ?? '').toLowerCase()
      : '';
    if (bodyKind && bodyKind !== TOOL_ACCESS_KIND && !isTracked) return;
    const bodyStatus = node.body ? (asTrimmed(node.body['status']) ?? '').toLowerCase() : '';
    const hasTerminalTag = node.tags.some((t) => t.startsWith('status:') && t !== 'status:pending');
    if ((bodyStatus && bodyStatus !== 'pending') || hasTerminalTag) {
      markResolved(node.id);
      removeLocal(node.id);
      if (isTracked || bodyKind === TOOL_ACCESS_KIND) {
        dispatchSync({ kind: 'resolved', id: node.id });
      }
      return;
    }
    if (bodyKind === TOOL_ACCESS_KIND || isTracked) {
      resolvedGenById.delete(node.id);
      void refresh();
    }
  }

  function handleNodeDeleted(id: string): void {
    if (disposed || !id) return;
    if (!itemsSig.peek().some((it) => it.id === id)) return;
    markResolved(id);
    removeLocal(id);
    dispatchSync({ kind: 'resolved', id });
  }

  function reset(): void {
    if (disposed) return;
    fetchAc?.abort();
    fetchAc = null;
    endpointMissing = false;
    resolvedGenById.clear();
    mutationGen += 1;
    applyQueue([]);
  }

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    fetchAc?.abort();
    fetchAc = null;
    opts.signal.removeEventListener('abort', onOuterAbort);
    ac.abort();
    root.remove();
  }

  prevBtn.addEventListener('click', () => step(-1), { signal: ac.signal });
  nextBtn.addEventListener('click', () => step(1), { signal: ac.signal });
  subjectBtn.addEventListener('click', () => {
    if (subjectBtn.disabled) return;
    domainExpanded = !domainExpanded;
    render();
  }, { signal: ac.signal });
  reasonToggle.addEventListener('click', () => {
    reasonExpanded = !reasonExpanded;
    render();
  }, { signal: ac.signal });
  taskBtn.addEventListener('click', () => {
    const item = currentItem();
    if (item?.taskId && opts.onOpenTask) opts.onOpenTask(item.taskId);
  }, { signal: ac.signal });
  onceBtn.addEventListener('imp-action', () => { void submit('allow_once'); }, { signal: ac.signal });
  sessionBtn.addEventListener('imp-action', () => { void submit('allow_session'); }, { signal: ac.signal });
  denyBtn.addEventListener('imp-action', () => { void submit('deny'); }, { signal: ac.signal });
  amendBtn.addEventListener('imp-action', () => { void submit('amend', amendInput.value); }, { signal: ac.signal });
  amendForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    void submit('amend', amendInput.value);
  }, { signal: ac.signal });

  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener(WORKBENCH_TOOL_ACCESS_EVENT, (ev: Event) => {
      const detail = (ev as CustomEvent<ToolAccessSyncEventDetail | undefined>).detail;
      if (!detail || detail.source === 'workbench') return;
      if (detail.storeId && detail.storeId !== getStoreId()) return;
      if (detail.kind === 'resolved' && detail.id) {
        markResolved(detail.id);
        removeLocal(detail.id);
      } else {
        void refresh();
      }
    }, { signal: ac.signal });
    if (enabled) {
      doc.addEventListener('visibilitychange', () => {
        if (doc.visibilityState === 'visible') void refresh();
      }, { signal: ac.signal });
    }
  }

  return {
    element: root,
    items: itemsSig,
    activeId: activeIdSig,
    refresh,
    handleEvent,
    handleNode,
    handleNodeDeleted,
    reset,
    syncTaskLink: render,
    step,
    submit,
    dispose,
  };
}
