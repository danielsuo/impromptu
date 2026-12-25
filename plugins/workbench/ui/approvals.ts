// Workbench one-tap approval card (textContent-only, no focus theft).

import { formatDuration } from '@imp/core/format';
import type { ImpClient } from '@imp/core/host/client';
import { type ReadonlySignal, signal } from '@imp/core/reactive';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast';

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
  readonly shouldRefreshOnVisible?: () => boolean;
  readonly canOpenTask?: () => boolean;
  readonly onOpenTask?: (taskId: string) => void;
  readonly fetchPending: (opts: { readonly storeId: string; readonly signal: AbortSignal }) => Promise<ApprovalFetchResult>;
  readonly respond: (input: ApprovalRespondInput) => Promise<ApprovalRespondOutcome>;
  readonly notify?: (opts: ToastOptions) => void;
}

export interface ApprovalRefreshOptions {
  readonly forceProbe?: boolean;
  /** Queues one post-settle refresh when an approval mutation arrives during an in-flight GET. */
  readonly invalidate?: boolean;
  /** Known requested approval ID; suppresses duplicate refetch if already returned by the active/settled GET. */
  readonly expectedId?: string;
  /** Authoritative pending approval count (e.g. `chrome_summary.open_approvals`) for duplicate-refetch suppression. */
  readonly expectedCount?: number;
}

export type ApprovalPendingSource =
  | Pick<ImpClient, 'json'>
  | ((input: string, init?: RequestInit) => Promise<Response>);

