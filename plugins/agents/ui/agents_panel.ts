// `<imp-agents-view>` — plugin-owned Agent Runtimes, Setup & Write-Only Secret Vault, Unified
// `effective_bucket_key` Quota Pills (with `reset_at_ms` countdown & auto-resume badge), Inline
// Permissions / `AskUserQuestion` / MCP Elicitation action cards, Live Session Tape + Mid-Turn
// Steer, and File-Level Checkpoints & Revert surface (zero `innerHTML`, zero plaintext secret reads).

import type { EventSourceLike } from '@imp/core/host/client';
import { ImpElement, defineComponent } from '@imp/components/element';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { type WorkingToastScope, createWorkingToasts } from '@imp/components/toast';
import {
  AGENTS_OFFLINE_CODE,
  type AgentEventEnvelope,
  type AgentSessionRecord,
  type AgentsTransport,
  type FileCheckpointManifest,
  type FileRevertOutcome,
  type InteractionDecision,
  type PendingInteractionInfo,
  type PluginSetupReport,
  type QuotaAutoResumeRecord,
  type QuotaOverviewResponse,
  type QuotaPillViewModel,
  type RuntimeCatalogItem,
  type SessionCreateRequest,
  type StatusTone,
  buildElicitationDecision,
  buildPermissionDecision,
  buildQuestionDecision,
  buildSecretWriteRequest,
  classifyAgentsError,
  createHttpAgentsTransport,
  extractElicitationFields,
  formatBytes,
  formatCompactTokens,
  formatResetCountdown,
  isPlainRecord,
  mergeQuotaPills,
  mergeTapeEnvelopes,
  sessionStatusMeta,
  setupStateMeta,
  summarizeTape,
} from './agents_model';

export const IMP_AGENTS_VIEW_TAG = 'imp-agents-view' as const;

type NoticeState = { readonly tone: StatusTone; readonly text: string; readonly code?: string } | null;
type Opt = { readonly t: number; g: number; readonly v: unknown };
type PendingPrompt = { readonly b: string; readonly p: string; readonly raw: string };
type Attrs = Readonly<Record<string, string>>;
type Kid = Node | string | null | undefined | false;
type BtnOpts = {
  readonly key?: string;
  readonly sub?: string;
  readonly busy?: string;
  readonly disabled?: boolean;
  readonly attrs?: Attrs;
};
type ActionOpts = {
  readonly sub?: string;
  readonly okTitle?: string;
  readonly ov?: readonly [string, unknown];
  readonly keep404?: boolean;
  readonly drop?: boolean;
  readonly apply?: () => void;
  readonly rollback?: () => void;
  readonly undo?: () => void;
};

const wakeText = (a: number | string, m: number | string, cd: string | null): string =>
  `Auto-resume ${a}/${m}${cd !== null ? ` · ${cd}` : ''}`;
const plural = (n: number, w: string): string => `${n} ${w}${n === 1 ? '' : 's'}`;
const sessTitle = (s: AgentSessionRecord): string => s.title || s.agent_id || s.session_id;
const sessRunning = (s: AgentSessionRecord): boolean => s.status === 'running' || s.status === 'waiting_interaction';
const setAttrs = (el: Element, attrs?: Attrs): void => {
  if (attrs) for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
};
const ensureRec = <V>(m: Map<string, Record<string, V>>, k: string): Record<string, V> => {
  let v = m.get(k);
  if (!v) m.set(k, (v = {}));
  return v;
};
const toOpts = (xs: readonly string[]): SelectOption[] => xs.map((v) => ({ value: v, label: v }));
const MODES = [
  ['open', 'New', 'Start', 'Starting', 'Started'],
  ['resume', 'Resume', 'Resume', 'Resuming', 'Resumed'],
  ['fork', 'Fork', 'Fork', 'Forking', 'Forked'],
] as const;

function mk<K extends keyof HTMLElementTagNameMap>(
  d: Document,
  tag: K,
  cls?: string,
  text?: string,
  attrs?: Attrs,
  ...kids: Kid[]
): HTMLElementTagNameMap[K] {
  const n = d.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  setAttrs(n, attrs);
  for (const k of kids) if (k) n.append(k);
  return n;
}

const div = (d: Document, cls: string, ...kids: Kid[]): HTMLDivElement => mk(d, 'div', cls, undefined, undefined, ...kids);
const pill = (d: Document, label: string, tone: StatusTone, extra = ''): HTMLSpanElement =>
  mk(d, 'span', extra ? `ag-pill ${extra}` : 'ag-pill', label, { 'data-tone': tone });
const extLink = (d: Document, label: string, href?: string): HTMLAnchorElement | null =>
  href?.startsWith('https://') ? mk(d, 'a', 'ag-link', label, { href, target: '_blank', rel: 'noopener noreferrer' }) : null;
const wakeSpan = (d: Document, cls: string, w: QuotaAutoResumeRecord, cd: string | null, tid?: string): HTMLSpanElement =>
  mk(d, 'span', cls, wakeText(w.attempt, w.max_retries, cd), {
    'data-wake-at-ms': String(w.wake_at_ms),
    'data-wake-attempt': String(w.attempt),
    'data-wake-max': String(w.max_retries),
    ...(tid ? { 'data-testid': tid } : {}),
  });
const mkInp = (d: Document, attrs: Attrs, val: string, onInput: (v: string) => void): HTMLInputElement => {
  const i = mk(d, 'input', 'ag-input', undefined, attrs);
  i.value = val;
  i.addEventListener('input', () => onInput(i.value));
  return i;
};
const selField = (
  d: Document,
  id: string,
  label: string,
  opts: readonly SelectOption[],
  val: string,
  tid: string,
  onChange: (v: string) => void,
): HTMLDivElement => {
  defineSelect();
  const s = d.createElement('imp-select') as ImpSelect;
  s.className = 'ag-select-host';
  setAttrs(s, { 'aria-labelledby': id, 'data-testid': tid });
  s.options = opts;
  s.value = val;
  s.addEventListener('change', () => onChange(s.value));
  return div(d, 'ag-field', mk(d, 'span', 'ag-label', label, { id }), s);
};
const txtField = (
  d: Document,
  id: string,
  label: string,
  placeholder: string,
  val: string,
  tid: string,
  onInput: (v: string) => void,
  type = 'text',
): HTMLDivElement =>
  div(d, 'ag-field', mk(d, 'label', 'ag-label', label, { for: id }), mkInp(d, { id, type, placeholder, 'data-testid': tid }, val, onInput));
const setupRow = (d: Document, attrs: Attrs, top: Kid[], rest: Kid[], right?: Kid, cls = 'ag-setup-row'): HTMLDivElement =>
  mk(d, 'div', cls, undefined, attrs, div(d, 'ag-setup-row-main', div(d, 'ag-row-inline', ...top), ...rest), right);
const setupGroup = (d: Document, title: string, kids: Kid[], tid?: string): HTMLDivElement =>
  mk(d, 'div', 'ag-setup-group', undefined, tid ? { 'data-testid': tid } : undefined, mk(d, 'h3', 'ag-group-title', title), ...kids);

export class ImpAgentsView extends ImpElement {
  #transport: AgentsTransport = createHttpAgentsTransport();
  #clock: () => number = () => Date.now();
  #autoLoad = true;
  #offlineFn: (() => boolean) | null = null;
  #onOpenSettings: ((section: string, href: string) => void) | null = null;
  #runtimes: readonly RuntimeCatalogItem[] = [];
  #setupByPlugin = new Map<string, PluginSetupReport>();
  #sessions: readonly AgentSessionRecord[] = [];
  #interactions: readonly PendingInteractionInfo[] = [];
  #fileCheckpoints: readonly FileCheckpointManifest[] = [];
  #sessionWakes: readonly QuotaAutoResumeRecord[] = [];
  #tape: readonly AgentEventEnvelope[] = [];
  #quota: QuotaOverviewResponse | null = null;
  #selectedRuntimeId = '';
  #selectedModel = '';
  #selectedPreset = '';
  #sessionMode: 'open' | 'resume' | 'fork' = 'open';
  #workspaceDraft = '';
  #targetSessionDraft = '';
  #selectedSessionId = '';
  #promptDraft = '';
  #setupExpanded = false;
  #setupTouched = false;
  #confirmRevertId = '';
  #confirmRecipeKey = '';
  #expandedCheckpointId = '';
  #lastRevert: FileRevertOutcome | null = null;
  #notice: NoticeState = null;
  #busy = new Map<string, { readonly t: number; readonly sub: string }>();
  #opt = new Map<string, Opt>();
  #toasts: WorkingToastScope | null = null;
  #seq = 0;
  #mutGen = 0;
  #prunedGen = 0;
  #epoch = 0;
  #refreshSeq = 0;
  #loadCount = 0;
  #sse: EventSourceLike | null = null;
  #sseAbort: AbortController | null = null;
  #sseSessionId = '';
  #tickTimer: ReturnType<typeof setInterval> | null = null;
  #questionSelected = new Map<string, Record<string, string[]>>();
  #questionFree = new Map<string, Record<string, string>>();
  #elicitValues = new Map<string, Record<string, string | boolean>>();
  #denyReasons = new Map<string, string>();
  #uidPrefix = `ag-${Math.random().toString(36).slice(2, 8)}`;

