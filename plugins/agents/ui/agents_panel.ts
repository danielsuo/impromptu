// `<imp-agents-view>` — plugin-owned Agent Runtimes, dual-track CLI-login + API-key Setup &
// Write-Only Secret Vault, Unified `effective_bucket_key` Quota Pills (with `reset_at_ms`
// countdown & auto-resume badge), Inline Permissions / `AskUserQuestion` / MCP Elicitation
// cards, Live Session Tape + Mid-Turn Steer, and File-Level Checkpoints & Revert surface
// (zero `innerHTML`, zero plaintext secret reads).

import { copyText } from '@imp/core/format';
import type { EventSourceLike, ImpClient } from '@imp/core/host/client';
import { effect, untrack } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { confirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import { ImpElement, defineComponent } from '@imp/components/element';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { type WorkingToastScope, createWorkingToasts } from '@imp/components/toast';
import {
  AGENTS_OFFLINE_CODE,
  type AgentEventEnvelope,
  type AgentSessionRecord,
  type AgentsTransport,
  type CredentialMode,
  type DualTrackView,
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
  type SetupAuthSession,
  type SetupVerifyResponse,
  type SetupVerifyTarget,
  type StatusTone,
  buildElicitationDecision,
  buildPermissionDecision,
  buildQuestionDecision,
  buildSecretWriteRequest,
  classifyAgentsError,
  createHttpAgentsTransport,
  dualTrackBadgeMeta,
  extractElicitationFields,
  formatBytes,
  formatCompactTokens,
  formatResetCountdown,
  isAgentsSyncAuthRequired,
  isAgentsSyncOffline,
  isPlainRecord,
  mergeQuotaPills,
  mergeTapeEnvelopes,
  resolveDualTrack,
  safeHttpsUrl,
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
type OpenSettingsFn = (section: string, href: string) => void;

const DRAFT_ATTR = 'data-secret-draft-key';
const DRAFT_SEL = `[${DRAFT_ATTR}]`;
const CLI_LOGIN = 'cli_login';
const API_KEY = 'api_key';
const DEV_LOGIN = 'device_login';
const MODES = [
  ['open', 'New', 'Start', 'Starting', 'Started'],
  ['resume', 'Resume', 'Resume', 'Resuming', 'Resumed'],
  ['fork', 'Fork', 'Fork', 'Forking', 'Forked'],
] as const;
const CRED_MODES: ReadonlyArray<readonly [CredentialMode, string]> = [
  ['auto', 'Auto'],
  [CLI_LOGIN, 'CLI login'],
  [API_KEY, 'API key'],
];

const wakeText = (a: number | string, m: number | string, cd: string | null): string =>
  `Auto-resume ${a}/${m}${cd !== null ? ` · ${cd}` : ''}`;
const plural = (n: number, w: string): string => `${n} ${w}${n === 1 ? '' : 's'}`;
const sessTitle = (s: AgentSessionRecord): string => s.title || s.agent_id || s.session_id;
const sessRunning = (s: AgentSessionRecord): boolean => s.status === 'running' || s.status === 'waiting_interaction';
const isLive = (s?: SetupAuthSession): s is SetupAuthSession & { readonly state: 'running' | 'awaiting_user' } =>
  s?.state === 'running' || s?.state === 'awaiting_user';
const sessSig = (s: SetupAuthSession): string =>
  JSON.stringify([s.state, s.effective_action, s.challenge, s.message, s.guidance]);
const setAttrs = (el: Element, attrs?: Attrs): void => {
  if (attrs) for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
};
const ensureRec = <V>(m: Map<string, Record<string, V>>, k: string): Record<string, V> => {
  let v = m.get(k);
  if (!v) m.set(k, (v = {}));
  return v;
};
const toOpts = (xs: readonly string[]): SelectOption[] => xs.map((v) => ({ value: v, label: v }));

function createAgentsCtrl(host: HTMLElement, getSig: () => AbortSignal | null | undefined) {
  let transport: AgentsTransport = createHttpAgentsTransport();
  let clock: () => number = () => Date.now();
  let autoLoad = true;
  let offlineFn: (() => boolean) | null = null;
  let onOpenSettings: OpenSettingsFn | null = null;
  let runtimes: readonly RuntimeCatalogItem[] = [];
  let sessions: readonly AgentSessionRecord[] = [];
  let interactions: readonly PendingInteractionInfo[] = [];
  let fileCheckpoints: readonly FileCheckpointManifest[] = [];
  let sessionWakes: readonly QuotaAutoResumeRecord[] = [];
  let tape: readonly AgentEventEnvelope[] = [];
  let quota: QuotaOverviewResponse | null = null;
  let selRtId = '', selModel = '', selPreset = '', wsDraft = '', targetDraft = '', selSessId = '', promptDraft = '';
  let sessMode: 'open' | 'resume' | 'fork' = 'open';
  let setupExp = false, setupTouched = false;
  let confirmRevId = '', confirmRecKey = '', expCpId = '', sseSessId = '';
  let lastRevert: FileRevertOutcome | null = null, notice: NoticeState = null;
  let toasts: WorkingToastScope | null = null;
  let seq = 0, mutGen = 0, prunedGen = 0, epoch = 0, refreshSeq = 0, loadCount = 0;
  let sse: EventSourceLike | null = null, sseAbort: AbortController | null = null;
  let tickTimer: ReturnType<typeof setInterval> | null = null;
  const setupByPlugin = new Map<string, PluginSetupReport>();
  const busy = new Map<string, { readonly t: number; readonly sub: string }>();
  const opt = new Map<string, Opt>();
  const qSel = new Map<string, Record<string, string[]>>();
  const qFree = new Map<string, Record<string, string>>();
  const elicitVals = new Map<string, Record<string, string | boolean>>();
  const denyReasons = new Map<string, string>();
  const authSess = new Map<string, SetupAuthSession>();
  const authPolls = new Map<string, ReturnType<typeof setTimeout>>();
  const verifyRecs = new Map<string, SetupVerifyResponse>();
  const secretDrafts = new Map<string, string>();
  const uid = `ag-${Math.random().toString(36).slice(2, 8)}`;

  const doc = (): Document => host.ownerDocument;
  const sig = (): AbortSignal | undefined => getSig() ?? undefined;
  const aborted = (): boolean => !!getSig()?.aborted;
  const offline = (): boolean => !!offlineFn?.() || doc()?.defaultView?.navigator?.onLine === false;
  const activeRt = (): RuntimeCatalogItem | undefined => runtimes.find((r) => r.runtime_id === selRtId);
  const restoreDraft = (raw: string): void => { promptDraft = promptDraft ? `${raw}\n${promptDraft}` : raw; };
  const prune = (gen: number, onlyEn = false): void => {
    for (const [k, e] of opt) if (e.g > 0 && e.g <= gen && (!onlyEn || k.startsWith('e:'))) opt.delete(k);
  };
  const stopPoll = (pid?: string): void => {
    if (pid) { const t = authPolls.get(pid); if (t !== undefined) { clearTimeout(t); authPolls.delete(pid); } return; }
    for (const t of authPolls.values()) clearTimeout(t);
    authPolls.clear();
  };
  const cancelRemote = (pid: string, sid?: string): void => {
    if (!offline() && transport.cancelAuth) void transport.cancelAuth(pid, sid).catch(() => {});
  };
  const wipeAuth = (pid: string, remote = false): void => {
    const cur = authSess.get(pid);
    stopPoll(pid); authSess.delete(pid);
    if (remote && isLive(cur)) cancelRemote(pid, cur.session_id);
  };
  const wipeDrafts = (pid?: string): void => {
    const pfx = pid ? `${pid}\0` : '';
    if (!pid) secretDrafts.clear();
    else for (const k of [...secretDrafts.keys()]) if (k.startsWith(pfx)) secretDrafts.delete(k);
    for (const n of host.querySelectorAll(DRAFT_SEL)) {
      if (!pid || (n.getAttribute(DRAFT_ATTR) ?? '').startsWith(pfx)) (n as HTMLInputElement).value = '';
    }
  };
  const clearPending = (): void => {
    epoch++;
    for (const [k, e] of opt) if (!e.g && k.startsWith('p:')) restoreDraft((e.v as PendingPrompt).raw);
    for (const m of [busy, opt, authSess, verifyRecs]) m.clear();
    stopPoll(); wipeDrafts(); toasts?.clear();
  };
  const closeSse = (): void => { sseAbort?.abort(); sseAbort = null; sse?.close(); sse = null; sseSessId = ''; };
  const stop = (): void => {
    clearPending(); closeSse();
    if (tickTimer !== null) { clearInterval(tickTimer); tickTimer = null; }
  };
  const rtOn = (rt: RuntimeCatalogItem): boolean => {
    const o = opt.get(`e:${rt.plugin_id}`);
    return o ? !!o.v : rt.enabled;
  };
  const effSetup = (rt: RuntimeCatalogItem): PluginSetupReport | undefined => {
    const rep = setupByPlugin.get(rt.plugin_id) ?? rt.setup;
    const mOv = opt.get(`m:${rt.plugin_id}`)?.v as CredentialMode | undefined;
    if (!rep || !mOv || mOv === rep.credential_mode) return rep;
    const { effective_access: _e, precedence_note: _n, ...rest } = rep;
    const next: PluginSetupReport = { ...rest, credential_mode: mOv };
    return { ...next, effective_access: resolveDualTrack(next).effective_access };
  };
  const rtReady = (rt: RuntimeCatalogItem): boolean => rtOn(rt) && (effSetup(rt)?.state ?? 'ready') === 'ready';
  const notify = (tone: 'ok' | 'warn' | 'danger' | 'info', title: string, desc?: string, show = !!desc): void => {
    if (show) notice = { tone, text: title, ...(desc ? { code: desc } : {}) };
    toasts?.emit({ title, ...(desc ? { description: desc } : {}), tone, durationMs: 3500 });
    if (show) render();
  };
  const failLocal = (err: unknown): void => { notice = { tone: 'danger', text: classifyAgentsError(err).message }; render(); };
  const setLoadErr = (err: unknown): void => {
    const i = classifyAgentsError(err);
    if (i.kind === 'auth') clearPending();
    if (i.kind !== 'abort') notice = { tone: 'danger', text: i.message, ...(i.code ? { code: i.code } : {}) };
  };

  const el = <K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string, attrs?: Attrs, ...kids: Kid[]): HTMLElementTagNameMap[K] => {
    const n = doc().createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined) n.textContent = text;
    setAttrs(n, attrs);
    for (const k of kids) if (k) n.append(k);
    return n;
  };
  const box = <K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, attrs: Attrs | undefined, ...kids: Kid[]): HTMLElementTagNameMap[K] =>
    el(tag, cls, undefined, attrs, ...kids);
  const div = (cls: string, ...kids: Kid[]): HTMLDivElement => box('div', cls, undefined, ...kids);
  const inline = (...kids: Kid[]): HTMLDivElement => div('ag-row-inline', ...kids);
  const acts = (...kids: Kid[]): HTMLDivElement => div('ag-setup-row-actions', ...kids);
  const code = (t: string, cls = 'ag-code', a?: Attrs): HTMLElement => el('code', cls, t, a);
  const muted = (t: string, tag: 'span' | 'p' = 'span'): HTMLElement => el(tag, 'ag-muted', t);
  const noteP = (t: string, a?: Attrs): HTMLParagraphElement => el('p', 'ag-row-note', t, a);
  const pill = (lbl: string, tone: StatusTone, extra = ''): HTMLSpanElement =>
    el('span', extra ? `ag-pill ${extra}` : 'ag-pill', lbl, { 'data-tone': tone });
  const extLink = (lbl: string, href?: string, tid?: string): HTMLAnchorElement | null => {
    const safe = safeHttpsUrl(href);
    return safe ? el('a', 'ag-link', lbl, { href: safe, target: '_blank', rel: 'noopener noreferrer', ...(tid ? { 'data-testid': tid } : {}) }) : null;
  };
  const wakeSpan = (cls: string, w: QuotaAutoResumeRecord, cd: string | null, tid?: string): HTMLSpanElement =>
    el('span', cls, wakeText(w.attempt, w.max_retries, cd), {
      'data-wake-at-ms': String(w.wake_at_ms),
      'data-wake-attempt': String(w.attempt),
      'data-wake-max': String(w.max_retries),
      ...(tid ? { 'data-testid': tid } : {}),
    });
  const mkInp = (attrs: Attrs, val: string, onInput: (v: string) => void, cls = 'ag-input'): HTMLInputElement => {
    const i = el('input', cls, undefined, attrs);
    i.value = val;
    i.addEventListener('input', () => onInput(i.value));
    return i;
  };
  const selField = (id: string, lbl: string, opts: readonly SelectOption[], val: string, tid: string, onChange: (v: string) => void): HTMLDivElement => {
    defineSelect();
    const s = doc().createElement('imp-select') as ImpSelect;
    s.className = 'ag-select-host';
    setAttrs(s, { 'aria-labelledby': id, 'data-testid': tid });
    s.options = opts; s.value = val;
    s.addEventListener('change', () => onChange(s.value));
    return div('ag-field', el('span', 'ag-label', lbl, { id }), s);
  };
  const txtField = (id: string, lbl: string, placeholder: string, val: string, tid: string, onInput: (v: string) => void, type = 'text'): HTMLDivElement =>
    div('ag-field', el('label', 'ag-label', lbl, { for: id }), mkInp({ id, type, placeholder, 'data-testid': tid }, val, onInput));
  const btn = (cls: string, lbl: string, onClick: () => void, tid?: string, o?: BtnOpts): HTMLButtonElement => {
    const cur = o?.key ? busy.get(o.key) : undefined;
    const act = !!(cur && (!o?.sub || cur.sub === o.sub));
    const b = el('button', cls, act && o?.busy ? o.busy : lbl, {
      type: 'button',
      ...(tid ? { 'data-testid': tid } : {}),
      ...(act ? { 'aria-busy': 'true' } : {}),
      ...o?.attrs,
    });
    b.disabled = !!(cur || o?.disabled);
    b.addEventListener('click', onClick);
    return b;
  };
  const ab = (v: string, lbl: string, fn: () => void, tid?: string, o?: BtnOpts, sz = 'sm'): HTMLButtonElement =>
    btn(`ag-btn ag-btn-${v}${sz ? ` ag-btn-${sz}` : ''}`, lbl, fn, tid, o);
  const setupLink = (lbl: string, tid: string, section = 'providers'): HTMLAnchorElement => {
    const href = `?view=settings&section=${encodeURIComponent(section)}`;
    const a = el('a', 'ag-btn ag-btn-secondary ag-btn-sm', lbl, { href, 'data-testid': tid });
    a.addEventListener('click', (ev) => {
      if (!onOpenSettings || ev.button !== 0 || ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
      ev.preventDefault(); onOpenSettings(section, href);
    });
    return a;
  };
  const sRow = (a: Attrs, top: Kid[], rest: Kid[], right?: Kid, cls = 'ag-setup-row'): HTMLDivElement =>
    box('div', cls, a, div('ag-setup-row-main', inline(...top), ...rest), right);
  const sGrp = (title: string, k: Kid[], tid?: string): HTMLDivElement =>
    box('div', 'ag-setup-group', tid ? { 'data-testid': tid } : undefined, el('h3', 'ag-group-title', title), ...k);
  const cpBtn = (val: string, lbl: string, txt: string, v: string, tid?: string): HTMLButtonElement =>
    ab(v, txt, () => { void copyText(val).then((ok) => { if (ok) notify('info', `Copied ${lbl}`); }); }, tid, undefined, 'xs');
  const cmdCopy = (cmd: string, lbl: string): HTMLDivElement =>
    div('ag-cmd-row', code(cmd, 'ag-cmd-preview'), cpBtn(cmd, lbl, 'Copy', 'ghost'));
  const ask = (title: string, description: string, confirmLabel: string, tone: 'warn' | 'danger'): Promise<boolean> => {
    if (offline()) { notify('warn', 'Unavailable offline', AGENTS_OFFLINE_CODE); return Promise.resolve(false); }
    defineConfirmGate();
    const s = sig();
    return confirmGate({ title, description, confirmLabel, cancelLabel: 'Cancel', tone, reversibility: 'one-way', requireTrusted: true, ...(s ? { signal: s } : {}), host: doc().body ?? host });
  };

  const schedulePoll = (pid: string, sid: string): void => {
    stopPoll(pid);
    if (!aborted() && transport.getAuthStatus) authPolls.set(pid, setTimeout(() => { authPolls.delete(pid); void pollAuth(pid, sid); }, 1200));
  };
  const pollAuth = async (pid: string, sid: string): Promise<void> => {
    const cur = authSess.get(pid);
    if (aborted() || !transport.getAuthStatus || cur?.session_id !== sid || !isLive(cur)) return;
    if (offline()) { schedulePoll(pid, sid); return; }
    try {
      const res = await transport.getAuthStatus(pid), s = res.session;
      if (aborted() || authSess.get(pid)?.session_id !== sid) return;
      if (isLive(s)) {
        const ch = sessSig(cur) !== sessSig(s);
        authSess.set(pid, s);
        if (ch) render();
        schedulePoll(pid, sid);
        return;
      }
      wipeAuth(pid);
      if (res.setup) setupByPlugin.set(pid, res.setup);
      const st = s?.state, ok = st === 'completed' || (!s && res.ok && !!(res.setup && resolveDualTrack(res.setup).cli_access.authenticated));
      notify(ok ? 'ok' : st === 'cancelled' ? 'info' : 'danger', s?.message || res.message || (ok ? `Signed in to ${pid} CLI.` : 'CLI sign-in ended.'), undefined, true);
      await refreshAll();
    } catch (err) {
      if (aborted()) return;
      if (classifyAgentsError(err).kind === 'auth') { clearPending(); render(); return; }
      if (authSess.get(pid)?.session_id === sid) schedulePoll(pid, sid);
    }
  };
  const cancelAuth = (pid: string, name: string): void => {
    const cur = authSess.get(pid);
    if (!cur) return;
    wipeAuth(pid);
    if (!transport.cancelAuth || offline()) { render(); return; }
    void runAction(`auth:${pid}`, `Cancelling ${name} sign-in…`, () =>
      transport.cancelAuth!(pid, cur.session_id).then((r) => {
        if (r.setup) setupByPlugin.set(pid, r.setup);
        return `Cancelled ${name} CLI sign-in.`;
      }), { sub: 'cancel' });
  };

  const syncDefaultRt = (): void => {
    if (!runtimes.length) { selRtId = ''; return; }
    const act = activeRt() ?? runtimes.find(rtReady) ?? runtimes.find(rtOn) ?? runtimes[0];
    if (!act) return;
    selRtId = act.runtime_id;
    if (!selModel || (act.models.length && !act.models.includes(selModel))) selModel = act.models[0] ?? '';
    selPreset = act.presets.length ? (act.presets.includes(selPreset) ? selPreset : act.presets[0] ?? '') : '';
    if (!setupTouched) {
      const on = rtOn(act);
      setupExp = setupStateMeta(effSetup(act)?.state, on).needsAttention || !on;
    }
  };
  const attachSse = (sid: string, afterSeq: number): void => {
    if (!transport.openEvents || !getSig() || (sse && sseSessId === sid)) return;
    closeSse();
    const ac = (sseAbort = new AbortController());
    sseSessId = sid;
    const es = (sse = transport.openEvents(sid, afterSeq, ac.signal));
    es.addEventListener('agent.event', (ev: MessageEvent) => {
      if (ac.signal.aborted || selSessId !== sid) return;
      try {
        const parsed = JSON.parse(String(ev.data)) as unknown;
        if (!isPlainRecord(parsed) || typeof parsed['seq'] !== 'number') return;
        const env = parsed as unknown as AgentEventEnvelope;
        tape = mergeTapeEnvelopes(tape, [env]);
        const k = isPlainRecord(env.event) ? String(env.event['kind'] ?? '') : '';
        if (k === 'interaction_requested' || k === 'turn_completed' || k === 'diff_updated') void refreshAll();
        else render();
      } catch { /* ignore malformed SSE frame */ }
    });
  };
  const hydrateSess = async (sid: string, s?: AbortSignal, ep = epoch): Promise<void> => {
    const [det, tp] = await Promise.all([transport.fetchSession(sid, s), transport.fetchTape(sid, 0, s)]);
    if (s?.aborted || ep !== epoch || selSessId !== sid) return;
    sessions = sessions.map((x) => (x.session_id === sid ? det.session : x));
    fileCheckpoints = det.file_checkpoints ?? [];
    sessionWakes = det.quota_wakes ?? [];
    interactions = [...interactions.filter((i) => i.session_id !== sid), ...(det.pending_interactions ?? [])];
    tape = mergeTapeEnvelopes(sseSessId === sid ? tape : [], tp);
    attachSse(sid, tape[tape.length - 1]?.seq ?? 0);
  };
  const refreshAll = async (): Promise<void> => {
    const s = sig(), ep = epoch, gen = mutGen, rSeq = ++refreshSeq;
    const stale = (): boolean => !!s?.aborted || ep !== epoch || rSeq !== refreshSeq;
    loadCount++;
    try {
      const [rtR, suR, seR, qR] = await Promise.all([
        transport.fetchRuntimes(s),
        transport.fetchPluginsSetup(s).catch(() => ({ ok: true, plugins: [] as readonly PluginSetupReport[] })),
        transport.fetchSessions(s),
        transport.fetchQuota(undefined, s),
      ]);
      if (stale()) return;
      setupByPlugin.clear();
      for (const r of suR.plugins ?? []) setupByPlugin.set(r.plugin, r);
      runtimes = rtR.runtimes ?? [];
      sessions = seR.sessions ?? [];
      interactions = seR.pending_interactions ?? [];
      quota = qR;
      prunedGen = Math.max(prunedGen, gen);
      prune(gen, true);
      syncDefaultRt();
      if (!selSessId || !sessions.some((x) => x.session_id === selSessId)) selSessId = sessions[0]?.session_id ?? '';
      if (selSessId) await hydrateSess(selSessId, s, ep);
      else { fileCheckpoints = []; sessionWakes = []; tape = []; closeSse(); }
      if (!stale()) prune(gen);
    } catch (err) {
      if (!stale()) setLoadErr(err);
    } finally {
      loadCount = Math.max(0, loadCount - 1);
      if (!s?.aborted && (rSeq === refreshSeq || !loadCount)) render();
    }
  };
  const selectSession = async (sid: string): Promise<void> => {
    selSessId = sid; confirmRevId = ''; lastRevert = null;
    const s = sig();
    try { await hydrateSess(sid, s, epoch); } catch (err) { if (!s?.aborted) setLoadErr(err); }
    if (!s?.aborted) render();
  };
  const selectRuntime = (rid: string): void => {
    const prev = activeRt()?.plugin_id;
    if (prev && selRtId !== rid) { wipeAuth(prev, true); wipeDrafts(prev); }
    selRtId = rid; confirmRecKey = ''; setupTouched = false;
    syncDefaultRt(); render();
  };
  const updateCountdowns = (): void => {
    if (doc()?.visibilityState === 'hidden' || (typeof host.closest === 'function' && host.closest('[hidden],[data-pane-inactive="true"]'))) return;
    const now = clock(), cdOf = (n: Element, a: string) => formatResetCountdown(Number(n.getAttribute(a)), now);
    for (const n of host.querySelectorAll('[data-reset-at-ms]')) {
      const cd = cdOf(n, 'data-reset-at-ms');
      if (cd !== null) n.textContent = `Resets ${cd}`;
    }
    for (const n of host.querySelectorAll('[data-wake-at-ms]')) {
      n.textContent = wakeText(n.getAttribute('data-wake-attempt') ?? '1', n.getAttribute('data-wake-max') ?? '3', cdOf(n, 'data-wake-at-ms'));
    }
  };
  const cancelWake = (sid: string, done: string): void => {
    void runAction(`wake:${sid}`, 'Cancelling auto-resume…', () => transport.cancelQuotaWake(sid).then(() => done), { ov: [`w:${sid}`, true], keep404: true });
  };
  const toggleRt = (pid: string, name: string, next: boolean, fromUndo = false): void => {
    const stem = next ? 'Enabl' : 'Disabl';
    void runAction(`toggle:${pid}`, `${stem}ing ${name}…`, () => transport.togglePlugin(pid, next).then(() => `${stem}ed ${name}.`), {
      ov: [`e:${pid}`, next],
      ...(!fromUndo ? { undo: () => toggleRt(pid, name, !next, true) } : {}),
    });
  };
  const runAction = async (key: string, working: string, fn: () => Promise<string | void>, o: ActionOpts = {}): Promise<void> => {
    const s = getSig(), ts = toasts;
    if (s?.aborted || busy.has(key)) return;
    if (offline()) { notify('warn', 'Unavailable offline', AGENTS_OFFLINE_CODE); return; }
    const t = ++seq, ep = epoch, ok = o.ov?.[0], prev = ok ? opt.get(ok) : undefined;
    const dead = (): boolean => !!s?.aborted || ep !== epoch;
    const unbusy = (): boolean => (busy.get(key)?.t === t ? busy.delete(key) : false);
    const commit = (): void => { const c = ok ? opt.get(ok) : undefined; if (c?.t === t) c.g = ++mutGen; };
    const revert = (): void => {
      if (ok && opt.get(ok)?.t === t) {
        if (prev && prev.g > prunedGen) opt.set(ok, prev); else opt.delete(ok);
      }
      o.rollback?.();
    };
    busy.set(key, { t, sub: o.sub ?? '' });
    if (ok && o.ov) opt.set(ok, { t, g: 0, v: o.ov[1] });
    o.apply?.(); notice = null;
    const wt = ts?.open(working) ?? null;
    render();
    let raw: string | void;
    try { raw = await fn(); } catch (err) {
      if (dead()) { ts?.dismiss(wt); return; }
      unbusy();
      const { kind, code: cd, message } = classifyAgentsError(err);
      if (kind === 'auth') { clearPending(); notice = { tone: 'danger', text: message, code: cd || 'auth_required' }; }
      else if (kind === 'abort') { revert(); ts?.dismiss(wt); }
      else {
        const k404 = kind === 'not_found' && !!o.keep404, off = kind === 'offline';
        if (k404) commit(); else revert();
        const tone = kind === 'conflict' || off || k404 ? 'warn' : 'danger';
        const desc = off ? AGENTS_OFFLINE_CODE : kind === 'taint' ? 'E_TAINT_BLOCKED' : undefined;
        notice = { tone, text: message, ...(cd ? { code: cd } : {}) };
        ts?.settle(wt, { title: message, ...(desc ? { description: desc } : {}), tone, durationMs: off ? 3500 : 5000 });
      }
      render();
      if (kind === 'conflict' || kind === 'not_found') await refreshAll();
      return;
    }
    if (dead()) { ts?.dismiss(wt); return; }
    if (ok) unbusy();
    commit();
    const msg = typeof raw === 'string' && raw.trim() ? raw : '';
    if (msg) notice = { tone: 'ok', text: msg };
    ts?.settle(wt, { title: msg || o.okTitle || 'Done.', tone: 'ok', durationMs: o.undo ? 5000 : 3000, ...(o.undo ? { undo: o.undo } : {}) });
    if (ok) render();
    await refreshAll();
    if (dead()) return;
    const dropped = !!(o.drop && !loadCount && ok && opt.get(ok)?.t === t && opt.delete(ok));
    if (unbusy() || dropped) render();
  };

  const renderQuotaPill = (it: QuotaPillViewModel): HTMLElement => {
    const metric = it.remainingPct !== null
      ? (it.exhausted && !it.remainingPct ? 'Exhausted' : `${it.remainingPct}% left`)
      : it.exhausted ? 'Rate limited' : it.totalTokens > 0 ? `${formatCompactTokens(it.totalTokens)} tok` : '';
    const cost = it.isSubscription ? 'Included' : it.billedUsd > 0 ? `$${it.billedUsd.toFixed(2)}` : '';
    const w = it.activeWake;
    return box(
      'div', 'ag-quota-pill', { 'data-tone': it.tone, 'data-bucket-key': it.bucketKey, 'data-testid': 'quota-pill' },
      el('span', 'ag-dot', '', { 'data-tone': it.tone, 'aria-hidden': 'true' }),
      code(it.shortLabel, 'ag-quota-key', { title: it.bucketKey }),
      metric && el('span', 'ag-quota-metric', metric),
      cost && el('span', 'ag-quota-cost', cost),
      it.resetAtMs !== null && it.resetCountdown !== null && el('span', 'ag-quota-reset', `Resets ${it.resetCountdown}`, { 'data-reset-at-ms': String(it.resetAtMs), 'data-testid': 'quota-reset-countdown' }),
      w && wakeSpan('ag-quota-wake', w, it.wakeCountdown, 'quota-autoresume-badge'),
      w && ab('ghost', 'Cancel', () => cancelWake(w.session_id, `Cancelled quota auto-resume for ${w.session_id}.`), 'quota-autoresume-cancel', { key: `wake:${w.session_id}`, busy: 'Cancelling…', attrs: { 'aria-label': `Cancel auto-resume for ${it.bucketKey}` } }, 'xs'),
    );
  };

  const renderSetupDrawer = (rt: RuntimeCatalogItem, rep: PluginSetupReport, dual: DualTrackView, off: boolean, close: () => void): HTMLElement => {
    const pid = rt.plugin_id, name = rt.display_name, { cli_access: cli, api_access: api, effective_access: eff } = dual;
    const hasBoth = cli.declared && api.declared, rawS = authSess.get(pid), live = isLive(rawS) ? rawS : null;
    const vRec = verifyRecs.get(pid), curMode: CredentialMode = dual.credential_mode === 'subscription' ? CLI_LOGIN : dual.credential_mode;
    const bins = rep.binaries ?? [], secs = rep.secrets ?? [], canAuth = !!transport.startAuth, canVer = !!transport.verifySetup, ak = `auth:${pid}`;
    const arm = (ck: string, bk: string, w: string, fn: () => Promise<string>): void => {
      if (confirmRecKey !== ck) { confirmRecKey = ck; render(); return; }
      void runAction(bk, w, fn, { apply: () => { confirmRecKey = ''; } });
    };
    const runAuth = async (action: 'login' | 'device_login' | 'logout'): Promise<void> => {
      const isDev = action === DEV_LOGIN, isOut = action === 'logout', ep = epoch;
      const lbl = isDev ? 'Start device code' : isOut ? 'Sign out' : 'Sign in';
      const desc = isOut
        ? `Runs declared CLI sign-out for ${name}. Stored API keys stay intact.`
        : `Runs declared CLI ${isDev ? 'device-code ' : ''}sign-in for ${name} with API keys scrubbed.`;
      if (!(await ask(`${lbl} for ${name}?`, desc, lbl, isOut ? 'danger' : 'warn')) || aborted() || ep !== epoch) return;
      if (isOut) wipeAuth(pid);
      await runAction(ak, `${lbl} (${name})…`, async () => {
        const res = await transport.startAuth!(pid, { action, confirmed: true }), s = res.session;
        if (aborted() || ep !== epoch) return;
        if (isLive(s)) {
          if (!setupExp || activeRt()?.plugin_id !== pid) { cancelRemote(pid, s.session_id); return; }
          authSess.set(pid, s); schedulePoll(pid, s.session_id);
          return isDev ? 'Device code ready.' : 'CLI sign-in started.';
        }
        wipeAuth(pid);
        if (res.setup) setupByPlugin.set(pid, res.setup);
        verifyRecs.delete(pid);
        if (!res.ok || (s && s.state !== 'completed')) throw new Error(s?.message || res.message || `CLI ${action} failed.`);
        return s?.message || res.message || `Signed ${isOut ? 'out of' : 'in to'} ${name} CLI.`;
      }, { sub: action });
    };
    const vBtn = (t: SetupVerifyTarget, lbl: string, tid: string, v = 'ghost') => ab(v, lbl, () => {
      const w = t === 'auth' ? 'CLI sign-in' : t === 'secret' ? 'API key' : 'CLI & API key';
      void runAction(`ver:${pid}`, `Verifying ${name} ${w}…`, async () => {
        const res = await transport.verifySetup!(pid, { target: t });
        verifyRecs.set(pid, { ...res, target: res.target ?? t });
        if (res.setup) setupByPlugin.set(pid, res.setup);
        if (!res.ok) throw new Error(res.message || `${name} ${w} verification failed.`);
        return res.message || `Verified ${name} ${w}.`;
      }, { sub: t });
    }, tid, { key: `ver:${pid}`, sub: t, busy: 'Verifying…', disabled: off });

    const presets = bins.length >= 2 && !cli.has_login && !cli.has_device_login ? (() => {
      const cmds = new Map<string, string>();
      for (const m of `${cli.help ?? ''} ${rep.auth?.help ?? ''}`.matchAll(/`([^`]+)`/g)) {
        const raw = m[1]?.trim() ?? '', prog = raw.split(/\s+/)[0] ?? '';
        if (prog && !cmds.has(prog) && !raw.includes('=')) cmds.set(prog, raw);
      }
      return bins.map((b) => sRow(
        { 'data-testid': 'setup-preset-row', 'data-preset-binary': b.binary },
        [el('span', 'ag-row-title', b.name), code(b.binary), pill(b.state === 'ready' ? 'CLI installed' : 'Not installed', b.state === 'ready' ? 'ok' : 'neutral')],
        [cmds.get(b.binary) && cmdCopy(cmds.get(b.binary)!, `${b.name} login command`)],
      ));
    })() : [];

    const recDev = !!(cli.device_auth_recommended && cli.has_device_login);
    const devB = canAuth && cli.has_device_login && ab(recDev && !cli.authenticated ? 'primary' : 'secondary', 'Device code', () => { void runAuth(DEV_LOGIN); }, 'cli-device-login', { key: ak, sub: DEV_LOGIN, busy: 'Starting…', disabled: off });
    const pTgt: SetupVerifyTarget = hasBoth ? 'both' : cli.declared ? 'auth' : 'secret';

    const drawer = box(
      'div', 'ag-setup-drawer', { 'data-testid': 'runtime-setup-panel' },
      off && noteP(`Offline — actions disabled (${AGENTS_OFFLINE_CODE}).`, { 'data-testid': 'setup-offline-note', 'data-code': AGENTS_OFFLINE_CODE }),
      rep.next_action && el('p', 'ag-setup-next', rep.next_action),
      bins.length > 0 && sGrp(
        rep.require_any_binary ? 'CLI Binaries (any one satisfies runtime)' : 'CLI Binaries',
        bins.map((bin) => {
          const bm = setupStateMeta(bin.state, true), b = bin.binary, bk = `bin:${pid}:${b}`;
          const rec = bin.install_recipes?.find((r) => r.prerequisite_present) ?? bin.install_recipes?.[0];
          const inst = !!(rec && bin.state !== 'ready'), rk = inst ? `install:${pid}:${b}:${rec!.id}` : `uninstall:${pid}:${b}`, armed = confirmRecKey === rk;
          return sRow(
            { 'data-binary': b, 'data-testid': 'setup-binary-row' },
            [el('span', 'ag-row-title', bin.name), code(b), pill(bm.label, bm.tone), bin.detected_version ? muted(`v${bin.detected_version}`) : bin.min_version && muted(`requires >= ${bin.min_version}`)],
            [bin.diagnostic && noteP(bin.diagnostic), inst && code(rec!.command, 'ag-cmd-preview')],
            acts(
              inst
                ? ab(armed ? 'primary' : 'secondary', armed ? 'Confirm install' : rec!.label || `Install ${b}`, () => arm(rk, bk, `Installing ${b}…`, () => transport.installBinary(pid, { binary: b, recipe_id: rec!.id, confirmed: true }).then(() => `Installed ${b} for ${name}.`)), `install-binary-${b}`, { key: bk, busy: 'Installing…', disabled: !rec!.prerequisite_present })
                : bin.installed_by_imp && !!bin.uninstall_recipes?.length && ab('ghost', armed ? 'Confirm uninstall' : 'Uninstall', () => arm(rk, bk, `Uninstalling ${b}…`, () => transport.uninstallBinary(pid, { binary: b, confirmed: true }).then(() => `Uninstalled ${b}.`)), `uninstall-binary-${b}`, { key: bk, busy: 'Uninstalling…' }),
              extLink('Docs', bin.docs_url),
            ),
          );
        }),
      ),
      hasBoth && sGrp('Active Access', [sRow(
        { 'data-testid': 'setup-mode-row' },
        [el('span', 'ag-row-title', 'Credential mode'), pill(`Active: ${eff === CLI_LOGIN ? 'CLI login' : eff === API_KEY ? 'API key' : 'None'}`, eff === 'unconfigured' ? 'warn' : 'ok')],
        [noteP(dual.precedence_note || (curMode === CLI_LOGIN ? 'CLI login scrubs API keys and bills your subscription.' : curMode === API_KEY ? 'API key uses metered billing only.' : 'Auto prefers stored API key, then active CLI login, then ambient env.'))],
        box('div', 'ag-segmented', { role: 'group', 'aria-label': `${name} credential mode` }, ...CRED_MODES.map(([m, lbl]) =>
          btn('ag-seg-btn', lbl, () => {
            if (transport.setCredentialMode && curMode !== m) void runAction(`mode:${pid}`, `Switching ${name} to ${lbl}…`, () => transport.setCredentialMode!(pid, m).then(() => `${name} mode set to ${lbl}.`), { ov: [`m:${pid}`, m] });
          }, `credential-mode-${m}`, { key: `mode:${pid}`, disabled: off || !transport.setCredentialMode, attrs: { 'aria-pressed': String(curMode === m) } }))),
      )]),
      cli.declared && sGrp('CLI Sign-In (Subscription)', [
        sRow(
          { 'data-testid': 'setup-auth-row' },
          [el('span', 'ag-row-title', cli.label || `${name} CLI sign-in`), pill(live ? 'Awaiting sign-in' : cli.authenticated ? 'CLI signed in' : 'Not signed in', live ? 'info' : cli.authenticated ? 'ok' : 'warn'), eff === CLI_LOGIN && pill('Active', 'ok')],
          [
            live && box(
              'div', 'ag-auth-challenge', { 'data-testid': 'setup-auth-challenge', role: 'status' },
              el('span', 'ag-row-title', `Complete ${live.effective_action === DEV_LOGIN ? 'device-code' : 'CLI'} sign-in`),
              live.message && noteP(live.message),
              acts(
                extLink('Open sign-in page', live.challenge?.verification_url, 'auth-challenge-link'),
                live.challenge?.user_code && code(live.challenge.user_code, 'ag-code ag-auth-code', { 'data-testid': 'auth-user-code' }),
                live.challenge?.user_code && cpBtn(live.challenge.user_code, 'device code', 'Copy code', 'secondary', 'auth-copy-code'),
                ab('ghost', 'Cancel', () => cancelAuth(pid, name), 'auth-cancel-btn', { key: ak, sub: 'cancel', busy: 'Cancelling…' }, 'xs'),
              ),
            ),
            recDev && !live && noteP('Remote/headless host — Device code recommended.'),
            !!cli.login_cmd?.length && cmdCopy(cli.login_cmd.join(' '), 'CLI sign-in command'),
            !!cli.device_login_cmd?.length && cmdCopy(cli.device_login_cmd.join(' '), 'device-code command'),
            cli.help && noteP(cli.help),
            extLink('CLI sign-in docs', cli.docs_url),
          ],
          !live && acts(
            recDev && devB,
            canAuth && cli.has_login && ab(!cli.authenticated && !recDev ? 'primary' : 'secondary', cli.authenticated ? 'Re-authenticate' : 'Sign in', () => { void runAuth('login'); }, 'cli-sign-in', { key: ak, sub: 'login', busy: 'Signing in…', disabled: off }),
            !recDev && devB,
            canAuth && cli.authenticated && cli.has_logout && ab('ghost', 'Sign out', () => { void runAuth('logout'); }, 'cli-sign-out', { key: ak, sub: 'logout', busy: 'Signing out…', disabled: off }),
            canVer && vBtn('auth', 'Verify CLI', 'verify-cli-btn'),
          ),
        ),
        ...presets,
      ], 'cli-auth-section'),
      secs.length > 0 && sGrp('API Key (Metered · write-only keychain / AEAD)', [
        api.has_env_key && !api.has_stored_key && noteP(eff === CLI_LOGIN ? 'Ambient env API key detected (overridden by active CLI login).' : 'Using ambient env API key.'),
        ...secs.map((sec) => {
          const k = sec.key, sk = `sec:${pid}:${k}`, dk = `${pid}\0${k}`, isEnv = sec.backend === 'environment', from = sec.shareable_from ? ` from ${sec.shareable_from}` : '';
          const inp = mkInp({
            id: `${uid}-sec-${pid}-${k}`, type: 'password', autocomplete: 'off', spellcheck: 'false',
            placeholder: sec.present ? 'Rotate key (write-only)' : sec.placeholder || 'Paste API key (write-only)',
            'aria-label': `${k} secret value (write-only)`, [DRAFT_ATTR]: dk, 'data-testid': `secret-input-${k}`,
          }, secretDrafts.get(dk) ?? '', (v) => { if (v) secretDrafts.set(dk, v); else secretDrafts.delete(dk); }, 'ag-input ag-secret-input');
          return sRow(
            { 'data-secret-key': k, 'data-testid': `secret-row-${k}` },
            [
              code(sec.env_var || k),
              pill(sec.present ? (isEnv ? 'Env key' : 'API key saved') : sec.grant_required ? 'Shareable' : sec.optional ? 'Optional' : 'Missing', sec.present ? 'ok' : sec.optional ? 'neutral' : 'warn'),
              eff === API_KEY && sec.present && pill('Active', 'ok'),
              sec.present && sec.fingerprint && code(`fp:${sec.fingerprint}`, 'ag-fp'),
              sec.present && sec.backend && muted(sec.backend),
            ],
            [sec.description && noteP(sec.description)],
            div(
              'ag-secret-controls', inp,
              ab('secondary', sec.present ? 'Rotate' : 'Save key', () => {
                const raw = inp.value; inp.value = ''; secretDrafts.delete(dk);
                let p: ReturnType<typeof buildSecretWriteRequest>;
                try { p = buildSecretWriteRequest(k, raw); } catch (e) { failLocal(e); return; }
                void runAction(sk, `Saving ${k}…`, () => transport.putSecret(pid, p).then(() => `Saved ${k} in Secret Vault.`), { sub: 'save' });
              }, `secret-save-${k}`, { key: sk, sub: 'save', busy: 'Saving…', disabled: off }),
              sec.grant_required && !sec.present && ab('secondary', `Share${from}`, () => {
                void ask(`Share ${k}${from}?`, `Grant ${name} access to global ${k}${from}.`, 'Share key', 'warn').then((ok) => {
                  if (ok && !aborted()) void runAction(sk, `Sharing ${k}…`, () => transport.putSecret(pid, buildSecretWriteRequest(k, '', { grantExisting: true })).then(() => `Granted shared ${k} to ${name}.`), { sub: 'grant' });
                });
              }, `secret-grant-${k}`, { key: sk, sub: 'grant', busy: 'Sharing…', disabled: off }),
              sec.present && !isEnv && ab('ghost', 'Clear', () => {
                void ask(`Delete ${k} for ${name}?`, `Removes ${k} from Secret Vault. Active CLI sign-in stays intact.`, 'Delete key', 'danger').then((ok) => {
                  if (!ok || aborted()) return;
                  inp.value = ''; secretDrafts.delete(dk);
                  void runAction(sk, `Removing ${k}…`, () => transport.deleteSecret(pid, k).then(() => `Removed ${k} from Secret Vault.`), { sub: 'del' });
                });
              }, `secret-delete-${k}`, { key: sk, sub: 'del', busy: 'Clearing…', disabled: off, attrs: { 'aria-label': `Delete ${k} from Secret Vault` } }),
            ),
            'ag-setup-row ag-secret-row',
          );
        }),
        canVer && hasBoth && acts(vBtn('secret', 'Verify API key', 'verify-api-btn')),
      ], 'secret-vault-section'),
      canVer && sGrp('Verify Access', [
        acts(vBtn(pTgt, hasBoth ? 'Verify both' : cli.declared ? 'Verify CLI' : 'Verify API key', 'verify-both-btn', 'secondary')),
        vRec && box(
          'div', 'ag-notice', { 'data-tone': vRec.ok ? 'ok' : 'warn', 'data-testid': 'setup-verify-receipt', role: 'status' },
          el('span', 'ag-notice-text', vRec.message),
          !!vRec.checks?.length && inline(...vRec.checks.map((ck) => pill(`${ck.track === 'cli' ? 'CLI' : ck.secret_key || 'API'}: ${ck.ok ? 'OK' : 'Failed'}`, ck.ok ? 'ok' : 'danger'))),
        ),
      ]),
    );
    drawer.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape' && !ev.isComposing) { ev.preventDefault(); ev.stopPropagation(); if (live) cancelAuth(pid, name); else close(); }
    });
    return drawer;
  };

  const renderPicker = (): HTMLElement => {
    const act = activeRt() ?? null;
    const card = box(
      'section', 'ag-card', { 'aria-label': 'Runtime and model launcher', 'data-testid': 'agents-runtime-card' },
      div(
        'ag-card-head', el('h2', 'ag-card-title', 'Launch Session'),
        box('div', 'ag-segmented', { role: 'group', 'aria-label': 'Session launch mode' },
          ...MODES.map(([m, lbl]) => btn('ag-seg-btn', lbl, () => { sessMode = m; render(); }, undefined, {
            disabled: m !== 'open' && act?.capabilities[m] === false,
            attrs: { 'aria-pressed': String(sessMode === m), 'data-mode': m },
          }))),
      ),
    );
    if (!runtimes.length) {
      card.append(el('p', 'ag-empty-copy', 'No agent runtime plugins enabled yet. Configure providers in Settings \u2192 Providers.'), setupLink('Set up providers', 'open-provider-setup'));
      return card;
    }
    const rep = act ? effSetup(act) : undefined, on = act ? rtOn(act) : false;
    const dual = rep ? resolveDualTrack(rep) : null;
    const meta = rep && dual ? dualTrackBadgeMeta(dual, rep.state, on) : setupStateMeta(undefined, on);
    const [, , verb, ing, past] = MODES.find(([m]) => m === sessMode)!;
    card.append(div(
      'ag-picker-grid',
      selField(`${uid}-runtime-lbl`, 'Runtime', runtimes.map((rt) => {
        const ro = rtOn(rt), m = setupStateMeta(effSetup(rt)?.state, ro);
        return { value: rt.runtime_id, label: `${rt.display_name}${!ro ? ' (disabled)' : m.needsAttention ? ` (${m.label})` : ''}` };
      }), selRtId, 'runtime-select', selectRuntime),
      act && act.presets.length > 0 && selField(`${uid}-preset-lbl`, 'Preset', toOpts(act.presets), selPreset, 'preset-select', (v) => { selPreset = v; }),
      act && act.models.length > 0
        ? selField(`${uid}-model`, 'Model', toOpts(act.models), selModel, 'model-select', (v) => { selModel = v; })
        : txtField(`${uid}-model`, 'Model', 'Runtime default model', selModel, 'model-input', (v) => { selModel = v; }),
      sessMode === 'open'
        ? txtField(`${uid}-workspace`, 'Workspace (optional)', 'Default workspace', wsDraft, 'workspace-input', (v) => { wsDraft = v; })
        : txtField(`${uid}-target-session`, sessMode === 'resume' ? 'Session to resume' : 'Parent session', selSessId || 'session-id', targetDraft || selSessId, 'target-session-input', (v) => { targetDraft = v; }),
      div('ag-field ag-field-cta', ab('primary', `${verb} session`, () => {
        if (!act) return;
        const model = selModel.trim(), ws = wsDraft.trim(), target = (targetDraft || selSessId).trim(), pr = selPreset.trim();
        const extra = { ...(ws ? (sessMode === 'open' ? { cwd: ws } : { cwd_override: ws }) : {}), ...(pr ? { runtime_config_override: { preset: pr } } : {}) };
        let req: SessionCreateRequest;
        if (sessMode === 'open') {
          const agentId = (typeof act.default_preset?.agent_id === 'string' && act.default_preset.agent_id.trim()) || act.runtime_id;
          req = { mode: 'open', agent_id: agentId, ...(model ? { model_override: model } : {}), ...extra };
        } else {
          if (!target) { failLocal(new Error(`Select or enter a ${sessMode === 'fork' ? 'parent ' : ''}session ID to ${sessMode}`)); return; }
          req = sessMode === 'resume' ? { mode: 'resume', session_id: target, ...extra } : { mode: 'fork', parent_session_id: target, ...extra };
        }
        void runAction('launch', `${ing} session…`, () => transport.createSession(req).then((c) => { selSessId = c.session_id; return `${past} session ${c.session_id}.`; }));
      }, 'launch-session-btn', { key: 'launch', busy: `${ing}…`, disabled: !(act && on && act.registered && !meta.needsAttention) }, '')),
    ));
    if (act) {
      const c = act.capabilities, pid = act.plugin_id, name = act.display_name, off = offline();
      const tags = ([
        ['Resume', c.resume], ['Fork', c.fork], ['Steer', c.steer], ['Revert', c.revert],
        ['Approvals', c.interactive_permissions], ['Questions', c.interactive_questions],
        ['Elicitation', c.interactive_elicitation], ['MCP', c.mcp_attach], ['Usage', c.live_usage], ['Quota', c.live_quota],
      ] as const).filter(([, v]) => v).map(([l]) => el('span', 'ag-cap-tag', l));
      const setExp = (next: boolean): void => {
        setupTouched = true; setupExp = next;
        if (!next) { wipeAuth(pid, true); wipeDrafts(pid); }
        render();
        (host.querySelector('[data-testid="runtime-setup-toggle"]') as HTMLElement | null)?.focus?.();
      };
      card.append(
        div('ag-caps', ...(tags.length ? tags : [act.description && muted(act.description)])),
        box(
          'div', 'ag-setup', { 'data-tone': meta.tone, 'data-setup-state': meta.state, 'data-testid': 'runtime-setup-banner' },
          div(
            'ag-setup-bar',
            div(
              'ag-setup-info',
              pill(meta.label, meta.tone, 'ag-setup-pill'),
              dual && on && dual.effective_access !== 'unconfigured' && pill(`Active: ${dual.effective_access === CLI_LOGIN ? 'CLI login' : 'API key'}`, 'info'),
              !on && pill('Opt-in · Disabled', 'neutral'),
              el('span', 'ag-setup-summary', rep?.summary || `${name} is ${on ? 'ready.' : 'disabled by default until you enable it.'}`),
            ),
            div(
              'ag-setup-actions',
              ab(on ? 'ghost' : 'secondary', on ? 'Disable' : 'Enable runtime', () => toggleRt(pid, name, !on), 'runtime-enable-toggle', { key: `toggle:${pid}`, busy: on ? 'Enabling…' : 'Disabling…' }),
              !!(rep && (rep.binaries?.length || rep.auth || rep.cli_access?.declared || rep.secrets?.length || rep.next_action)) && ab('ghost', setupExp ? 'Hide setup' : 'Setup & Keys', () => setExp(!setupExp), 'runtime-setup-toggle', { attrs: { 'aria-expanded': String(setupExp) } }),
              setupLink('Guided setup', 'runtime-guided-setup', pid),
            ),
          ),
          setupExp && rep && dual && renderSetupDrawer(act, rep, dual, off, () => setExp(false)),
        ),
      );
    }
    return card;
  };

  const renderInteraction = (intr: PendingInteractionInfo): HTMLElement => {
    const iid = intr.interaction_id, iKey = `intr:${iid}`, p = intr.request.payload;
    const card = box(
      'article', 'ag-interaction-card',
      { 'data-kind': p.kind, 'data-interaction-id': iid, 'data-testid': `interaction-card-${iid}`, ...(busy.has(iKey) ? { 'aria-busy': 'true' } : {}) },
      inline(pill(p.kind === 'permission' ? 'Permission' : p.kind === 'question' ? 'Question' : 'MCP Elicitation', 'warn'), el('h3', 'ag-interaction-title', intr.request.title)),
    );
    const submit = (sub: string, w: string, build: () => InteractionDecision, lbl: string): void => {
      let dec: InteractionDecision;
      try { dec = build(); } catch (err) { failLocal(err); return; }
      void runAction(iKey, w, () => transport.replyInteraction(iid, dec).then(() => {
        for (const m of [qSel, qFree, elicitVals, denyReasons]) m.delete(iid);
        return lbl;
      }), { sub });
    };
    if (p.kind === 'permission') {
      const tool = p.tool_name, ow = p.door === 'one_way' || p.door === 'one-way';
      card.append(inline(code(tool), p.door && pill(ow ? 'One-way door' : p.door, ow ? 'danger' : 'info'), p.scope && muted(p.scope)));
      if (p.reason) card.append(noteP(p.reason));
      if (p.input_preview && Object.keys(p.input_preview).length) card.append(el('pre', 'ag-preview', JSON.stringify(p.input_preview, null, 2)));
      card.append(
        mkInp({ type: 'text', placeholder: 'Optional note or denial reason', 'aria-label': 'Permission note or denial reason', 'data-testid': `perm-reason-${iid}` }, denyReasons.get(iid) ?? '', (v) => { denyReasons.set(iid, v); }),
        div('ag-action-bar', ...([
          ['allow', 'primary', 'Allow once', 'Allowing', 'allow_once', `Allowed ${tool} once.`],
          ['always', 'secondary', 'Always allow', 'Approving', 'always_allow', `Approved ${tool} for matching scope.`],
          ['deny', 'danger', 'Deny', 'Denying', 'deny', `Denied ${tool}.`],
        ] as const).map(([sub, cls, lbl, ing, verdict, done]) =>
          ab(cls, lbl, () => submit(sub, `${ing} ${tool}…`, () => buildPermissionDecision(iid, verdict, denyReasons.get(iid)), done), `perm-${sub}-${iid}`, { key: iKey, sub, busy: `${ing}…` }))),
      );
      return card;
    }
    if (p.kind === 'question') {
      const sm = ensureRec(qSel, iid), fm = ensureRec(qFree, iid);
      for (const q of p.questions) {
        const cur = sm[q.id] ?? [];
        card.append(div(
          'ag-question', el('p', 'ag-question-prompt', q.prompt),
          !!q.options?.length && div('ag-option-chips', ...q.options.map((o) => btn('ag-chip', o.label, () => {
            const prev = sm[q.id] ?? [];
            sm[q.id] = q.multi_select ? (prev.includes(o.id) ? prev.filter((x) => x !== o.id) : [...prev, o.id]) : [o.id];
            render();
          }, `question-opt-${iid}-${q.id}-${o.id}`, { attrs: { 'aria-pressed': String(cur.includes(o.id)), ...(o.description ? { title: o.description } : {}) } }))),
          (q.allow_free_text || !q.options?.length) && mkInp({ type: 'text', placeholder: 'Type your answer…', 'aria-label': q.prompt, 'data-testid': `question-input-${iid}-${q.id}` }, fm[q.id] ?? '', (v) => { fm[q.id] = v; }),
        ));
      }
      card.append(div(
        'ag-action-bar',
        ab('primary', 'Submit answer', () => submit('submit', 'Submitting answer…', () => buildQuestionDecision(iid, p.questions, sm, fm), 'Submitted answer.'), `question-submit-${iid}`, { key: iKey, sub: 'submit', busy: 'Submitting…' }),
        ab('ghost', 'Cancel', () => submit('cancel', 'Cancelling question…', () => ({ interaction_id: iid, verdict: 'cancel' }), 'Cancelled question.'), `question-cancel-${iid}`, { key: iKey, sub: 'cancel', busy: 'Cancelling…' }),
      ));
      return card;
    }
    const srv = p.server_name, authLink = p.mode === 'url' ? extLink('Open authorization page', p.url) : null;
    card.append(inline(code(`mcp:${srv}`), p.mode === 'url' && pill('URL flow', 'info')), noteP(p.message));
    if (authLink) card.append(authLink);
    const fields = extractElicitationFields(p.requested_schema), vm = ensureRec(elicitVals, iid);
    if (fields.length) {
      card.append(div('ag-elicit-grid', ...fields.map((f) => {
        const fId = `${uid}-el-${iid}-${f.key}`, tid = `elicit-field-${iid}-${f.key}`, lbl = f.required ? `${f.label} *` : f.label, raw = vm[f.key];
        if (f.kind === 'boolean') {
          const chk = el('input', undefined, undefined, { id: fId, type: 'checkbox', 'data-testid': tid });
          chk.checked = !!raw;
          chk.addEventListener('change', () => { vm[f.key] = chk.checked; });
          return div('ag-field', box('label', 'ag-check-row', { for: fId }, chk, el('span', undefined, f.label)));
        }
        if (f.kind === 'enum') {
          const cur = typeof raw === 'string' ? raw : f.enumValues[0] ?? '';
          if (f.required && raw === undefined && cur) vm[f.key] = cur;
          return selField(fId, lbl, [...(!f.required ? [{ value: '', label: '—' }] : []), ...toOpts(f.enumValues)], cur, tid, (v) => { vm[f.key] = v; });
        }
        return txtField(fId, lbl, f.description || f.label, typeof raw === 'string' ? raw : '', tid, (v) => { vm[f.key] = v; }, f.kind === 'number' || f.kind === 'integer' ? 'number' : 'text');
      })));
    }
    card.append(div('ag-action-bar', ...([
      ['accept', 'primary', 'Accept', 'Accepting', `Accepted elicitation from ${srv}.`],
      ['decline', 'secondary', 'Decline', 'Declining', `Declined elicitation from ${srv}.`],
      ['cancel', 'ghost', 'Cancel', 'Cancelling', 'Cancelled elicitation.'],
    ] as const).map(([sub, cls, lbl, ing, done]) =>
      ab(cls, lbl, () => submit(sub, `${ing} elicitation…`, () => buildElicitationDecision(iid, sub, fields, vm), done), `elicit-${sub}-${iid}`, { key: iKey, sub, busy: `${ing}…` }))));
    return card;
  };

  const renderDetail = (now: number): HTMLElement => {
    const pane = box('section', 'ag-card ag-detail', { 'aria-label': 'Active session detail', 'data-testid': 'agents-session-detail' });
    const sess = sessions.find((s) => s.session_id === selSessId);
    if (!sess) {
      pane.append(el('p', 'ag-empty-copy', 'Select a session to inspect output, handle approvals, and revert checkpoints.'));
      return pane;
    }
    const sid = sess.session_id, st = sessionStatusMeta(sess.status), running = sessRunning(sess), open = sess.status !== 'closed';
    const aw = opt.has(`w:${sid}`) ? null : sessionWakes.find((w) => w.status === 'active') ?? null;
    const err = sess.last_error, errCd = err ? formatResetCountdown(err.reset_at_ms, now) : null;
    const intrs = interactions.filter((i) => i.session_id === sid);
    pane.append(div(
      'ag-detail-head',
      div('ag-detail-titles', inline(el('h2', 'ag-card-title', sessTitle(sess)), pill(st.label, st.tone)), el('p', 'ag-detail-meta', [sid, sess.runtime_id, sess.model, sess.cwd].filter(Boolean).join(' · '))),
      div(
        'ag-detail-actions',
        running && ab('secondary', 'Interrupt', () => { void runAction(`sess:${sid}`, `Interrupting ${sid}…`, () => transport.cancelTurn(sid).then(() => `Interrupted turn on ${sid}.`), { sub: 'cancel' }); }, 'session-cancel-btn', { key: `sess:${sid}`, sub: 'cancel', busy: 'Interrupting…' }),
        open && ab('ghost', 'Fork', () => { void runAction(`fork:${sid}`, `Forking ${sid}…`, () => transport.createSession({ mode: 'fork', parent_session_id: sid }).then((f) => { selSessId = f.session_id; return `Forked ${f.session_id} from ${sid}.`; })); }, 'session-fork-btn', { key: `fork:${sid}`, busy: 'Forking…' }),
        open && ab('ghost', 'Close', () => { void runAction(`sess:${sid}`, `Closing ${sid}…`, () => transport.closeSession(sid).then(() => `Closed session ${sid}.`), { sub: 'close' }); }, 'session-close-btn', { key: `sess:${sid}`, sub: 'close', busy: 'Closing…' }),
      ),
    ));
    if (aw) {
      pane.append(box(
        'div', 'ag-wake-banner', { 'data-testid': 'session-wake-banner' },
        wakeSpan('ag-wake-title', aw, formatResetCountdown(aw.wake_at_ms, now)),
        code(aw.effective_bucket_key),
        ab('ghost', 'Cancel auto-resume', () => cancelWake(sid, 'Cancelled scheduled quota auto-resume.'), 'session-wake-cancel-btn', { key: `wake:${sid}`, busy: 'Cancelling…' }, 'xs'),
      ));
    } else if (err) {
      pane.append(box('div', 'ag-notice', { 'data-tone': 'danger' }, el('span', 'ag-notice-text', `${err.code}: ${err.message}${errCd !== null ? ` (resets ${errCd})` : ''}`)));
    }
    if (intrs.length) pane.append(box('div', 'ag-interactions', { 'data-testid': 'session-interactions' }, ...intrs.map(renderInteraction)));

    const items = summarizeTape(tape), pend = opt.get(`p:${selSessId}`), pv = pend?.v as PendingPrompt | undefined;
    const tRow = (kind: string, badge: string, tone: StatusTone, body: string, isP = false) =>
      box('div', 'ag-tape-item', { 'data-kind': kind, ...(isP ? { 'data-pending': 'true', 'data-testid': 'session-tape-pending' } : {}) }, pill(badge, tone), el('p', 'ag-tape-body', body));
    pane.append(box(
      'div', 'ag-tape', { 'aria-label': 'Session transcript', 'data-testid': 'session-tape' },
      ...(!items.length && !pv ? [muted('No events on this session tape yet.', 'p')] : [...items.map((it) => tRow(it.kind, it.badge, it.tone, it.body)), pv && tRow('pending_prompt', pend?.g ? pv.b : `${pv.b} · sending`, 'info', pv.p, true)]),
    ));

    if (open) {
      const pKey = `p:${sid}`;
      const ta = el('textarea', 'ag-textarea', undefined, {
        id: `${uid}-prompt`, rows: '2',
        placeholder: running ? 'Steer the active turn with a follow-up…' : 'Send a prompt to this agent session…',
        'aria-label': running ? 'Steer active turn' : 'Prompt input', 'data-testid': 'session-prompt-input',
      });
      ta.value = promptDraft;
      ta.addEventListener('input', () => { promptDraft = ta.value; });
      pane.append(div('ag-composer', ta, ab('primary', running ? 'Steer' : 'Send', () => {
        const raw = promptDraft, prompt = raw.trim();
        if (!prompt) return;
        void runAction(pKey, running ? 'Sending steer…' : 'Sending prompt…', () =>
          running ? transport.steerTurn(sid, prompt, sess.active_turn_id).then(() => 'Sent mid-turn steer.') : transport.startTurn(sid, prompt).then(() => undefined), {
          okTitle: 'Prompt sent.', ov: [pKey, { b: running ? 'Steer' : 'User', p: prompt, raw }], drop: true,
          apply: () => { promptDraft = ''; }, rollback: () => restoreDraft(raw),
        });
      }, 'session-prompt-submit', { key: pKey, busy: running ? 'Steering…' : 'Sending…' }, '')));
    }

    const revKey = `revert:${sid}`, byId = new Map(fileCheckpoints.map((f) => [f.checkpoint_id, f])), sCps = new Map((sess.checkpoints ?? []).map((c) => [c.checkpoint_id, c]));
    const ids = [...new Set([...byId.keys(), ...sCps.keys()])], rv = lastRevert?.session_id === sid ? lastRevert : null;
    const canSess = sess.status === 'ready' || sess.status === 'interrupted' || sess.status === 'failed';
    pane.append(box(
      'div', 'ag-checkpoints', { 'aria-label': 'File checkpoints', 'data-testid': 'session-checkpoints' },
      div('ag-row-inline ag-checkpoints-head', el('h3', 'ag-group-title', 'File Checkpoints'), el('span', 'ag-count', String(ids.length))),
      rv && el('p', 'ag-revert-receipt', `Reverted to ${rv.checkpoint_id}: ${rv.restored_files.length} restored, ${rv.deleted_files.length} removed, ${rv.unchanged_files.length} unchanged.`, { 'data-testid': 'checkpoint-revert-receipt' }),
      !ids.length ? muted('File checkpoints are captured per turn for clean reverts.', 'p') : div('ag-checkpoint-list', ...ids.map((id) => {
        const fc = byId.get(id), lbl = fc?.label ?? sCps.get(id)?.label, sup = fc?.superseded_by;
        const can = canSess && !sup, exp = expCpId === id, armed = confirmRevId === id, hasF = !!fc?.files.length;
        return box(
          'div', 'ag-checkpoint-row', { 'data-checkpoint-id': id, 'data-testid': `checkpoint-row-${id}` },
          div(
            'ag-checkpoint-main',
            inline(code(id), lbl && el('span', 'ag-row-title', lbl), fc && muted(`turn #${fc.turn_seq} · ${plural(fc.files.length, 'file')}`), sess.reverted_to_checkpoint === id && pill('Reverted here', 'info'), !!sup && pill('Superseded', 'neutral')),
            hasF && exp && box('ul', 'ag-checkpoint-files', { 'data-testid': `checkpoint-files-${id}` }, ...fc!.files.map((f) => box('li', 'ag-checkpoint-file', undefined, code(f.path), muted(f.existed ? `snapshot · ${formatBytes(f.size_bytes)}` : 'created in turn (will delete)')))),
          ),
          acts(
            hasF && ab('ghost', exp ? 'Hide files' : 'Files', () => { expCpId = exp ? '' : id; render(); }, `checkpoint-expand-${id}`, { attrs: { 'aria-expanded': String(exp) } }, 'xs'),
            armed
              ? ab('danger', 'Confirm revert', () => { void runAction(revKey, `Reverting to ${id}…`, async () => { lastRevert = (await transport.revertSession(sid, id)).file_revert ?? null; return `Reverted session to ${id}.`; }, { sub: id, apply: () => { confirmRevId = ''; } }); }, `checkpoint-confirm-${id}`, { key: revKey, sub: id, busy: 'Reverting…', disabled: !can }, 'xs')
              : ab('secondary', 'Revert', () => { confirmRevId = id; render(); }, `checkpoint-revert-${id}`, { key: revKey, sub: id, busy: 'Reverting…', disabled: !can, ...(sup ? { attrs: { title: `Superseded by ${sup}` } } : {}) }, 'xs'),
            armed && ab('ghost', 'Keep', () => { confirmRevId = ''; render(); }, undefined, undefined, 'xs'),
          ),
        );
      })),
    ));
    return pane;
  };

  const render = (): void => {
    const d = doc();
    if (!d) return;
    const act = d.activeElement as HTMLInputElement | null;
    const fKey = act?.getAttribute?.(DRAFT_ATTR) ?? null;
    const fStart = fKey ? act?.selectionStart ?? null : null, fEnd = fKey ? act?.selectionEnd ?? null : null;
    for (const n of host.querySelectorAll(DRAFT_SEL)) {
      const k = n.getAttribute(DRAFT_ATTR), v = (n as HTMLInputElement).value;
      if (k) { if (v) secretDrafts.set(k, v); else secretDrafts.delete(k); }
    }
    const now = clock(), n = notice, pend = interactions.length, loading = loadCount > 0;
    const activeCnt = sessions.filter((s) => s.status !== 'closed').length;
    const parts = [`${runtimes.filter(rtReady).length}/${runtimes.length} runtimes ready`, `${activeCnt} active ${activeCnt === 1 ? 'session' : 'sessions'}`];
    if (pend) parts.push(`${pend} awaiting approval`);
    const qOv = quota && opt.size ? { ...quota, quota_wakes: (quota.quota_wakes ?? []).filter((w) => !opt.has(`w:${w.session_id}`)) } : quota;
    const pills = mergeQuotaPills(qOv, now);
    const wakes = new Set((quota?.quota_wakes ?? []).filter((w) => w.status === 'active' && !opt.has(`w:${w.session_id}`)).map((w) => w.session_id));
    const counts = new Map<string, number>();
    for (const it of interactions) counts.set(it.session_id, (counts.get(it.session_id) ?? 0) + 1);

    host.replaceChildren(div('ag-scroll', div(
      'ag-wrap',
      box(
        'header', 'ag-header', undefined,
        div('ag-header-titles', el('h1', 'ag-title', 'Agent Runtimes'), el('p', 'ag-subtitle', parts.join(' · '))),
        div('ag-header-actions', pend > 0 && pill(`${pend} needs input`, 'warn'), ab('ghost', loading ? 'Refreshing…' : 'Refresh', () => { void refreshAll(); render(); }, 'agents-refresh', { disabled: loading, ...(loading ? { attrs: { 'aria-busy': 'true' } } : {}) }, '')),
      ),
      n && box(
        'div', 'ag-notice', { 'data-tone': n.tone, 'data-testid': 'agents-notice', role: n.tone === 'danger' ? 'alert' : 'status', ...(n.code ? { 'data-code': n.code } : {}) },
        el('span', 'ag-notice-text', n.text),
        ab('ghost', 'Dismiss', () => { notice = null; render(); }, undefined, { attrs: { 'aria-label': 'Dismiss notice' } }, 'xs'),
      ),
      box(
        'section', 'ag-quota-strip', { 'aria-label': 'Unified quota buckets', 'data-testid': 'agents-quota-strip' },
        ...(pills.length ? pills.map(renderQuotaPill) : [div('ag-quota-empty', el('span', 'ag-quota-label', 'Quota'), muted('No active quota buckets yet — usage appears by effective_bucket_key.'))]),
      ),
      renderPicker(),
      div(
        'ag-workspace',
        box(
          'aside', 'ag-card ag-sessions-rail', { 'aria-label': 'Agent sessions', 'data-testid': 'agents-session-list' },
          div('ag-card-head', el('h2', 'ag-card-title', 'Sessions'), el('span', 'ag-count', String(sessions.length))),
          !sessions.length ? el('p', 'ag-empty-copy', 'No sessions yet. Pick a ready runtime above to open one.') : div('ag-session-items', ...sessions.map((s) => {
            const sid = s.session_id, sel = String(sid === selSessId), st = sessionStatusMeta(s.status), cnt = counts.get(sid) ?? 0;
            const b = btn('ag-session-item', '', () => { void selectSession(sid); }, `session-item-${sid}`, { attrs: { 'aria-current': sel, 'data-selected': sel, 'data-session-id': sid } });
            b.append(
              div('ag-session-top', el('span', 'ag-session-title', sessTitle(s)), pill(st.label, st.tone)),
              div('ag-session-meta', el('span', undefined, s.runtime_id), s.model && el('span', undefined, `· ${s.model}`), cnt > 0 && pill(plural(cnt, 'action'), 'warn'), wakes.has(sid) && pill('Auto-resume', 'info')),
            );
            return b;
          })),
        ),
        renderDetail(now),
      ),
    )));
    if (fKey) {
      for (const n of host.querySelectorAll(DRAFT_SEL)) {
        if (n.getAttribute(DRAFT_ATTR) === fKey) {
          const inp = n as HTMLInputElement;
          inp.focus?.();
          if (fStart !== null && fEnd !== null) inp.setSelectionRange?.(fStart, fEnd);
          break;
        }
      }
    }
  };

  return {
    gt: () => transport,
    st: (v: AgentsTransport) => { transport = v; },
    sc: (v: () => number) => { clock = v; },
    sa: (v: boolean) => { autoLoad = !!v; },
    so: (v: (() => boolean) | null) => { offlineFn = v; },
    ss: (v: OpenSettingsFn | null) => { onOpenSettings = v; },
    rp: () => {
      const had = !!(busy.size || opt.size || authSess.size || secretDrafts.size || verifyRecs.size);
      clearPending();
      if (had && host.isConnected) render();
    },
    up: (signal: AbortSignal) => {
      toasts?.clear();
      toasts = createWorkingToasts(doc(), signal);
      render();
      tickTimer = setInterval(updateCountdowns, 1_000);
      signal.addEventListener('abort', stop, { once: true });
      if (autoLoad) void refreshAll();
    },
    dn: stop,
    rf: refreshAll,
    ls: selectSession,
    lr: selectRuntime,
    rd: render,
  };
}