export interface WorkbenchApprovalsController {
  readonly element: HTMLElement;
  readonly items: ReadonlySignal<readonly ToolAccessApprovalItem[]>;
  readonly activeId: ReadonlySignal<string | null>;
  refresh(opts?: ApprovalRefreshOptions): Promise<void>;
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

const INVISIBLE_RE = /[\u0000-\u001f\u007f-\u009f\u00ad\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff\u{e0000}-\u{e007f}]/gu;

function netScope(scope: string | null): string | null {
  return scope?.toLowerCase().startsWith('net:') ? scope.slice(4).trim() : null;
}

function pickStr(r: Readonly<Record<string, unknown>> | undefined, ...keys: string[]): string | null {
  if (!r) return null;
  for (const k of keys) {
    const s = asTrimmed(r[k]);
    if (s) return s;
  }
  return null;
}

function readKind(r?: Readonly<Record<string, unknown>>): string {
  return (pickStr(r, 'inbox_kind', 'kind') ?? '').toLowerCase();
}

function withStore(base: string, sep: string, storeId?: string): string {
  const clean = (storeId ?? '').trim();
  return !clean || clean === 'default' ? base : `${base}${sep}store_id=${encodeURIComponent(clean)}`;
}

function netErr(err: unknown): ApprovalRespondOutcome {
  const error = (err instanceof Error && err.message.trim())
    || 'Network error while submitting approval. Check connection and retry.';
  return { ok: false, status: 0, conflict: false, retryable: true, error };
}

/** Escapes control, bidi, and invisible format characters for textContent. */
export function escapeApprovalText(raw: string): string {
  if (!raw) return '';
  return raw.replace(INVISIBLE_RE, (ch) => {
    const cp = ch.codePointAt(0)!;
    return cp === 9 ? '\\t' : cp === 10 ? '\\n' : cp === 13 ? '\\r' : `\\u{${cp.toString(16).toUpperCase()}}`;
  });
}

export function isNetApproval(item: Pick<ToolAccessApprovalItem, 'action' | 'scope' | 'domain'>): boolean {
  return item.action?.toLowerCase() === 'net' || netScope(item.scope) !== null || Boolean(item.domain);
}

export function effectiveApprovalTtlSecs(ttlSecs: number | null | undefined, isNet: boolean): number {
  const raw = Math.max(1, typeof ttlSecs === 'number' && Number.isFinite(ttlSecs) ? Math.floor(ttlSecs) : DEFAULT_APPROVAL_TTL_SECS);
  return isNet ? Math.min(MAX_NET_APPROVAL_TTL_SECS, raw) : raw;
}

export function formatApprovalTtl(ttlSecs: number | null | undefined, isNet: boolean): string {
  return formatDuration(effectiveApprovalTtlSecs(ttlSecs, isNet) * 1000, { maxDecimals: 0 });
}

export function approvalSubject(item: ToolAccessApprovalItem): string {
  return isNetApproval(item)
    ? item.domain ?? item.target ?? (netScope(item.scope) || item.tool || 'network')
    : item.target ?? item.scope ?? item.tool ?? 'tool';
}

export function formatApprovalAgent(raw: string): string {
  const bare = raw.trim().replace(/^@+/, '').replace(/^agent:/, '');
  return `@${escapeApprovalText(bare || 'agent')}`;
}

export function buildPendingApprovalsUrl(storeId?: string): string {
  return withStore(`/api/inbox?status=pending&kind=${TOOL_ACCESS_KIND}`, '&', storeId);
}

export function buildApprovalRespondUrl(id: string, storeId?: string): string {
  return withStore(`/api/inbox/${encodeURIComponent(id)}/respond`, '?', storeId);
}

export function parseToolAccessApprovalItem(raw: unknown): ToolAccessApprovalItem | null {
  if (!isRecord(raw) || readKind(raw) !== TOOL_ACCESS_KIND) return null;
  const id = pickStr(raw, 'id', 'inbox_node_id', 'node_id');
  if (!id) return null;
  const s = (k: string): string | null => asTrimmed(raw[k]);
  const n = (k: string): number | null => asFiniteInt(raw[k]);
  const scope = s('scope');
  const sn = netScope(scope) ?? '';
  const action = s('action')?.toLowerCase() ?? (sn ? 'net' : null);
  const target = s('target');
  const ttl = n('ttl_secs');
  return Object.freeze({
    id,
    nodeVersion: Math.max(0, n('node_version') ?? 0),
    status: (s('status') ?? 'pending').toLowerCase(),
    agent: pickStr(raw, 'agent', 'principal') ?? 'agent',
    tool: s('tool'),
    scope,
    action,
    target,
    domain: s('domain') ?? (action === 'net' ? (sn || target) : null),
    command: s('command'),
    reason: pickStr(raw, 'reason', 'prompt') ?? '',
    ttlSecs: ttl !== null && ttl >= 0 ? ttl : null,
    choices: Object.freeze(Array.isArray(raw['choices']) ? raw['choices'].map(asTrimmed).filter((c): c is string => c !== null) : []),
    decision: s('decision'),
    grantKind: s('grant_kind'),
    oneShot: typeof raw['one_shot'] === 'boolean' ? raw['one_shot'] : null,
    grantId: s('grant_id'),
    expiresAt: n('expires_at'),
    taskId: s('task_id'),
    taskTitle: s('task_title'),
    updatedMs: n('updated_ms') ?? 0,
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

function readErrorStatus(err: unknown): number {
  if (typeof err !== 'object' || err === null || !('status' in err)) return 0;
  const raw = (err as { readonly status?: unknown }).status;
  return typeof raw === 'number' && Number.isFinite(raw) && raw >= 0 ? Math.trunc(raw) : 0;
}

interface SharedFlight { readonly ac: AbortController; readonly p: Promise<ApprovalFetchResult>; n: number; }
const flights = new WeakMap<ApprovalPendingSource, Map<string, SharedFlight>>();

async function runGet(source: ApprovalPendingSource, url: string, signal: AbortSignal): Promise<ApprovalFetchResult> {
  const init: RequestInit = { method: 'GET', headers: { accept: 'application/json' }, cache: 'no-cache', signal };
  const pack = (body: unknown, status: number): ApprovalFetchResult =>
    isRecord(body) && Array.isArray(body['items'])
      ? { ok: true, status, items: parsePendingApprovalsPayload(body) }
      : { ok: false, status, items: [] };
  try {
    if (typeof source !== 'function') return pack(await source.json<unknown>(url, init), 200);
    const res = await source(url, init);
    return res.ok ? pack(await res.json().catch(() => null), res.status) : { ok: false, status: res.status, items: [] };
  } catch (err: unknown) {
    return { ok: false, status: signal.aborted || typeof source === 'function' ? 0 : readErrorStatus(err), items: [] };
  }
}

export async function fetchPendingApprovalsHttp(
  source: ApprovalPendingSource,
  opts: { readonly storeId: string; readonly signal: AbortSignal },
): Promise<ApprovalFetchResult> {
  const empty: ApprovalFetchResult = { ok: false, status: 0, items: [] };
  if (opts.signal.aborted) return empty;
  const url = buildPendingApprovalsUrl(opts.storeId);
  let byUrl = flights.get(source);
  if (!byUrl) flights.set(source, (byUrl = new Map()));
  let f = byUrl.get(url);
  if (!f || f.ac.signal.aborted) {
    const ac = new AbortController();
    const cur: SharedFlight = { ac, n: 0, p: runGet(source, url, ac.signal).finally(() => { if (byUrl!.get(url) === cur) byUrl!.delete(url); }) };
    byUrl.set(url, (f = cur));
  }
  f.n += 1;
  return new Promise((resolve) => {
    let done = false;
    const finish = (r: ApprovalFetchResult, aborted: boolean): void => {
      if (done) return;
      done = true;
      opts.signal.removeEventListener('abort', onAbort);
      if (--f.n <= 0 && aborted) f.ac.abort();
      resolve(r);
    };
    const onAbort = (): void => finish(empty, true);
    opts.signal.addEventListener('abort', onAbort, { once: true });
    void f.p.then((r) => finish(r, false));
  });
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
    if (res.ok) return { ok: true, item: isRecord(body) ? parseToolAccessApprovalItem(body['item']) : null };
    const serverMsg = isRecord(body) ? asTrimmed(body['error']) ?? asTrimmed(body['message']) : null;
    const conflict = res.status === 409;
    return {
      ok: false,
      status: res.status,
      conflict,
      retryable: !conflict && isRetryableApprovalStatus(res.status),
      error: serverMsg ?? (conflict ? 'Already resolved' : `Could not submit approval (HTTP ${res.status}).`),
    };
  } catch (err: unknown) {
    return netErr(err);
  }
}

export function extractApprovalEventId(target?: string, payload?: Readonly<Record<string, unknown>>): string | null {
  return (pickStr(payload, 'inbox_node_id', 'node_id', 'id') ?? asTrimmed(target))?.replace(/^node:/, '') ?? null;
}

function decisionPhrase(d: ApprovalDecision, subj: string, ttl: string, ing: boolean): string {
  const clean = escapeApprovalText(subj);
  const s = clean.length > 64 ? `${clean.slice(0, 61)}\u2026` : clean;
  const end = ing ? '\u2026' : '';
  const verb = d === 'deny' ? (ing ? 'Denying' : 'Denied') : (ing ? 'Allowing' : 'Allowed');
  return `${verb} ${s}${d === 'allow_once' ? ' once' : d === 'deny' ? '' : ` for ${ttl}`}${end}`;
}

export function formatApprovalToast(
  decision: ApprovalDecision,
  subject: string,
  ttlLabel: string,
): { readonly title: string; readonly tone: 'ok' | 'neutral' } {
  return { title: decisionPhrase(decision, subject, ttlLabel, false), tone: decision === 'deny' ? 'neutral' : 'ok' };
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

/** Mounts the approval card controller; never calls `.focus()`. */
export function createWorkbenchApprovals(opts: WorkbenchApprovalsOptions): WorkbenchApprovalsController {
  const { doc } = opts;
  const enabled = opts.enabled !== false;
  const ac = new AbortController();
  const sig = { signal: ac.signal };
  const onOuterAbort = (): void => dispose();
  opts.signal.addEventListener('abort', onOuterAbort, { once: true });

  if (typeof customElements !== 'undefined') {
    defineButton();
    defineIcon();
  }

  const itemsSig = signal<readonly ToolAccessApprovalItem[]>(Object.freeze([]));
  const activeIdSig = signal<string | null>(null);
  let baseItems: readonly ToolAccessApprovalItem[] = [];
  const inFlightIds = new Map<string, number>();
  const resolvedGenById = new Map<string, number>();
  let mutationGen = 0;
  let scopeGen = 0;
  let submitSeq = 0;
  let fetchInFlight: Promise<void> | null = null;
  let fetchAc: AbortController | null = null;
  let inflightStoreId: string | null = null;
  let inflightScope = -1;
  let inflightForceProbe = false;
  let queuedRefresh = false;
  let queuedForceProbe = false;
  const inflightExpectedIds = new Set<string>();
  let inflightExpectedCount = -1;
  let endpointMissing = false;
  let renderedId: string | null = null;
  let domainExpanded = false;
  let reasonExpanded = false;
  let disposed = false;

  const getStoreId = (): string => (opts.getStoreId?.() ?? 'default').trim() || 'default';
  const toasts = createWorkingToasts(doc, ac.signal, opts.notify);
  const emitToast = (t: ToastOptions): void => {
    if (!disposed) toasts.emit(t);
  };
  const dispatchSync = (detail: Omit<ToolAccessSyncEventDetail, 'source' | 'storeId'>): void => {
    if (disposed || typeof CustomEvent !== 'function' || typeof doc.dispatchEvent !== 'function') return;
    doc.dispatchEvent(new CustomEvent<ToolAccessSyncEventDetail>(WORKBENCH_TOOL_ACCESS_EVENT, {
      detail: { ...detail, storeId: getStoreId(), source: 'workbench' },
    }));
  };

  const mk = <K extends keyof HTMLElementTagNameMap>(
    tag: K,
    cls: string,
    part?: string,
    hidden = false,
  ): HTMLElementTagNameMap[K] => {
    const e = doc.createElement(tag);
    e.className = `${APPROVAL_CARD_ID}-${cls}`;
    if (part) e.dataset['part'] = part;
    if (hidden) e.hidden = true;
    return e;
  };
  const mkBtn = (cls: string, part: string, hidden = false): HTMLButtonElement => {
    const b = mk('button', cls, part, hidden);
    b.type = 'button';
    return b;
  };
  const mkNav = (part: string, label: string, icon: 'chevron-left' | 'chevron-right'): HTMLButtonElement => {
    const b = mkBtn('nav', part);
    b.setAttribute('aria-label', label);
    b.appendChild(makeIcon(doc, icon));
    return b;
  };

  const root = mk('section', '', undefined, true);
  root.id = root.className = APPROVAL_CARD_ID;
  root.setAttribute('role', 'region');
  root.setAttribute('aria-live', 'polite');
  root.setAttribute('aria-label', 'Pending access approval');
  root.dataset['ptrBlock'] = '';
  const head = mk('div', 'head');
  const titleWrap = mk('div', 'title-wrap');
  const headIcon = makeIcon(doc, 'shield-alert');
  headIcon.className = `${APPROVAL_CARD_ID}-icon`;
  const titleEl = mk('h2', 'title');
  root.setAttribute('aria-labelledby', (titleEl.id = `${APPROVAL_CARD_ID}-title`));
  titleWrap.append(headIcon, titleEl);
  const pager = mk('div', 'pager', 'pager', true);
  const prevBtn = mkNav('prev', 'Previous approval request', 'chevron-left');
  const countEl = mk('span', 'count', 'queue-count');
  const nextBtn = mkNav('next', 'Next approval request', 'chevron-right');
  pager.append(prevBtn, countEl, nextBtn);
  head.append(titleWrap, pager);
  const subjectBtn = mkBtn('domain', 'domain');
  subjectBtn.setAttribute('aria-expanded', 'false');
  const subjectText = mk('span', 'domain-text');
  subjectBtn.append(subjectText);
  const meta = mk('div', 'meta');
  const agentEl = mk('span', 'agent', 'agent');
  const metaSep = mk('span', 'sep', undefined, true);
  metaSep.setAttribute('aria-hidden', 'true');
  metaSep.textContent = '\u00b7';
  const taskBtn = mkBtn('task', 'task-link', true);
  const taskText = mk('span', 'task-text', 'task-text', true);
  meta.append(agentEl, metaSep, taskBtn, taskText);
  const reasonEl = mk('p', 'reason', 'reason');
  const reasonToggle = mkBtn('more', 'reason-toggle', true);
  const cmdEl = mk('pre', 'cmd', 'command', true);
  const noteEl = mk('p', 'note', 'scope-note', true);
  noteEl.textContent = SHELL_NET_SCOPE_NOTE;
  const actions = mk('div', 'actions', 'actions');
  const mkAct = (d: ApprovalDecision, v: 'primary' | 'secondary' | 'danger', label: string): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.variant = v; b.size = 'md'; b.dataset['decision'] = d; b.textContent = label;
    b.addEventListener('imp-action', () => { void submit(d); }, sig);
    return b;
  };
  const onceBtn = mkAct('allow_once', 'primary', 'Allow once');
  const sessionBtn = mkAct('allow_session', 'secondary', '');
  const sessionLabel = doc.createElement('span');
  sessionLabel.textContent = 'Allow 30m';
  sessionBtn.append(sessionLabel);
  const denyBtn = mkAct('deny', 'danger', 'Deny');
  actions.append(onceBtn, sessionBtn, denyBtn);
  const amendDetails = mk('details', 'amend', 'amend');
  const amendSummary = mk('summary', 'amend-summary');
  amendSummary.textContent = 'Edit domain';
  const amendForm = mk('form', 'amend-form');
  const amendInput = mk('input', 'amend-input', 'amend-input');
  amendInput.type = 'text'; amendInput.autocomplete = 'off';
  amendInput.setAttribute('autocapitalize', 'none');
  amendInput.setAttribute('spellcheck', 'false');
  amendInput.setAttribute('aria-label', 'Amended domain');
  const amendBtn = mkAct('amend', 'secondary', 'Allow edited');
  amendForm.append(amendInput, amendBtn);
  amendDetails.append(amendSummary, amendForm);
  root.append(head, subjectBtn, meta, reasonEl, reasonToggle, cmdEl, noteEl, actions, amendDetails);

  const hasItem = (id: string): boolean => baseItems.some((it) => it.id === id);
  const currentIndex = (): number => {
    const l = itemsSig.peek();
    return l.length ? Math.max(0, l.findIndex((it) => it.id === activeIdSig.peek())) : -1;
  };
  const currentItem = (): ToolAccessApprovalItem | null => itemsSig.peek()[currentIndex()] ?? null;
  function projectQueue(prefer?: string | null): void {
    const prev = itemsSig.peek();
    const next = inFlightIds.size ? baseItems.filter((it) => !inFlightIds.has(it.id)) : [...baseItems];
    const pid = activeIdSig.peek();
    const pi = pid ? prev.findIndex((it) => it.id === pid) : -1;
    const pick = (id?: string | null): string | null => (id && next.some((it) => it.id === id) ? id : null);
    if (next.length || prev.length) itemsSig.value = Object.freeze(next);
    activeIdSig.value = next.length ? (pick(prefer) ?? pick(pid) ?? next[pi >= 0 ? Math.min(pi, next.length - 1) : 0]?.id ?? null) : null;
    render();
  }
  function applyQueue(incoming: readonly ToolAccessApprovalItem[]): void {
    const byId = new Map(incoming.map((it) => [it.id, it]));
    const m: ToolAccessApprovalItem[] = [];
    for (const o of baseItems) { const u = byId.get(o.id); if (u) { m.push(u); byId.delete(o.id); } }
    baseItems = [...m, ...byId.values()];
    projectQueue();
  }
  function resolveLocal(id: string, sync = false, force = false): void {
    resolvedGenById.set(id, ++mutationGen);
    if (resolvedGenById.size > MAX_RECENTLY_RESOLVED) resolvedGenById.delete(resolvedGenById.keys().next().value!);
    const next = baseItems.filter((it) => it.id !== id);
    if (next.length !== baseItems.length) { baseItems = next; projectQueue(); }
    else if (force) projectQueue();
    if (sync) dispatchSync({ kind: 'resolved', id });
  }

  const MODAL_SEL =
    "dialog[open],imp-dialog[open],imp-confirm-gate[open],imp-sheet[open],imp-drawer[open][aria-modal='true']";
  let modalMo: MutationObserver | null = null;
  const setOccluded = (on: boolean): void => {
    if (on) {
      if (root.dataset['modalOccluded'] !== 'true') root.dataset['modalOccluded'] = 'true';
    } else if ('modalOccluded' in root.dataset) {
      delete root.dataset['modalOccluded'];
    }
  };
  const syncModal = (): void => setOccluded(Boolean(doc.body?.querySelector?.(MODAL_SEL)));

  // Watch modals only while visible (no root body:has() or resting observer).
  function setModalWatch(on: boolean): void {
    if (!on) {
      modalMo?.disconnect();
      modalMo = null;
      setOccluded(false);
      return;
    }
    syncModal();
    const Mo = doc.defaultView?.MutationObserver;
    if (modalMo || !doc.body || typeof Mo !== 'function') return;
    modalMo = new Mo(syncModal);
    modalMo.observe(doc.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['open', 'aria-modal'] });
  }

  const resetDraft = (id: string | null, val: string): void => {
    renderedId = id;
    domainExpanded = reasonExpanded = amendDetails.open = false;
    amendInput.value = val;
  };

  function render(): void {
    if (disposed) return;
    const list = itemsSig.peek();
    const idx = currentIndex();
    const item = idx >= 0 ? (list[idx] ?? null) : null;
    const ds = root.dataset;
    if (!item) {
      resetDraft(null, '');
      delete ds['approvalId']; delete ds['action']; delete ds['busy'];
      root.hidden = true;
      setModalWatch(false);
      return;
    }
    const isNet = isNetApproval(item);
    const rawSubj = approvalSubject(item);
    const subj = escapeApprovalText(rawSubj);
    if (renderedId !== item.id) resetDraft(item.id, rawSubj);
    root.hidden = false;
    setModalWatch(true);
    ds['approvalId'] = item.id;
    ds['action'] = isNet ? 'net' : (item.action ?? 'tool');
    const busy = inFlightIds.has(item.id);
    if (busy) ds['busy'] = 'true'; else delete ds['busy'];
    setText(titleEl, `${isNet ? 'Network' : 'Tool'} access`);
    if (!(pager.hidden = list.length <= 1)) {
      setText(countEl, `${idx + 1} of ${list.length}`);
      prevBtn.disabled = idx <= 0;
      nextBtn.disabled = idx >= list.length - 1;
    }
    const canD = subj.length > DOMAIN_EXPAND_THRESHOLD;
    setText(subjectText, (subjectBtn.title = subj));
    subjectBtn.setAttribute('aria-expanded', (subjectBtn.dataset['expanded'] = String(domainExpanded)));
    subjectBtn.dataset['expandable'] = String(canD);
    subjectBtn.disabled = !canD;
    setText(agentEl, formatApprovalAgent(item.agent));
    if (item.taskId) {
      const sid = escapeApprovalText(item.taskId);
      const lbl = item.taskTitle ? `${sid} \u00b7 ${escapeApprovalText(item.taskTitle)}` : sid;
      const click = Boolean(opts.onOpenTask) && (opts.canOpenTask?.() ?? true);
      metaSep.hidden = false; taskBtn.hidden = !click; taskText.hidden = click;
      const tgt = click ? taskBtn : taskText;
      setText(tgt, lbl);
      tgt.title = click ? `Open ${lbl}` : lbl;
      if (click) taskBtn.dataset['taskId'] = item.taskId;
    } else metaSep.hidden = taskBtn.hidden = taskText.hidden = true;
    const reason = escapeApprovalText(item.reason);
    reasonEl.hidden = !reason;
    setText(reasonEl, reason);
    const rExp = (reasonEl.dataset['expanded'] = String(reasonExpanded));
    if (!(reasonToggle.hidden = reason.length <= REASON_EXPAND_THRESHOLD)) {
      setText(reasonToggle, `Show ${reasonExpanded ? 'less' : 'more'}`);
      reasonToggle.setAttribute('aria-expanded', rExp);
    }
    setText(cmdEl, !(cmdEl.hidden = !item.command) && item.command ? escapeApprovalText(item.command) : '');
    noteEl.hidden = !(isNet && item.tool?.toLowerCase() === 'run_shell_command');
    const ttl = formatApprovalTtl(item.ttlSecs, isNet);
    setText(sessionLabel, `Allow ${ttl}`);
    sessionBtn.setAttribute('aria-label', `Allow session (${ttl})`);
    sessionBtn.title = `Allow for session (${ttl})`;
    const noun = isNet ? 'domain' : 'target';
    amendDetails.hidden = item.choices.length > 0 && !item.choices.includes('amend');
    setText(amendSummary, `Edit ${noun}`);
    amendInput.setAttribute('aria-label', `Amended ${noun}`);
    amendInput.placeholder = isNet ? 'api.example.com' : 'Scoped target';
    onceBtn.disabled = sessionBtn.disabled = denyBtn.disabled = amendInput.disabled = amendBtn.disabled = busy;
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
      if (res.status === 404) {
        endpointMissing = true;
        if (queuedForceProbe) queuedRefresh = true;
      }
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
    if (!queuedRefresh && (
      [...inflightExpectedIds].some((id) => !resolvedGenById.has(id) && !res.items.some((it) => it.id === id)) ||
      (inflightExpectedCount > 0 && filtered.length + resolvedGenById.size < inflightExpectedCount)
    )) queuedRefresh = true;
  }

  function refresh(rOpts?: ApprovalRefreshOptions): Promise<void> {
    if (disposed || !enabled) return Promise.resolve();
    const force = rOpts?.forceProbe === true;
    const expId = asTrimmed(rOpts?.expectedId);
    const rc = rOpts?.expectedCount;
    const expN = typeof rc === 'number' && Number.isSafeInteger(rc) && rc >= 0 ? rc : -1;
    if (!fetchInFlight && !force && ((expId && hasItem(expId)) || (!expId && expN > 0 && baseItems.length >= expN))) {
      return Promise.resolve();
    }
    if (fetchInFlight) {
      if (force && !inflightForceProbe) queuedForceProbe = true;
      if (inflightScope !== scopeGen || inflightStoreId !== getStoreId() || (force && !inflightForceProbe && endpointMissing)) queuedRefresh = true;
      else if (expId) inflightExpectedIds.add(expId);
      else if (expN >= 0) inflightExpectedCount = Math.max(inflightExpectedCount, expN);
      else if (rOpts?.invalidate) queuedRefresh = true;
      return fetchInFlight;
    }
    const job = (async (): Promise<void> => {
      let nextForce = force;
      do {
        queuedRefresh = false;
        queuedForceProbe = false;
        inflightExpectedIds.clear();
        inflightExpectedCount = -1;
        inflightForceProbe = nextForce;
        inflightScope = scopeGen;
        inflightStoreId = getStoreId();
        await runRefresh(nextForce);
        nextForce = queuedForceProbe;
      } while (queuedRefresh && !disposed);
    })().finally(() => {
      inflightExpectedIds.clear();
      inflightExpectedCount = -1;
      if (fetchInFlight === job) {
        fetchInFlight = null;
        inflightStoreId = null;
        inflightForceProbe = false;
      }
    });
    fetchInFlight = job;
    return job;
  }

  async function submitFor(item: ToolAccessApprovalItem, decision: ApprovalDecision, amendedTarget?: string): Promise<void> {
    if (disposed || inFlightIds.has(item.id)) return;
    const isNet = isNetApproval(item);
    const cleanAmended = decision === 'amend' ? (amendedTarget ?? '').trim() : undefined;
    if (decision === 'amend' && !cleanAmended) {
      emitToast({ title: `Enter a ${isNet ? 'domain' : 'target'} to allow.`, tone: 'warn', durationMs: 3500 });
      return;
    }
    if (doc.defaultView?.navigator?.onLine === false) {
      emitToast({ title: 'Unavailable offline', description: 'Reconnect to respond to access requests (E_OFFLINE_ONE_WAY).', tone: 'warn', durationMs: 3000 });
      return;
    }
    const token = ++submitSeq;
    const sc = scopeGen;
    const st = getStoreId();
    const was = renderedId === item.id;
    const saved = was ? [amendDetails.open, amendInput.value, domainExpanded, reasonExpanded] as const : null;
    inFlightIds.set(item.id, token);
    projectQueue();
    const wt = toasts.open(decisionPhrase(decision, cleanAmended ?? approvalSubject(item), formatApprovalTtl(item.ttlSecs, isNet), true));
    const outcome = await opts.respond({
      id: item.id, decision, ...(cleanAmended !== undefined ? { amendedTarget: cleanAmended } : {}), storeId: st, signal: ac.signal,
    }).catch(netErr);
    if (inFlightIds.get(item.id) === token) inFlightIds.delete(item.id);
    if (disposed || ac.signal.aborted || scopeGen !== sc || getStoreId() !== st) { toasts.dismiss(wt); return; }
    if (outcome.ok) {
      resolveLocal(item.id, false, true);
      const ri = outcome.item ?? item;
      const subj = outcome.item ? approvalSubject(outcome.item) : (cleanAmended ?? approvalSubject(item));
      toasts.settle(wt, { ...formatApprovalToast(decision, subj, formatApprovalTtl(ri.ttlSecs ?? item.ttlSecs, isNetApproval(ri))), durationMs: 3000 });
      dispatchSync({ kind: 'resolved', id: item.id });
      return;
    }
    if (outcome.status === 401) { toasts.dismiss(wt); reset(); return; }
    if (outcome.conflict) {
      resolveLocal(item.id, false, true);
      toasts.settle(wt, { title: 'Already resolved', tone: 'neutral', durationMs: 2500 });
      dispatchSync({ kind: 'resolved', id: item.id });
      void refresh({ invalidate: true });
      return;
    }
    if (resolvedGenById.has(item.id)) { toasts.dismiss(wt); projectQueue(); return; }
    projectQueue(was ? item.id : null);
    if (saved && renderedId === item.id) {
      [amendDetails.open, amendInput.value] = saved;
      if (saved[2] || saved[3]) { [, , domainExpanded, reasonExpanded] = saved; render(); }
    }
    toasts.settle(wt, {
      title: outcome.retryable ? 'Could not send approval' : 'Approval rejected',
      description: escapeApprovalText(outcome.error),
      tone: 'danger',
      durationMs: 5000,
      ...(outcome.retryable ? { action: { label: 'Retry', onAction: () => scopeGen === sc ? submitFor(baseItems.find((it) => it.id === item.id) ?? item, decision, cleanAmended) : undefined } } : {}),
    });
  }

  function submit(decision: ApprovalDecision, amendedTarget?: string): Promise<void> {
    const item = currentItem();
    if (!item) return Promise.resolve();
    return submitFor(item, decision, amendedTarget ?? (decision === 'amend' ? amendInput.value : undefined));
  }

  function handleEvent(kind: string, target?: string, payload?: Readonly<Record<string, unknown>>): void {
    if (disposed) return;
    const id = extractApprovalEventId(target, payload);
    if (kind === TOOL_ACCESS_RESOLVED_EVENT) {
      if (id) resolveLocal(id, true);
      else { dispatchSync({ kind: 'changed' }); void refresh({ invalidate: true }); }
    } else if (kind === TOOL_ACCESS_REQUESTED_EVENT) {
      if (id) resolvedGenById.delete(id);
      dispatchSync({ kind: 'requested', ...(id ? { id } : {}) });
      if (enabled && !(id && !endpointMissing && hasItem(id))) {
        void refresh({ forceProbe: true, invalidate: true, ...(id ? { expectedId: id } : {}) });
      }
    }
  }

  function handleNode(node: ApprovalNodeHint): void {
    if (disposed || !node.id) return;
    const tracked = hasItem(node.id);
    const inInbox = node.tags.includes('inbox');
    if (!inInbox) { if (tracked) resolveLocal(node.id, true); return; }
    if (node.deleted) { if (tracked) resolveLocal(node.id, true); return; }
    const bk = readKind(node.body);
    const isK = bk === TOOL_ACCESS_KIND;
    if (bk && !isK && !tracked) return;
    const bs = (node.body ? asTrimmed(node.body['status']) ?? '' : '').toLowerCase();
    if ((bs && bs !== 'pending') || node.tags.some((t) => t.startsWith('status:') && t !== 'status:pending')) {
      resolveLocal(node.id, tracked || isK);
    } else if (isK || tracked) {
      resolvedGenById.delete(node.id);
      void refresh({ invalidate: true, ...(!tracked ? { expectedId: node.id } : {}) });
    }
  }

  function handleNodeDeleted(id: string): void {
    if (!disposed && id && hasItem(id)) resolveLocal(id, true);
  }

  const stopFetch = (): void => { fetchAc?.abort(); fetchAc = null; inFlightIds.clear(); toasts.clear(); };
  function reset(): void {
    if (disposed) return;
    stopFetch(); endpointMissing = false; resolvedGenById.clear();
    scopeGen += 1; mutationGen += 1; applyQueue([]);
  }
  function dispose(): void {
    if (disposed) return;
    disposed = true; setModalWatch(false); stopFetch();
    opts.signal.removeEventListener('abort', onOuterAbort);
    ac.abort(); root.remove();
  }

  prevBtn.addEventListener('click', () => step(-1), sig);
  nextBtn.addEventListener('click', () => step(1), sig);
  subjectBtn.addEventListener('click', () => {
    if (subjectBtn.disabled) return;
    domainExpanded = !domainExpanded;
    render();
  }, sig);
  reasonToggle.addEventListener('click', () => {
    reasonExpanded = !reasonExpanded;
    render();
  }, sig);
  taskBtn.addEventListener('click', () => {
    const item = currentItem();
    if (item?.taskId && opts.onOpenTask) opts.onOpenTask(item.taskId);
  }, sig);
  amendForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    void submit('amend');
  }, sig);

  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener(WORKBENCH_TOOL_ACCESS_EVENT, (ev: Event) => {
      const detail = (ev as CustomEvent<ToolAccessSyncEventDetail | undefined>).detail;
      if (!detail || detail.source === 'workbench') return;
      if (detail.storeId && detail.storeId !== getStoreId()) return;
      if (detail.kind === 'resolved' && detail.id) resolveLocal(detail.id);
      else if (detail.kind === 'requested' && detail.id) {
        resolvedGenById.delete(detail.id);
        void refresh({ invalidate: true, expectedId: detail.id });
      } else void refresh({ invalidate: true });
    }, sig);
    if (enabled) {
      doc.addEventListener('visibilitychange', () => {
        if (doc.visibilityState === 'visible' && (opts.shouldRefreshOnVisible?.() ?? true)) {
          void refresh();
        }
      }, sig);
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