  set transport(next: AgentsTransport) {
    this.#transport = next;
  }
  get transport(): AgentsTransport {
    return this.#transport;
  }
  set clock(fn: () => number) {
    this.#clock = fn;
  }
  set autoLoad(v: boolean) {
    this.#autoLoad = Boolean(v);
  }
  set isOffline(fn: (() => boolean) | null) {
    this.#offlineFn = fn;
  }
  set onOpenSettings(fn: ((section: string, href: string) => void) | null) {
    this.#onOpenSettings = fn;
  }

  resetPending(): void {
    const had = this.#busy.size > 0 || this.#opt.size > 0;
    this.#clearPending();
    if (had && this.isConnected) this.render();
  }

  #restoreDraft(raw: string): void {
    this.#promptDraft = this.#promptDraft ? `${raw}\n${this.#promptDraft}` : raw;
  }

  #prune(gen: number, onlyEnabled = false): void {
    for (const [k, e] of this.#opt) {
      if (e.g > 0 && e.g <= gen && (!onlyEnabled || k.startsWith('e:'))) this.#opt.delete(k);
    }
  }

  #clearPending(): void {
    this.#epoch += 1;
    for (const [k, e] of this.#opt) if (!e.g && k.startsWith('p:')) this.#restoreDraft((e.v as PendingPrompt).raw);
    this.#busy.clear();
    this.#opt.clear();
    this.#toasts?.clear();
  }

  #stop(): void {
    this.#clearPending();
    this.#closeSse();
    if (this.#tickTimer !== null) {
      clearInterval(this.#tickTimer);
      this.#tickTimer = null;
    }
  }

  #rtOn(rt: RuntimeCatalogItem): boolean {
    const o = this.#opt.get(`e:${rt.plugin_id}`);
    return o ? Boolean(o.v) : rt.enabled;
  }

  #rtReady(rt: RuntimeCatalogItem): boolean {
    return this.#rtOn(rt) && (this.#effectiveSetup(rt)?.state ?? 'ready') === 'ready';
  }

  #offline(): boolean {
    return Boolean(this.#offlineFn?.()) || this.ownerDocument?.defaultView?.navigator?.onLine === false;
  }

  #failLocal(err: unknown): void {
    this.#notice = { tone: 'danger', text: classifyAgentsError(err).message };
    this.render();
  }

  #btn(
    doc: Document,
    cls: string,
    label: string,
    onClick: () => void,
    testId?: string,
    opts?: BtnOpts,
  ): HTMLButtonElement {
    const cur = opts?.key ? this.#busy.get(opts.key) : undefined;
    const active = Boolean(cur && (!opts?.sub || cur.sub === opts.sub));
    const b = mk(doc, 'button', cls, active && opts?.busy ? opts.busy : label, {
      type: 'button',
      ...(testId ? { 'data-testid': testId } : {}),
      ...(active ? { 'aria-busy': 'true' } : {}),
      ...opts?.attrs,
    });
    b.disabled = Boolean(cur || opts?.disabled);
    b.addEventListener('click', onClick);
    return b;
  }

  #setupLink(doc: Document, label: string, testId: string, section = 'providers'): HTMLAnchorElement {
    const href = `?view=settings&section=${encodeURIComponent(section)}`;
    const a = mk(doc, 'a', 'ag-btn ag-btn-secondary ag-btn-sm', label, {
      href,
      'data-testid': testId,
    });
    a.addEventListener('click', (ev) => {
      if (!this.#onOpenSettings || ev.button !== 0 || ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
      ev.preventDefault();
      this.#onOpenSettings(section, href);
    });
    return a;
  }

  protected override setup(signal: AbortSignal): void {
    this.#toasts?.clear();
    this.#toasts = createWorkingToasts(this.ownerDocument, signal);
    this.render();
    this.#tickTimer = setInterval(() => this.#updateCountdowns(), 1_000);
    signal.addEventListener('abort', () => this.#stop(), { once: true });
    if (this.#autoLoad) void this.refreshAll();
  }

  protected override teardown(): void {
    this.#stop();
  }

  async refreshAll(): Promise<void> {
    const sig = this.connectSignal ?? undefined;
    const ep = this.#epoch;
    const gen = this.#mutGen;
    const rSeq = ++this.#refreshSeq;
    const stale = (): boolean => Boolean(sig?.aborted) || ep !== this.#epoch || rSeq !== this.#refreshSeq;
    this.#loadCount += 1;
    try {
      const [rtRes, setupRes, sessRes, quotaRes] = await Promise.all([
        this.#transport.fetchRuntimes(sig),
        this.#transport.fetchPluginsSetup(sig).catch(() => ({ ok: true, plugins: [] as readonly PluginSetupReport[] })),
        this.#transport.fetchSessions(sig),
        this.#transport.fetchQuota(undefined, sig),
      ]);
      if (stale()) return;
      this.#setupByPlugin.clear();
      for (const rep of setupRes.plugins ?? []) this.#setupByPlugin.set(rep.plugin, rep);
      this.#runtimes = rtRes.runtimes ?? [];
      this.#sessions = sessRes.sessions ?? [];
      this.#interactions = sessRes.pending_interactions ?? [];
      this.#quota = quotaRes;
      this.#prunedGen = Math.max(this.#prunedGen, gen);
      this.#prune(gen, true);
      this.#syncDefaultRuntime();
      if (!this.#selectedSessionId || !this.#sessions.some((s) => s.session_id === this.#selectedSessionId)) {
        this.#selectedSessionId = this.#sessions[0]?.session_id ?? '';
      }
      if (this.#selectedSessionId) {
        await this.#hydrateSelectedSession(this.#selectedSessionId, sig, ep);
      } else {
        this.#fileCheckpoints = [];
        this.#sessionWakes = [];
        this.#tape = [];
        this.#closeSse();
      }
      if (!stale()) this.#prune(gen);
    } catch (err) {
      if (!stale()) this.#setLoadErr(err);
    } finally {
      this.#loadCount = Math.max(0, this.#loadCount - 1);
      if (!sig?.aborted && (rSeq === this.#refreshSeq || !this.#loadCount)) this.render();
    }
  }

  #setLoadErr(err: unknown): void {
    const i = classifyAgentsError(err);
    if (i.kind === 'auth') this.#clearPending();
    if (i.kind !== 'abort') this.#notice = { tone: 'danger', text: i.message, ...(i.code ? { code: i.code } : {}) };
  }

  async selectSession(sessionId: string): Promise<void> {
    this.#selectedSessionId = sessionId;
    this.#confirmRevertId = '';
    this.#lastRevert = null;
    const sig = this.connectSignal ?? undefined;
    try {
      await this.#hydrateSelectedSession(sessionId, sig, this.#epoch);
    } catch (err) {
      if (!sig?.aborted) this.#setLoadErr(err);
    }
    if (!sig?.aborted) this.render();
  }

  selectRuntime(runtimeId: string): void {
    this.#selectedRuntimeId = runtimeId;
    this.#confirmRecipeKey = '';
    this.#setupTouched = false;
    this.#syncDefaultRuntime();
    this.render();
  }

  #effectiveSetup(rt: RuntimeCatalogItem): PluginSetupReport | undefined {
    return this.#setupByPlugin.get(rt.plugin_id) ?? rt.setup;
  }

  #syncDefaultRuntime(): void {
    if (this.#runtimes.length === 0) {
      this.#selectedRuntimeId = '';
      return;
    }
    let active = this.#runtimes.find((r) => r.runtime_id === this.#selectedRuntimeId);
    if (!active) {
      active = this.#runtimes.find((r) => this.#rtReady(r)) ?? this.#runtimes.find((r) => this.#rtOn(r)) ?? this.#runtimes[0];
      if (active) this.#selectedRuntimeId = active.runtime_id;
    }
    if (!active) return;
    if (!this.#selectedModel || (active.models.length && !active.models.includes(this.#selectedModel))) {
      this.#selectedModel = active.models[0] ?? '';
    }
    this.#selectedPreset = active.presets.length
      ? (active.presets.includes(this.#selectedPreset) ? this.#selectedPreset : (active.presets[0] ?? ''))
      : '';
    if (!this.#setupTouched) {
      const on = this.#rtOn(active);
      this.#setupExpanded = setupStateMeta(this.#effectiveSetup(active)?.state, on).needsAttention || !on;
    }
  }

  async #hydrateSelectedSession(sessionId: string, sig?: AbortSignal, ep = this.#epoch): Promise<void> {
    const [detail, tape] = await Promise.all([
      this.#transport.fetchSession(sessionId, sig),
      this.#transport.fetchTape(sessionId, 0, sig),
    ]);
    if (sig?.aborted || ep !== this.#epoch || this.#selectedSessionId !== sessionId) return;
    this.#sessions = this.#sessions.map((s) => (s.session_id === sessionId ? detail.session : s));
    this.#fileCheckpoints = detail.file_checkpoints ?? [];
    this.#sessionWakes = detail.quota_wakes ?? [];
    const others = this.#interactions.filter((i) => i.session_id !== sessionId);
    this.#interactions = [...others, ...(detail.pending_interactions ?? [])];
    this.#tape = mergeTapeEnvelopes(this.#sseSessionId === sessionId ? this.#tape : [], tape);
    const lastSeq = this.#tape[this.#tape.length - 1]?.seq ?? 0;
    this.#attachSse(sessionId, lastSeq);
  }

  #attachSse(sessionId: string, afterSeq: number): void {
    if (!this.#transport.openEvents || !this.connectSignal) return;
    if (this.#sse && this.#sseSessionId === sessionId) return;
    this.#closeSse();
    const ac = new AbortController();
    this.#sseAbort = ac;
    this.#sseSessionId = sessionId;
    const es = this.#transport.openEvents(sessionId, afterSeq, ac.signal);
    es.addEventListener('agent.event', (ev: MessageEvent) => {
      if (ac.signal.aborted || this.#selectedSessionId !== sessionId) return;
      try {
        const parsed = JSON.parse(String(ev.data)) as unknown;
        if (!isPlainRecord(parsed) || typeof parsed['seq'] !== 'number') return;
        const env = parsed as unknown as AgentEventEnvelope;
        this.#tape = mergeTapeEnvelopes(this.#tape, [env]);
        const evKind = isPlainRecord(env.event) ? String(env.event['kind'] ?? '') : '';
        if (
          evKind === 'interaction_requested' ||
          evKind === 'turn_completed' ||
          evKind === 'diff_updated'
        ) {
          void this.refreshAll();
        } else {
          this.render();
        }
      } catch {
        // Ignore malformed SSE payload frames without breaking the stream.
      }
    });
    this.#sse = es;
  }

  #closeSse(): void {
    this.#sseAbort?.abort();
    this.#sseAbort = null;
    this.#sse?.close();
    this.#sse = null;
    this.#sseSessionId = '';
  }

  #updateCountdowns(): void {
    if (
      this.ownerDocument?.visibilityState === 'hidden'
      || (typeof this.closest === 'function' && this.closest('[hidden],[data-pane-inactive="true"]'))
    ) return;
    const now = this.#clock(), cdOf = (n: Element, a: string) => formatResetCountdown(Number(n.getAttribute(a)), now);
    for (const n of this.querySelectorAll('[data-reset-at-ms]')) {
      const cd = cdOf(n, 'data-reset-at-ms');
      if (cd !== null) n.textContent = `Resets ${cd}`;
    }
    for (const n of this.querySelectorAll('[data-wake-at-ms]')) {
      n.textContent = wakeText(n.getAttribute('data-wake-attempt') ?? '1', n.getAttribute('data-wake-max') ?? '3', cdOf(n, 'data-wake-at-ms'));
    }
  }

  #cancelWake(sid: string, done: string): void {
    void this.#runAction(`wake:${sid}`, 'Cancelling auto-resume…', () => this.#transport.cancelQuotaWake(sid).then(() => done), { ov: [`w:${sid}`, true], keep404: true });
  }

  #toggleRuntime(pid: string, name: string, next: boolean, fromUndo = false): void {
    const stem = next ? 'Enabl' : 'Disabl';
    void this.#runAction(`toggle:${pid}`, `${stem}ing ${name}…`, () => this.#transport.togglePlugin(pid, next).then(() => `${stem}ed ${name}.`), {
      ov: [`e:${pid}`, next],
      ...(!fromUndo ? { undo: () => this.#toggleRuntime(pid, name, !next, true) } : {}),
    });
  }

  async #runAction(
    key: string,
    working: string,
    fn: () => Promise<string | void>,
    o: ActionOpts = {},
  ): Promise<void> {
    const sig = this.connectSignal, ts = this.#toasts;
    if (sig?.aborted || this.#busy.has(key)) return;
    if (this.#offline()) {
      this.#notice = { tone: 'warn', text: 'Unavailable offline', code: AGENTS_OFFLINE_CODE };
      ts?.emit({ title: 'Unavailable offline', description: AGENTS_OFFLINE_CODE, tone: 'warn', durationMs: 3500 });
      this.render();
      return;
    }
    const t = ++this.#seq, ep = this.#epoch, ok = o.ov?.[0], prev = ok ? this.#opt.get(ok) : undefined;
    const dead = (): boolean => Boolean(sig?.aborted) || ep !== this.#epoch;
    const unbusy = (): boolean => (this.#busy.get(key)?.t === t ? this.#busy.delete(key) : false);
    const commit = (): void => { const c = ok ? this.#opt.get(ok) : undefined; if (c?.t === t) c.g = ++this.#mutGen; };
    const revert = (): void => {
      if (ok && this.#opt.get(ok)?.t === t) {
        if (prev && prev.g > this.#prunedGen) this.#opt.set(ok, prev);
        else this.#opt.delete(ok);
      }
      o.rollback?.();
    };
    this.#busy.set(key, { t, sub: o.sub ?? '' });
    if (ok && o.ov) this.#opt.set(ok, { t, g: 0, v: o.ov[1] });
    o.apply?.();
    this.#notice = null;
    const wt = ts?.open(working) ?? null;
    this.render();
    let raw: string | void;
    try {
      raw = await fn();
    } catch (err) {
      if (dead()) { ts?.dismiss(wt); return; }
      unbusy();
      const { kind, code, message } = classifyAgentsError(err);
      if (kind === 'auth') {
        this.#clearPending();
        this.#notice = { tone: 'danger', text: message, code: code || 'auth_required' };
      } else if (kind === 'abort') {
        revert();
        ts?.dismiss(wt);
      } else {
        const k404 = kind === 'not_found' && Boolean(o.keep404);
        if (k404) commit(); else revert();
        const off = kind === 'offline';
        const tone = kind === 'conflict' || off || k404 ? 'warn' : 'danger';
        const desc = off ? AGENTS_OFFLINE_CODE : kind === 'taint' ? 'E_TAINT_BLOCKED' : undefined;
        this.#notice = { tone, text: message, ...(code ? { code } : {}) };
        ts?.settle(wt, { title: message, ...(desc ? { description: desc } : {}), tone, durationMs: off ? 3500 : 5000 });
      }
      this.render();
      if (kind === 'conflict' || kind === 'not_found') await this.refreshAll();
      return;
    }
    if (dead()) { ts?.dismiss(wt); return; }
    if (ok) unbusy();
    commit();
    const msg = typeof raw === 'string' && raw.trim() ? raw : '';
    if (msg) this.#notice = { tone: 'ok', text: msg };
    ts?.settle(wt, { title: msg || o.okTitle || 'Done.', tone: 'ok', durationMs: o.undo ? 5000 : 3000, ...(o.undo ? { undo: o.undo } : {}) });
    if (ok) this.render();
    await this.refreshAll();
    if (dead()) return;
    const dropped = Boolean(o.drop && !this.#loadCount && ok && this.#opt.get(ok)?.t === t && this.#opt.delete(ok));
    if (unbusy() || dropped) this.render();
  }

  render(): void {
    const d = this.ownerDocument;
    if (!d) return;
    const now = this.#clock(), n = this.#notice;
    this.replaceChildren(div(d, 'ag-scroll', div(
      d,
      'ag-wrap',
      this.#renderHeader(d),
      n && mk(
        d,
        'div',
        'ag-notice',
        undefined,
        { 'data-tone': n.tone, 'data-testid': 'agents-notice', role: n.tone === 'danger' ? 'alert' : 'status', ...(n.code ? { 'data-code': n.code } : {}) },
        mk(d, 'span', 'ag-notice-text', n.text),
        this.#btn(d, 'ag-btn ag-btn-ghost ag-btn-xs', 'Dismiss', () => { this.#notice = null; this.render(); }, undefined, { attrs: { 'aria-label': 'Dismiss notice' } }),
      ),
      this.#renderQuotaStrip(d, now),
      this.#renderRuntimePickerAndSetup(d),
      div(d, 'ag-workspace', this.#renderSessionList(d), this.#renderSessionDetail(d, now)),
    )));
  }

  #renderHeader(d: Document): HTMLElement {
    const ready = this.#runtimes.filter((r) => this.#rtReady(r)).length;
    const active = this.#sessions.filter((s) => s.status !== 'closed').length;
    const pend = this.#interactions.length, loading = this.#loadCount > 0;
    const parts = [`${ready}/${this.#runtimes.length} runtimes ready`, `${active} active ${active === 1 ? 'session' : 'sessions'}`];
    if (pend) parts.push(`${pend} awaiting approval`);
    return mk(
      d,
      'header',
      'ag-header',
      undefined,
      undefined,
      div(d, 'ag-header-titles', mk(d, 'h1', 'ag-title', 'Agent Runtimes'), mk(d, 'p', 'ag-subtitle', parts.join(' · '))),
      div(
        d,
        'ag-header-actions',
        pend > 0 && pill(d, `${pend} needs input`, 'warn'),
        this.#btn(d, 'ag-btn ag-btn-ghost', loading ? 'Refreshing…' : 'Refresh', () => {
          void this.refreshAll();
          this.render();
        }, 'agents-refresh', { disabled: loading, ...(loading ? { attrs: { 'aria-busy': 'true' } } : {}) }),
      ),
    );
  }

  #renderQuotaStrip(d: Document, now: number): HTMLElement {
    const quota = this.#quota && this.#opt.size
      ? { ...this.#quota, quota_wakes: (this.#quota.quota_wakes ?? []).filter((w) => !this.#opt.has(`w:${w.session_id}`)) }
      : this.#quota;
    const pills = mergeQuotaPills(quota, now);
    return mk(
      d,
      'section',
      'ag-quota-strip',
      undefined,
      { 'aria-label': 'Unified quota buckets', 'data-testid': 'agents-quota-strip' },
      ...(pills.length
        ? pills.map((it) => this.#renderQuotaPill(d, it))
        : [div(
            d,
            'ag-quota-empty',
            mk(d, 'span', 'ag-quota-label', 'Quota'),
            mk(d, 'span', 'ag-muted', 'No active quota buckets recorded yet — usage and reset windows appear automatically by effective_bucket_key.'),
          )]),
    );
  }

  #renderQuotaPill(d: Document, it: QuotaPillViewModel): HTMLElement {
    const metric = it.remainingPct !== null
      ? (it.exhausted && it.remainingPct === 0 ? 'Exhausted' : `${it.remainingPct}% left`)
      : it.exhausted ? 'Rate limited' : it.totalTokens > 0 ? `${formatCompactTokens(it.totalTokens)} tok` : '';
    const cost = it.isSubscription ? 'Included' : it.billedUsd > 0 ? `$${it.billedUsd.toFixed(2)}` : '';
    const w = it.activeWake;
    return mk(
      d,
      'div',
      'ag-quota-pill',
      undefined,
      { 'data-tone': it.tone, 'data-bucket-key': it.bucketKey, 'data-testid': 'quota-pill' },
      mk(d, 'span', 'ag-dot', '', { 'data-tone': it.tone, 'aria-hidden': 'true' }),
      mk(d, 'code', 'ag-quota-key', it.shortLabel, { title: it.bucketKey }),
      metric && mk(d, 'span', 'ag-quota-metric', metric),
      cost && mk(d, 'span', 'ag-quota-cost', cost),
      // Render reset countdown ONLY when a verified `reset_at_ms` exists (never fabricated).
      it.resetAtMs !== null && it.resetCountdown !== null && mk(d, 'span', 'ag-quota-reset', `Resets ${it.resetCountdown}`, {
        'data-reset-at-ms': String(it.resetAtMs),
        'data-testid': 'quota-reset-countdown',
      }),
      w && wakeSpan(d, 'ag-quota-wake', w, it.wakeCountdown, 'quota-autoresume-badge'),
      w && this.#btn(
        d,
        'ag-btn ag-btn-ghost ag-btn-xs',
        'Cancel',
        () => this.#cancelWake(w.session_id, `Cancelled quota auto-resume for ${w.session_id}.`),
        'quota-autoresume-cancel',
        { key: `wake:${w.session_id}`, busy: 'Cancelling…', attrs: { 'aria-label': `Cancel auto-resume for ${it.bucketKey}` } },
      ),
    );
  }

  #renderRuntimePickerAndSetup(doc: Document): HTMLElement {
    const active = this.#runtimes.find((r) => r.runtime_id === this.#selectedRuntimeId) ?? null;
    const mode = this.#sessionMode, u = this.#uidPrefix;
    const card = mk(
      doc,
      'section',
      'ag-card',
      undefined,
      { 'aria-label': 'Runtime and model launcher', 'data-testid': 'agents-runtime-card' },
      div(
        doc,
        'ag-card-head',
        mk(doc, 'h2', 'ag-card-title', 'Launch Session'),
        mk(doc, 'div', 'ag-segmented', undefined, { role: 'group', 'aria-label': 'Session launch mode' },
          ...MODES.map(([m, lbl]) => this.#btn(doc, 'ag-seg-btn', lbl, () => { this.#sessionMode = m; this.render(); }, undefined, {
            disabled: m !== 'open' && active?.capabilities[m] === false,
            attrs: { 'aria-pressed': String(mode === m), 'data-mode': m },
          }))),
      ),
    );
    if (!this.#runtimes.length) {
      card.append(
        mk(doc, 'p', 'ag-empty-copy', 'No agent runtime plugins enabled yet. Enable a provider and configure keys in Settings \u2192 Providers.'),
        this.#setupLink(doc, 'Set up providers', 'open-provider-setup'),
      );
      return card;
    }
    const setupRep = active ? this.#effectiveSetup(active) : undefined;
    const activeOn = active ? this.#rtOn(active) : false;
    const setupMeta = setupStateMeta(setupRep?.state, activeOn);
    const [, , verb, ing, past] = MODES.find(([m]) => m === mode)!;
    card.append(div(
      doc,
      'ag-picker-grid',
      selField(doc, `${u}-runtime-lbl`, 'Runtime', this.#runtimes.map((rt) => {
        const on = this.#rtOn(rt), m = setupStateMeta(this.#effectiveSetup(rt)?.state, on);
        return { value: rt.runtime_id, label: `${rt.display_name}${!on ? ' (disabled)' : m.needsAttention ? ` (${m.label})` : ''}` };
      }), this.#selectedRuntimeId, 'runtime-select', (v) => this.selectRuntime(v)),
      active && active.presets.length > 0 && selField(doc, `${u}-preset-lbl`, 'Preset', toOpts(active.presets), this.#selectedPreset, 'preset-select', (v) => { this.#selectedPreset = v; }),
      active && active.models.length > 0
        ? selField(doc, `${u}-model`, 'Model', toOpts(active.models), this.#selectedModel, 'model-select', (v) => { this.#selectedModel = v; })
        : txtField(doc, `${u}-model`, 'Model', 'Runtime default model', this.#selectedModel, 'model-input', (v) => { this.#selectedModel = v; }),
      mode === 'open'
        ? txtField(doc, `${u}-workspace`, 'Workspace (optional)', 'Default workspace', this.#workspaceDraft, 'workspace-input', (v) => { this.#workspaceDraft = v; })
        : txtField(doc, `${u}-target-session`, mode === 'resume' ? 'Session to resume' : 'Parent session', this.#selectedSessionId || 'session-id', this.#targetSessionDraft || this.#selectedSessionId, 'target-session-input', (v) => { this.#targetSessionDraft = v; }),
      div(doc, 'ag-field ag-field-cta', this.#btn(doc, 'ag-btn ag-btn-primary', `${verb} session`, () => {
        if (!active) return;
        let req: SessionCreateRequest;
        try { req = this.#buildCreateRequest(active); } catch (err) { this.#failLocal(err); return; }
        void this.#runAction('launch', `${ing} session…`, () => this.#transport.createSession(req).then((c) => {
          this.#selectedSessionId = c.session_id;
          return `${past} session ${c.session_id}.`;
        }));
      }, 'launch-session-btn', { key: 'launch', busy: `${ing}…`, disabled: !(active && activeOn && active.registered && !setupMeta.needsAttention) })),
    ));

    if (active) {
      card.append(this.#renderCapabilityRow(doc, active));
      card.append(this.#renderSetupBannerAndVault(doc, active, setupRep, setupMeta));
    }
    return card;
  }

  #buildCreateRequest(rt: RuntimeCatalogItem): SessionCreateRequest {
    const model = this.#selectedModel.trim();
    const ws = this.#workspaceDraft.trim();
    const target = (this.#targetSessionDraft || this.#selectedSessionId).trim();
    const presetCfg =
      this.#selectedPreset.trim() ? { preset: this.#selectedPreset.trim() } : undefined;
    const mode = this.#sessionMode;
    const extra = {
      ...(ws ? (mode === 'open' ? { cwd: ws } : { cwd_override: ws }) : {}),
      ...(presetCfg ? { runtime_config_override: presetCfg } : {}),
    };
    if (mode === 'resume' || mode === 'fork') {
      if (!target) throw new Error(`Select or enter a ${mode === 'fork' ? 'parent ' : ''}session ID to ${mode}`);
      return mode === 'resume' ? { mode, session_id: target, ...extra } : { mode, parent_session_id: target, ...extra };
    }
    const agentId =
      (typeof rt.default_preset?.agent_id === 'string' && rt.default_preset.agent_id.trim()) ||
      rt.runtime_id;
    return { mode: 'open', agent_id: agentId, ...(model ? { model_override: model } : {}), ...extra };
  }

  #renderCapabilityRow(doc: Document, rt: RuntimeCatalogItem): HTMLElement {
    const c = rt.capabilities;
    const labels: readonly (readonly [string, boolean | undefined])[] = [
      ['Resume', c.resume],
      ['Fork', c.fork],
      ['Steer', c.steer],
      ['Revert', c.revert],
      ['Approvals', c.interactive_permissions],
      ['Questions', c.interactive_questions],
      ['Elicitation', c.interactive_elicitation],
      ['MCP', c.mcp_attach],
      ['Usage', c.live_usage],
      ['Quota', c.live_quota],
    ];
    const tags = labels.filter(([, on]) => on).map(([l]) => mk(doc, 'span', 'ag-cap-tag', l));
    return div(doc, 'ag-caps', ...(tags.length ? tags : [rt.description && mk(doc, 'span', 'ag-muted', rt.description)]));
  }

  #renderSetupBannerAndVault(
    doc: Document,
    rt: RuntimeCatalogItem,
    rep: PluginSetupReport | undefined,
    meta: ReturnType<typeof setupStateMeta>,
  ): HTMLElement {
    const pid = rt.plugin_id, name = rt.display_name, on = this.#rtOn(rt), exp = this.#setupExpanded;
    const box = mk(
      doc,
      'div',
      'ag-setup',
      undefined,
      { 'data-tone': meta.tone, 'data-setup-state': meta.state, 'data-testid': 'runtime-setup-banner' },
      div(
        doc,
        'ag-setup-bar',
        div(
          doc,
          'ag-setup-info',
          pill(doc, meta.label, meta.tone, 'ag-setup-pill'),
          !on && pill(doc, 'Opt-in · Disabled', 'neutral'),
          mk(doc, 'span', 'ag-setup-summary', rep?.summary || `${name} is ${on ? 'ready.' : 'disabled by default until you enable it.'}`),
        ),
        div(
          doc,
          'ag-setup-actions',
          this.#btn(doc, `ag-btn ag-btn-${on ? 'ghost' : 'secondary'} ag-btn-sm`, on ? 'Disable' : 'Enable runtime', () => this.#toggleRuntime(pid, name, !on), 'runtime-enable-toggle', { key: `toggle:${pid}`, busy: on ? 'Enabling…' : 'Disabling…' }),
          Boolean(rep && (rep.binaries?.length || rep.auth || rep.secrets?.length || rep.next_action)) && this.#btn(
            doc,
            'ag-btn ag-btn-ghost ag-btn-sm',
            exp ? 'Hide setup' : 'Setup & Keys',
            () => { this.#setupTouched = true; this.#setupExpanded = !exp; this.render(); },
            'runtime-setup-toggle',
            { attrs: { 'aria-expanded': String(exp) } },
          ),
          this.#setupLink(doc, 'Guided setup', 'runtime-guided-setup', pid),
        ),
      ),
    );
    if (!exp || !rep) return box;
    const armOrRun = (cKey: string, bKey: string, working: string, fn: () => Promise<string>): void => {
      if (this.#confirmRecipeKey !== cKey) { this.#confirmRecipeKey = cKey; this.render(); return; }
      void this.#runAction(bKey, working, fn, { apply: () => { this.#confirmRecipeKey = ''; } });
    };
    const auth = rep.auth;
    box.append(mk(
      doc,
      'div',
      'ag-setup-drawer',
      undefined,
      { 'data-testid': 'runtime-setup-panel' },
      rep.next_action && mk(doc, 'p', 'ag-setup-next', rep.next_action),
      // 1. CLI binaries + 1-click confirmed `DoorClass::OneWay` install/uninstall recipes.
      Boolean(rep.binaries?.length) && setupGroup(
        doc,
        rep.require_any_binary ? 'CLI Binaries (any one satisfies runtime)' : 'CLI Binaries',
        (rep.binaries ?? []).map((bin) => {
          const bm = setupStateMeta(bin.state, true), b = bin.binary, bKey = `bin:${pid}:${b}`;
          const rec = (bin.install_recipes ?? []).find((r) => r.prerequisite_present) ?? bin.install_recipes?.[0];
          const canInst = Boolean(rec && bin.state !== 'ready');
          const rKey = canInst && rec ? `install:${pid}:${b}:${rec.id}` : `uninstall:${pid}:${b}`;
          const armed = this.#confirmRecipeKey === rKey;
          return setupRow(
            doc,
            { 'data-binary': b, 'data-testid': 'setup-binary-row' },
            [
              mk(doc, 'span', 'ag-row-title', bin.name),
              mk(doc, 'code', 'ag-code', b),
              pill(doc, bm.label, bm.tone),
              bin.detected_version ? mk(doc, 'span', 'ag-muted', `v${bin.detected_version}`)
                : bin.min_version && mk(doc, 'span', 'ag-muted', `requires >= ${bin.min_version}`),
            ],
            [
              bin.diagnostic && mk(doc, 'p', 'ag-row-note', bin.diagnostic),
              canInst && rec && mk(doc, 'code', 'ag-cmd-preview', rec.command),
            ],
            div(
              doc,
              'ag-setup-row-actions',
              canInst && rec
                ? this.#btn(
                    doc,
                    `ag-btn ag-btn-${armed ? 'primary' : 'secondary'} ag-btn-sm`,
                    armed ? 'Confirm install' : rec.label || `Install ${b}`,
                    () => armOrRun(rKey, bKey, `Installing ${b}…`, () =>
                      this.#transport.installBinary(pid, { binary: b, recipe_id: rec.id, confirmed: true }).then(() => `Installed ${b} for ${name}.`)),
                    `install-binary-${b}`,
                    { key: bKey, busy: 'Installing…', disabled: !rec.prerequisite_present },
                  )
                : bin.installed_by_imp && Boolean(bin.uninstall_recipes?.length) && this.#btn(
                    doc,
                    'ag-btn ag-btn-ghost ag-btn-sm',
                    armed ? 'Confirm uninstall' : 'Uninstall',
                    () => armOrRun(rKey, bKey, `Uninstalling ${b}…`, () =>
                      this.#transport.uninstallBinary(pid, { binary: b, confirmed: true }).then(() => `Uninstalled ${b}.`)),
                    `uninstall-binary-${b}`,
                    { key: bKey, busy: 'Uninstalling…' },
                  ),
              extLink(doc, 'Docs', bin.docs_url),
            ),
          );
        }),
      ),
      // 2. CLI authentication status (read-only status + login command guidance).
      auth && setupGroup(doc, 'Authentication', [
        setupRow(
          doc,
          { 'data-testid': 'setup-auth-row' },
          [
            mk(doc, 'span', 'ag-row-title', auth.label || `${name} sign-in`),
            pill(
              doc,
              auth.authenticated ? 'Signed in' : auth.satisfied_by_secret ? 'Using API key' : 'Sign-in needed',
              auth.authenticated || auth.satisfied_by_secret ? 'ok' : 'warn',
            ),
          ],
          [
            !(auth.authenticated || auth.satisfied_by_secret) && Boolean(auth.login_cmd?.length)
              && mk(doc, 'code', 'ag-cmd-preview', auth.login_cmd!.join(' ')),
            auth.help && mk(doc, 'p', 'ag-row-note', auth.help),
          ],
        ),
      ]),
      // 3. Write-only Secret Vault (`PUT / DELETE /api/plugins/{name}/secrets` — zero plaintext reads).
      Boolean(rep.secrets?.length) && setupGroup(
        doc,
        'Secret Vault (write-only · keychain / AEAD)',
        (rep.secrets ?? []).map((sec) => {
          const k = sec.key, sKey = `sec:${pid}:${k}`;
          // Strictly empty write-only password field: never hydrated with any stored value.
          const inp = mk(doc, 'input', 'ag-input ag-secret-input', undefined, {
            id: `${this.#uidPrefix}-sec-${pid}-${k}`,
            type: 'password',
            autocomplete: 'off',
            spellcheck: 'false',
            placeholder: sec.present ? 'Rotate key (write-only)' : sec.placeholder || 'Paste key (write-only)',
            'aria-label': `${k} secret value (write-only)`,
            'data-testid': `secret-input-${k}`,
          });
          return setupRow(
            doc,
            { 'data-secret-key': k, 'data-testid': `secret-row-${k}` },
            [
              mk(doc, 'code', 'ag-code', sec.env_var || k),
              pill(doc, sec.present ? 'Configured' : sec.grant_required ? 'Grant required' : sec.optional ? 'Optional' : 'Missing', sec.present ? 'ok' : sec.optional ? 'neutral' : 'warn'),
              sec.present && sec.fingerprint && mk(doc, 'code', 'ag-fp', `fp:${sec.fingerprint}`),
              sec.present && sec.backend && mk(doc, 'span', 'ag-muted', sec.backend),
            ],
            [sec.description && mk(doc, 'p', 'ag-row-note', sec.description)],
            div(
              doc,
              'ag-secret-controls',
              inp,
              this.#btn(doc, 'ag-btn ag-btn-secondary ag-btn-sm', sec.present ? 'Rotate' : 'Save key', () => {
                const raw = inp.value;
                // Scrub DOM input immediately before network call so plaintext never lingers in DOM.
                inp.value = '';
                let payload: ReturnType<typeof buildSecretWriteRequest>;
                try { payload = buildSecretWriteRequest(k, raw); } catch (err) { this.#failLocal(err); return; }
                void this.#runAction(sKey, `Saving ${k}…`, () =>
                  this.#transport.putSecret(pid, payload).then(() => `Saved ${k} in Secret Vault.`), { sub: 'save' });
              }, `secret-save-${k}`, { key: sKey, sub: 'save', busy: 'Saving…' }),
              sec.grant_required && sec.shareable_from && this.#btn(doc, 'ag-btn ag-btn-secondary ag-btn-sm', `Share from ${sec.shareable_from}`, () => {
                void this.#runAction(sKey, `Sharing ${k}…`, () =>
                  this.#transport.putSecret(pid, buildSecretWriteRequest(k, '', { grantExisting: true })).then(() => `Granted shared ${k} to ${name}.`), { sub: 'grant' });
              }, `secret-grant-${k}`, { key: sKey, sub: 'grant', busy: 'Sharing…' }),
              sec.present && this.#btn(doc, 'ag-btn ag-btn-ghost ag-btn-sm', 'Clear', () => {
                void this.#runAction(sKey, `Removing ${k}…`, () =>
                  this.#transport.deleteSecret(pid, k).then(() => `Removed ${k} from Secret Vault.`), { sub: 'del' });
              }, `secret-delete-${k}`, { key: sKey, sub: 'del', busy: 'Clearing…', attrs: { 'aria-label': `Delete ${k} from Secret Vault` } }),
            ),
            'ag-setup-row ag-secret-row',
          );
        }),
        'secret-vault-section',
      ),
    ));
    return box;
  }

  #renderSessionList(doc: Document): HTMLElement {
    const wakes = new Set(
      (this.#quota?.quota_wakes ?? []).filter((w) => w.status === 'active' && !this.#opt.has(`w:${w.session_id}`)).map((w) => w.session_id),
    );
    const counts = new Map<string, number>();
    for (const it of this.#interactions) counts.set(it.session_id, (counts.get(it.session_id) ?? 0) + 1);
    return mk(
      doc,
      'aside',
      'ag-card ag-sessions-rail',
      undefined,
      { 'aria-label': 'Agent sessions', 'data-testid': 'agents-session-list' },
      div(doc, 'ag-card-head', mk(doc, 'h2', 'ag-card-title', 'Sessions'), mk(doc, 'span', 'ag-count', String(this.#sessions.length))),
      !this.#sessions.length
        ? mk(doc, 'p', 'ag-empty-copy', 'No sessions yet. Pick a ready runtime and model above to open a session.')
        : div(doc, 'ag-session-items', ...this.#sessions.map((s) => {
            const sid = s.session_id, sel = String(sid === this.#selectedSessionId), st = sessionStatusMeta(s.status), cnt = counts.get(sid) ?? 0;
            const b = this.#btn(doc, 'ag-session-item', '', () => { void this.selectSession(sid); }, `session-item-${sid}`, {
              attrs: { 'aria-current': sel, 'data-selected': sel, 'data-session-id': sid },
            });
            b.append(
              div(doc, 'ag-session-top', mk(doc, 'span', 'ag-session-title', sessTitle(s)), pill(doc, st.label, st.tone)),
              div(
                doc,
                'ag-session-meta',
                mk(doc, 'span', undefined, s.runtime_id),
                s.model && mk(doc, 'span', undefined, `· ${s.model}`),
                cnt > 0 && pill(doc, plural(cnt, 'action'), 'warn'),
                wakes.has(sid) && pill(doc, 'Auto-resume', 'info'),
              ),
            );
            return b;
          })),
    );
  }

  #renderSessionDetail(doc: Document, now: number): HTMLElement {
    const pane = mk(doc, 'section', 'ag-card ag-detail', undefined, {
      'aria-label': 'Active session detail',
      'data-testid': 'agents-session-detail',
    });
    const sess = this.#sessions.find((s) => s.session_id === this.#selectedSessionId) ?? null;
    if (!sess) {
      pane.append(
        mk(
          doc,
          'p',
          'ag-empty-copy',
          'Select a session to inspect live output, respond to permission prompts, ask-user questions, or MCP elicitations, and revert file checkpoints.',
        ),
      );
      return pane;
    }

    const sid = sess.session_id, st = sessionStatusMeta(sess.status), isRunning = sessRunning(sess), open = sess.status !== 'closed';
    const activeWake = this.#opt.has(`w:${sid}`) ? null : (this.#sessionWakes.find((w) => w.status === 'active') ?? null);
    const err = sess.last_error, errCd = err ? formatResetCountdown(err.reset_at_ms, now) : null;
    const intrs = this.#interactions.filter((i) => i.session_id === sid);
    pane.append(div(
      doc,
      'ag-detail-head',
      div(
        doc,
        'ag-detail-titles',
        div(doc, 'ag-row-inline', mk(doc, 'h2', 'ag-card-title', sessTitle(sess)), pill(doc, st.label, st.tone)),
        mk(doc, 'p', 'ag-detail-meta', [sid, sess.runtime_id, sess.model, sess.cwd].filter(Boolean).join(' · ')),
      ),
      div(
        doc,
        'ag-detail-actions',
        isRunning && this.#btn(doc, 'ag-btn ag-btn-secondary ag-btn-sm', 'Interrupt', () => {
          void this.#runAction(`sess:${sid}`, `Interrupting ${sid}…`, () =>
            this.#transport.cancelTurn(sid).then(() => `Interrupted turn on ${sid}.`), { sub: 'cancel' });
        }, 'session-cancel-btn', { key: `sess:${sid}`, sub: 'cancel', busy: 'Interrupting…' }),
        open && this.#btn(doc, 'ag-btn ag-btn-ghost ag-btn-sm', 'Fork', () => {
          void this.#runAction(`fork:${sid}`, `Forking ${sid}…`, () =>
            this.#transport.createSession({ mode: 'fork', parent_session_id: sid }).then((f) => {
              this.#selectedSessionId = f.session_id;
              return `Forked ${f.session_id} from ${sid}.`;
            }));
        }, 'session-fork-btn', { key: `fork:${sid}`, busy: 'Forking…' }),
        open && this.#btn(doc, 'ag-btn ag-btn-ghost ag-btn-sm', 'Close', () => {
          void this.#runAction(`sess:${sid}`, `Closing ${sid}…`, () =>
            this.#transport.closeSession(sid).then(() => `Closed session ${sid}.`), { sub: 'close' });
        }, 'session-close-btn', { key: `sess:${sid}`, sub: 'close', busy: 'Closing…' }),
      ),
    ));
    if (activeWake) {
      pane.append(mk(
        doc,
        'div',
        'ag-wake-banner',
        undefined,
        { 'data-testid': 'session-wake-banner' },
        wakeSpan(doc, 'ag-wake-title', activeWake, formatResetCountdown(activeWake.wake_at_ms, now)),
        mk(doc, 'code', 'ag-code', activeWake.effective_bucket_key),
        this.#btn(doc, 'ag-btn ag-btn-ghost ag-btn-xs', 'Cancel auto-resume', () => this.#cancelWake(sid, 'Cancelled scheduled quota auto-resume.'), 'session-wake-cancel-btn', { key: `wake:${sid}`, busy: 'Cancelling…' }),
      ));
    } else if (err) {
      pane.append(mk(doc, 'div', 'ag-notice', undefined, { 'data-tone': 'danger' },
        mk(doc, 'span', 'ag-notice-text', `${err.code}: ${err.message}${errCd !== null ? ` (resets ${errCd})` : ''}`)));
    }
    if (intrs.length) {
      pane.append(mk(doc, 'div', 'ag-interactions', undefined, { 'data-testid': 'session-interactions' }, ...intrs.map((i) => this.#renderInteractionCard(doc, i))));
    }
    pane.append(this.#renderTape(doc));
    if (open) pane.append(this.#renderComposer(doc, sess));
    pane.append(this.#renderCheckpoints(doc, sess));
    return pane;
  }

  #renderInteractionCard(doc: Document, intr: PendingInteractionInfo): HTMLElement {
    const iid = intr.interaction_id, iKey = `intr:${iid}`, p = intr.request.payload;
    const card = mk(
      doc,
      'article',
      'ag-interaction-card',
      undefined,
      { 'data-kind': p.kind, 'data-interaction-id': iid, 'data-testid': `interaction-card-${iid}`, ...(this.#busy.has(iKey) ? { 'aria-busy': 'true' } : {}) },
      div(doc, 'ag-row-inline', pill(doc, p.kind === 'permission' ? 'Permission' : p.kind === 'question' ? 'Question' : 'MCP Elicitation', 'warn'), mk(doc, 'h3', 'ag-interaction-title', intr.request.title)),
    );
    const submit = (sub: string, working: string, build: () => InteractionDecision, label: string): void => {
      let dec: InteractionDecision;
      try { dec = build(); } catch (err) { this.#failLocal(err); return; }
      void this.#runAction(iKey, working, () => this.#transport.replyInteraction(iid, dec).then(() => {
        for (const m of [this.#questionSelected, this.#questionFree, this.#elicitValues, this.#denyReasons]) m.delete(iid);
        return label;
      }), { sub });
    };
    if (p.kind === 'permission') {
      const tool = p.tool_name, oneWay = p.door === 'one_way' || p.door === 'one-way';
      card.append(div(doc, 'ag-row-inline', mk(doc, 'code', 'ag-code', tool), p.door && pill(doc, oneWay ? 'One-way door' : p.door, oneWay ? 'danger' : 'info'), p.scope && mk(doc, 'span', 'ag-muted', p.scope)));
      if (p.reason) card.append(mk(doc, 'p', 'ag-row-note', p.reason));
      if (p.input_preview && Object.keys(p.input_preview).length) card.append(mk(doc, 'pre', 'ag-preview', JSON.stringify(p.input_preview, null, 2)));
      card.append(
        mkInp(doc, { type: 'text', placeholder: 'Optional note or denial reason', 'aria-label': 'Permission note or denial reason', 'data-testid': `perm-reason-${iid}` }, this.#denyReasons.get(iid) ?? '', (v) => { this.#denyReasons.set(iid, v); }),
        div(doc, 'ag-action-bar', ...([
          ['allow', 'primary', 'Allow once', 'Allowing', 'allow_once', `Allowed ${tool} once.`],
          ['always', 'secondary', 'Always allow', 'Approving', 'always_allow', `Approved ${tool} for matching scope.`],
          ['deny', 'danger', 'Deny', 'Denying', 'deny', `Denied ${tool}.`],
        ] as const).map(([sub, cls, lbl, ing, verdict, done]) => this.#btn(
          doc, `ag-btn ag-btn-${cls} ag-btn-sm`, lbl,
          () => submit(sub, `${ing} ${tool}…`, () => buildPermissionDecision(iid, verdict, this.#denyReasons.get(iid)), done),
          `perm-${sub}-${iid}`, { key: iKey, sub, busy: `${ing}…` },
        ))),
      );
      return card;
    }

    const payload = p;
    if (payload.kind === 'question') {
      const selMap = ensureRec(this.#questionSelected, iid);
      const freeMap = ensureRec(this.#questionFree, iid);
      for (const q of payload.questions) {
        const cur = selMap[q.id] ?? [];
        card.append(div(
          doc,
          'ag-question',
          mk(doc, 'p', 'ag-question-prompt', q.prompt),
          Boolean(q.options?.length) && div(doc, 'ag-option-chips', ...(q.options ?? []).map((opt) =>
            this.#btn(doc, 'ag-chip', opt.label, () => {
              const prev = selMap[q.id] ?? [];
              selMap[q.id] = q.multi_select ? (prev.includes(opt.id) ? prev.filter((x) => x !== opt.id) : [...prev, opt.id]) : [opt.id];
              this.render();
            }, `question-opt-${iid}-${q.id}-${opt.id}`, {
              attrs: { 'aria-pressed': String(cur.includes(opt.id)), ...(opt.description ? { title: opt.description } : {}) },
            }))),
          (q.allow_free_text || !q.options?.length) && mkInp(doc, {
            type: 'text',
            placeholder: 'Type your answer…',
            'aria-label': q.prompt,
            'data-testid': `question-input-${iid}-${q.id}`,
          }, freeMap[q.id] ?? '', (v) => { freeMap[q.id] = v; }),
        ));
      }

      card.append(div(
        doc,
        'ag-action-bar',
        this.#btn(doc, 'ag-btn ag-btn-primary ag-btn-sm', 'Submit answer', () =>
          submit('submit', 'Submitting answer…', () => buildQuestionDecision(iid, payload.questions, selMap, freeMap), 'Submitted answer.'),
        `question-submit-${iid}`, { key: iKey, sub: 'submit', busy: 'Submitting…' }),
        this.#btn(doc, 'ag-btn ag-btn-ghost ag-btn-sm', 'Cancel', () =>
          submit('cancel', 'Cancelling question…', () => ({ interaction_id: iid, verdict: 'cancel' }), 'Cancelled question.'),
        `question-cancel-${iid}`, { key: iKey, sub: 'cancel', busy: 'Cancelling…' }),
      ));
      return card;
    }

    // MCP Elicitation (`form` or `url`)
    const srv = payload.server_name;
    card.append(
      div(doc, 'ag-row-inline', mk(doc, 'code', 'ag-code', `mcp:${srv}`), payload.mode === 'url' && pill(doc, 'URL flow', 'info')),
      mk(doc, 'p', 'ag-row-note', payload.message),
    );
    const authLink = payload.mode === 'url' ? extLink(doc, 'Open authorization page', payload.url) : null;
    if (authLink) card.append(authLink);

    const fields = extractElicitationFields(payload.requested_schema);
    const valMap = ensureRec(this.#elicitValues, iid);
    if (fields.length) {
      card.append(div(doc, 'ag-elicit-grid', ...fields.map((f) => {
        const fId = `${this.#uidPrefix}-el-${iid}-${f.key}`, tid = `elicit-field-${iid}-${f.key}`;
        const lbl = f.required ? `${f.label} *` : f.label, raw = valMap[f.key];
        if (f.kind === 'boolean') {
          const chk = mk(doc, 'input', undefined, undefined, { id: fId, type: 'checkbox', 'data-testid': tid });
          chk.checked = Boolean(raw);
          chk.addEventListener('change', () => { valMap[f.key] = chk.checked; });
          return div(doc, 'ag-field', mk(doc, 'label', 'ag-check-row', undefined, { for: fId }, chk, mk(doc, 'span', undefined, f.label)));
        }
        if (f.kind === 'enum') {
          const cur = typeof raw === 'string' ? raw : f.enumValues[0] ?? '';
          if (f.required && raw === undefined && cur) valMap[f.key] = cur;
          return selField(doc, fId, lbl, [...(!f.required ? [{ value: '', label: '—' }] : []), ...toOpts(f.enumValues)], cur, tid, (v) => { valMap[f.key] = v; });
        }
        return txtField(doc, fId, lbl, f.description || f.label, typeof raw === 'string' ? raw : '', tid, (v) => { valMap[f.key] = v; }, f.kind === 'number' || f.kind === 'integer' ? 'number' : 'text');
      })));
    }

    card.append(div(doc, 'ag-action-bar', ...([
      ['accept', 'primary', 'Accept', 'Accepting', `Accepted elicitation from ${srv}.`],
      ['decline', 'secondary', 'Decline', 'Declining', `Declined elicitation from ${srv}.`],
      ['cancel', 'ghost', 'Cancel', 'Cancelling', 'Cancelled elicitation.'],
    ] as const).map(([sub, cls, lbl, ing, done]) => this.#btn(
      doc, `ag-btn ag-btn-${cls} ag-btn-sm`, lbl,
      () => submit(sub, `${ing} elicitation…`, () => buildElicitationDecision(iid, sub, fields, valMap), done),
      `elicit-${sub}-${iid}`, { key: iKey, sub, busy: `${ing}…` },
    ))));
    return card;
  }

  #renderTape(doc: Document): HTMLElement {
    const items = summarizeTape(this.#tape);
    const pend = this.#opt.get(`p:${this.#selectedSessionId}`);
    const pv = pend?.v as PendingPrompt | undefined;
    const row = (kind: string, badge: string, tone: StatusTone, body: string, isPend = false): HTMLDivElement =>
      mk(doc, 'div', 'ag-tape-item', undefined, {
        'data-kind': kind,
        ...(isPend ? { 'data-pending': 'true', 'data-testid': 'session-tape-pending' } : {}),
      }, pill(doc, badge, tone), mk(doc, 'p', 'ag-tape-body', body));
    return mk(
      doc,
      'div',
      'ag-tape',
      undefined,
      { 'aria-label': 'Session transcript', 'data-testid': 'session-tape' },
      ...(!items.length && !pv
        ? [mk(doc, 'p', 'ag-muted', 'No events on this session tape yet.')]
        : [
            ...items.map((it) => row(it.kind, it.badge, it.tone, it.body)),
            pv && row('pending_prompt', pend?.g ? pv.b : `${pv.b} · sending`, 'info', pv.p, true),
          ]),
    );
  }

  #renderComposer(doc: Document, sess: AgentSessionRecord): HTMLElement {
    const run = sessRunning(sess), sid = sess.session_id, pKey = `p:${sid}`;
    const ta = mk(doc, 'textarea', 'ag-textarea', undefined, {
      id: `${this.#uidPrefix}-prompt`,
      rows: '2',
      placeholder: run ? 'Steer the active turn with a follow-up instruction…' : 'Send a prompt to this agent session…',
      'aria-label': run ? 'Steer active turn' : 'Prompt input',
      'data-testid': 'session-prompt-input',
    });
    ta.value = this.#promptDraft;
    ta.addEventListener('input', () => { this.#promptDraft = ta.value; });
    return div(doc, 'ag-composer', ta, this.#btn(doc, 'ag-btn ag-btn-primary', run ? 'Steer' : 'Send', () => {
      const raw = this.#promptDraft, prompt = raw.trim();
      if (!prompt) return;
      void this.#runAction(pKey, run ? 'Sending steer…' : 'Sending prompt…', () =>
        run
          ? this.#transport.steerTurn(sid, prompt, sess.active_turn_id).then(() => 'Sent mid-turn steer.')
          : this.#transport.startTurn(sid, prompt).then(() => undefined), {
        okTitle: 'Prompt sent.',
        ov: [pKey, { b: run ? 'Steer' : 'User', p: prompt, raw }],
        drop: true,
        apply: () => { this.#promptDraft = ''; },
        rollback: () => this.#restoreDraft(raw),
      });
    }, 'session-prompt-submit', { key: pKey, busy: run ? 'Steering…' : 'Sending…' }));
  }

  #renderCheckpoints(doc: Document, sess: AgentSessionRecord): HTMLElement {
    const sid = sess.session_id, revKey = `revert:${sid}`;
    const byId = new Map(this.#fileCheckpoints.map((f) => [f.checkpoint_id, f]));
    const sCps = new Map((sess.checkpoints ?? []).map((c) => [c.checkpoint_id, c]));
    const ids = [...new Set([...byId.keys(), ...sCps.keys()])];
    const rv = this.#lastRevert?.session_id === sid ? this.#lastRevert : null;
    const canSess = sess.status === 'ready' || sess.status === 'interrupted' || sess.status === 'failed';
    return mk(
      doc,
      'div',
      'ag-checkpoints',
      undefined,
      { 'aria-label': 'File checkpoints', 'data-testid': 'session-checkpoints' },
      div(doc, 'ag-row-inline ag-checkpoints-head', mk(doc, 'h3', 'ag-group-title', 'File Checkpoints'), mk(doc, 'span', 'ag-count', String(ids.length))),
      rv && mk(doc, 'p', 'ag-revert-receipt', `Reverted to ${rv.checkpoint_id}: ${rv.restored_files.length} restored, ${rv.deleted_files.length} removed, ${rv.unchanged_files.length} unchanged.`, { 'data-testid': 'checkpoint-revert-receipt' }),
      !ids.length
        ? mk(doc, 'p', 'ag-muted', 'File checkpoints are captured automatically per turn so you can revert workspace changes cleanly.')
        : div(doc, 'ag-checkpoint-list', ...ids.map((id) => {
            const fc = byId.get(id), lbl = fc?.label ?? sCps.get(id)?.label, sup = fc?.superseded_by;
            const can = canSess && !sup, exp = this.#expandedCheckpointId === id, armed = this.#confirmRevertId === id;
            const hasFiles = Boolean(fc?.files.length);
            return mk(
              doc,
              'div',
              'ag-checkpoint-row',
              undefined,
              { 'data-checkpoint-id': id, 'data-testid': `checkpoint-row-${id}` },
              div(
                doc,
                'ag-checkpoint-main',
                div(
                  doc,
                  'ag-row-inline',
                  mk(doc, 'code', 'ag-code', id),
                  lbl && mk(doc, 'span', 'ag-row-title', lbl),
                  fc && mk(doc, 'span', 'ag-muted', `turn #${fc.turn_seq} · ${plural(fc.files.length, 'file')}`),
                  sess.reverted_to_checkpoint === id && pill(doc, 'Reverted here', 'info'),
                  Boolean(sup) && pill(doc, 'Superseded', 'neutral'),
                ),
                hasFiles && exp && mk(doc, 'ul', 'ag-checkpoint-files', undefined, { 'data-testid': `checkpoint-files-${id}` },
                  ...fc!.files.map((f) => mk(doc, 'li', 'ag-checkpoint-file', undefined, undefined,
                    mk(doc, 'code', 'ag-code', f.path),
                    mk(doc, 'span', 'ag-muted', f.existed ? `snapshot · ${formatBytes(f.size_bytes)}` : 'created in turn (will delete)'),
                  ))),
              ),
              div(
                doc,
                'ag-setup-row-actions',
                hasFiles && this.#btn(doc, 'ag-btn ag-btn-ghost ag-btn-xs', exp ? 'Hide files' : 'Files', () => {
                  this.#expandedCheckpointId = exp ? '' : id;
                  this.render();
                }, `checkpoint-expand-${id}`, { attrs: { 'aria-expanded': String(exp) } }),
                armed
                  ? this.#btn(doc, 'ag-btn ag-btn-danger ag-btn-xs', 'Confirm revert', () => {
                      void this.#runAction(revKey, `Reverting to ${id}…`, async () => {
                        this.#lastRevert = (await this.#transport.revertSession(sid, id)).file_revert ?? null;
                        return `Reverted session to ${id}.`;
                      }, { sub: id, apply: () => { this.#confirmRevertId = ''; } });
                    }, `checkpoint-confirm-${id}`, { key: revKey, sub: id, busy: 'Reverting…', disabled: !can })
                  : this.#btn(doc, 'ag-btn ag-btn-secondary ag-btn-xs', 'Revert', () => {
                      this.#confirmRevertId = id;
                      this.render();
                    }, `checkpoint-revert-${id}`, { key: revKey, sub: id, busy: 'Reverting…', disabled: !can, ...(sup ? { attrs: { title: `Superseded by ${sup}` } } : {}) }),
                armed && this.#btn(doc, 'ag-btn ag-btn-ghost ag-btn-xs', 'Keep', () => { this.#confirmRevertId = ''; this.render(); }),
              ),
            );
          })),
    );
  }
}

export function defineAgentsView(): typeof ImpAgentsView {
  return defineComponent(IMP_AGENTS_VIEW_TAG, ImpAgentsView);
}