export class ImpAgentsView extends ImpElement {
  #c = createAgentsCtrl(this, () => this.connectSignal);
  set transport(v: AgentsTransport) { this.#c.st(v); }
  get transport(): AgentsTransport { return this.#c.gt(); }
  set clock(v: () => number) { this.#c.sc(v); }
  set autoLoad(v: boolean) { this.#c.sa(v); }
  set isOffline(v: (() => boolean) | null) { this.#c.so(v); }
  set onOpenSettings(v: OpenSettingsFn | null) { this.#c.ss(v); }
  resetPending(): void { this.#c.rp(); }
  protected override setup(s: AbortSignal): void { this.#c.up(s); }
  protected override teardown(): void { this.#c.dn(); }
  refreshAll(): Promise<void> { return this.#c.rf(); }
  selectSession(id: string): Promise<void> { return this.#c.ls(id); }
  selectRuntime(id: string): void { this.#c.lr(id); }
  render(): void { this.#c.rd(); }
}

export function defineAgentsView(): typeof ImpAgentsView {
  return defineComponent(IMP_AGENTS_VIEW_TAG, ImpAgentsView);
}

export interface MountAgentsViewOptions {
  readonly transport?: AgentsTransport;
  readonly client?: ImpClient;
  readonly isOffline?: () => boolean;
}

export function mountAgentsView(root: HTMLElement, ctx: WidgetContext, opts: MountAgentsViewOptions = {}): void {
  defineAgentsView();
  const doc = root.ownerDocument, sync = ctx.state?.sync, sig = ctx.signal;
  const view = doc.createElement(IMP_AGENTS_VIEW_TAG) as ImpAgentsView;
  view.transport = opts.transport ?? createHttpAgentsTransport(opts.client);
  view.isOffline = () => !!opts.isOffline?.() || isAgentsSyncOffline(sync?.peek());
  let prevStore = sync?.peek()?.storeId, prevOff = isAgentsSyncOffline(sync?.peek());
  const stopSync = sync ? effect(() => {
    const next = sync.value;
    if (sig.aborted) return;
    const off = isAgentsSyncOffline(next), offCh = off !== prevOff;
    const rst = isAgentsSyncAuthRequired(next) || next?.storeId !== prevStore;
    prevStore = next?.storeId; prevOff = off;
    if (rst || offCh) untrack(() => { if (rst) view.resetPending(); if (offCh && view.isConnected) view.render(); });
  }) : null;
  view.onOpenSettings = (section, href) => {
    void ctx.dispatch('workbench.view.settings', { section, q: '' }).then((r) => {
      if (!r.ok && !sig.aborted) doc.defaultView?.location.assign(href);
    });
  };
  const apply = (p: Readonly<Record<string, unknown>>): void => {
    if (sig.aborted) return;
    const rt = typeof p['runtime'] === 'string' ? p['runtime'].trim() : '';
    const sid = typeof p['session'] === 'string' ? p['session'].trim() : '';
    if (rt) view.selectRuntime(rt);
    if (sid) void view.selectSession(sid);
  };
  root.replaceChildren(view);
  apply(ctx.params.peek());
  const unsub = ctx.params.subscribe(apply);
  sig.addEventListener('abort', () => {
    unsub(); stopSync?.();
    if (view.parentNode === root) view.remove();
    view.resetPending();
  }, { once: true });
}
